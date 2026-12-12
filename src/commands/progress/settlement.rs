//! Pull-only intent traversal. A project number denotes one resolved journal.
//! An omitted qualifier is relative to the owning series, including on a
//! dependency reached through another project.

use super::reader::{recorded_stage, ItemRow, Ledger};
use super::Ctx;
use crate::gitio::{self, Ancestry};
use crate::journal::{self, milestone, series, JournalEvent};
use crate::model::{Closure, Event, Payload, ProbePhase, VerifyResult};
use crate::state::{ChangeState, VerificationEntry};
use crate::store::LedgerRead;
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use serde_json::{json, Value};
use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

mod conclusion;
mod deployment;

const SETTLEMENT_SCHEMA: &str = "arc-settlement/1";

pub(crate) enum Root<'a> {
    Series(&'a str),
    Milestone(&'a str),
}

type Reading<T> = Result<T, String>;

struct Project {
    dir: PathBuf,
    ledger: Ledger,
    log: OnceCell<Reading<Vec<JournalEvent>>>,
    stamp: OnceCell<(u64, std::time::SystemTime)>,
}

impl Project {
    fn events(&self) -> Result<&[JournalEvent]> {
        self.log
            .get_or_init(|| self.read().map_err(|e| format!("{e:#}")))
            .as_deref()
            .map_err(|e| anyhow::anyhow!("{e}"))
    }

    fn revision(&self) -> Result<(u64, std::time::SystemTime)> {
        let meta = self.dir.join("events.jsonl").symlink_metadata()?;
        ensure!(meta.is_file(), "journal unavailable");
        Ok((meta.len(), meta.modified()?))
    }

    fn read(&self) -> Result<Vec<JournalEvent>> {
        for path in [&self.dir, &self.dir.join("events.jsonl")] {
            let meta = path
                .symlink_metadata()
                .with_context(|| format!("cannot inspect {}", path.display()))?;
            ensure!(!meta.is_symlink(), "redirected journal");
        }
        let _ = self.stamp.set(self.revision()?);
        crate::perf::count("journal_projections", 1);
        journal::read_events_strict_in(&self.dir)?.context("missing journal log")
    }

    fn storage(&self, file: &str) -> Result<(&'static str, std::fs::File)> {
        ensure!(
            series::bare_artifact_kind(file).is_some(),
            "invalid artifact name"
        );
        journal::ensure_storage_settled(&self.dir, self.events()?, file)?;
        let handle = journal::open_artifact_body_nofollow(&self.dir, file)?
            .context("artifact unavailable")?;
        Ok((
            if self.dir.join(file).try_exists()? {
                "live"
            } else {
                "archived"
            },
            handle,
        ))
    }
}

#[derive(Clone, Eq, PartialEq, Ord, PartialOrd, Serialize)]
struct ItemKey {
    project: usize,
    series: String,
    item: String,
}

#[derive(Default, Serialize)]
struct Report {
    root: Value,
    projects: Vec<Value>,
    series: Vec<Value>,
    items: Vec<Value>,
    changes: Vec<Value>,
    deployments: Vec<Value>,
    obligations: Vec<conclusion::Obligation>,
    judgments: Vec<Value>,
    coverage_judgment: &'static str,
    conclusion: Value,
    unknowns: Vec<Value>,
}

impl Report {
    fn gap(&mut self, subject: impl Serialize, reason: impl ToString) {
        self.unknowns
            .push(json!({"subject":subject, "reason":reason.to_string()}));
    }
}

// Resolve all roots before reporting evidence. A second root for one
// repository invalidates every link to it, including those already visited.
struct Repository {
    project: usize,
    root: Option<PathBuf>,
    changes: BTreeMap<String, Linked>,
}

struct Linked {
    row: usize,
    stage: ItemRow,
    items: Vec<(usize, ItemKey)>,
}

#[derive(Default)]
struct Scope {
    projects: Vec<Project>,
    slugs: BTreeMap<String, Reading<usize>>,
    series: BTreeMap<(usize, String), Reading<Rc<series::Series>>>,
    artifacts: BTreeMap<(usize, String), Value>,
    roots: BTreeSet<(usize, String)>,
    repositories: BTreeMap<String, Repository>,
    selected: BTreeMap<ItemKey, usize>,
    report: Report,
}

impl Scope {
    fn project(&mut self, owner: usize, slug: Option<&str>) -> Result<usize> {
        let Some(slug) = slug else { return Ok(owner) };
        if !self.slugs.contains_key(slug) {
            let found = self.resolve(slug).map_err(|e| format!("{e:#}"));
            self.slugs.insert(slug.to_string(), found);
        }
        self.slugs[slug].clone().map_err(anyhow::Error::msg)
    }

    fn resolve(&mut self, slug: &str) -> Result<usize> {
        let route = crate::registry::journal_by_slug(&crate::config::load()?, slug)?;
        if let Some(id) = self
            .projects
            .iter()
            .position(|p| super::same_dir(&p.dir, &route.journal_dir))
        {
            return Ok(id);
        }
        let id = self.projects.len();
        self.projects.push(Project {
            ledger: route
                .anchor
                .as_deref()
                .map_or_else(|| Ledger::none(&route.journal_dir), Ledger::at),
            dir: route.journal_dir,
            log: OnceCell::new(),
            stamp: OnceCell::new(),
        });
        Ok(id)
    }

    fn artifact(&mut self, owner: usize, slug: Option<&str>, file: &str) -> Value {
        let project = match self.project(owner, slug) {
            Ok(id) => id,
            Err(error) => {
                let subject = json!({"slug":slug, "file":file});
                self.report.gap(&subject, error);
                return subject;
            }
        };
        self.artifacts
            .entry((project, file.to_string()))
            .or_insert_with(|| {
                let p = &self.projects[project];
                let mut fact = json!({"project":project, "file":file});
                if let Ok(events) = p.events() {
                    fact["consumed"] = json!(journal::is_consumed(events, file));
                    let mut history = Vec::new();
                    for e in events.iter().filter(|e| e.file.as_deref() == Some(file)) {
                        if matches!(e.event.as_str(), "consumed" | "reopened") {
                            history.push(json!({
                                "event": e.event, "id": e.consumption_id(), "reopens": e.reopens,
                                "at": e.timestamp(), "writer": journal::RecordedIdentity::from(e)
                            }));
                        }
                    }
                    fact["dispositions"] = Value::Array(history);
                }
                match p
                    .storage(file)
                    .and_then(|(storage, handle)| Ok((storage, journal::body_digest_file(handle)?)))
                {
                    Ok((storage, digest)) => {
                        fact["storage"] = json!(storage);
                        fact["digest"] = json!(digest);
                    }
                    Err(error) => self.report.gap(&fact, format!("{error:#}")),
                }
                fact
            })
            .clone()
    }

    fn question(&mut self, project: usize, file: &str, question: &str) -> Value {
        let discussion = self.artifact(project, None, file);
        let facts = self.projects[project]
            .events()
            .ok()
            .and_then(|events| journal::question_facts(events, file, question));
        if facts.is_none() {
            self.report.gap(
                json!({"project":project,"file":file,"question":question}),
                "question unavailable",
            );
        }
        json!({"discussion":discussion,"question":question,"facts":facts,"settlement":facts.as_ref().and_then(|f| f.settlement.as_ref())})
    }

    fn register(&mut self, project: usize, s: series::Series) -> Rc<series::Series> {
        let follows = s
            .follows
            .as_deref()
            .map(|file| self.artifact(project, None, file));
        self.report.series.push(json!({
            "project":project, "file":s.file, "title":s.title, "follows":follows,
            "retired":s.retired, "related":s.related, "gated_waves":s.gated_waves, "waves":s.waves
        }));
        let key = (project, s.file.clone());
        let s = Rc::new(s);
        self.series.insert(key, Ok(s.clone()));
        s
    }

    fn series(&mut self, project: usize, file: &str) -> Result<Rc<series::Series>> {
        let key = (project, file.to_string());
        if let Some(read) = self.series.get(&key) {
            return read.clone().map_err(anyhow::Error::msg);
        }
        let p = &self.projects[project];
        let read = p
            .events()
            .and_then(|events| series::replay(events, file).context("series unavailable"));
        match read {
            Ok(s) => {
                if let Err(error) = p.storage(file) {
                    self.report.gap(
                        json!({"project":project,"series":file}),
                        format!("{error:#}"),
                    );
                }
                Ok(self.register(project, s))
            }
            Err(error) => {
                self.series.insert(key, Err(format!("{error:#}")));
                Err(error)
            }
        }
    }

    fn select(&mut self, root: Root<'_>) -> Result<Vec<ItemKey>> {
        let home = &self.projects[0];
        let events = home.events()?;
        let mut selected = Vec::new();
        match root {
            Root::Series(name) => {
                let s = series::named_in(events, &home.dir, name)?;
                home.storage(&s.file)?;
                self.report.root = json!({"kind":"series","file":s.file});
                let s = self.register(0, s);
                self.select_items(0, &s, &mut selected);
            }
            Root::Milestone(name) => {
                let ms = milestone::named_in(events, &home.dir, name)?;
                home.storage(&ms.file)?;
                let follows = ms
                    .follows
                    .as_deref()
                    .map(|file| self.artifact(0, None, file));
                let waves: Vec<_> = ms.waves.iter().map(|wave| {
                    let wait = wave.after_question.as_ref().map(|w| self.question(0, &w.file, &w.question));
                    json!({"id":wave.id,"gated":wave.gated.unwrap_or(!ms.advisory_waves),"after_question":wait})
                }).collect();
                self.report.root = json!({"kind":"milestone","file":ms.file,"title":ms.title,
                    "follows":follows,"closure":ms.closure,"tracks":ms.tracks,"waves":waves});
                for track in ms
                    .tracks
                    .iter()
                    .filter(|t| t.role == milestone::TrackRole::Critical)
                {
                    let target = &track.reference;
                    match self
                        .project(0, target.project.as_deref())
                        .and_then(|id| self.series(id, &target.file).map(|s| (id, s)))
                    {
                        Ok((id, s)) => self.select_items(id, &s, &mut selected),
                        Err(error) => self.report.gap(track, format!("{error:#}")),
                    }
                }
            }
        }
        Ok(selected)
    }

    fn select_items(&mut self, project: usize, s: &series::Series, selected: &mut Vec<ItemKey>) {
        if self.roots.insert((project, s.file.clone())) {
            selected.extend(s.items.iter().map(|item| ItemKey {
                project,
                series: s.file.clone(),
                item: item.id.clone(),
            }));
        }
    }

    fn link(&mut self, key: &ItemKey, item: &series::Item, change: &str) -> Result<Value> {
        crate::ids::validate_id_component(change)?;
        let project = self.project(key.project, item.project.as_deref())?;
        let ledger = &self.projects[project].ledger;
        let store = ledger.store()?.context("ledger unavailable")?;
        let repository = &store.repository_id;
        let repo = self
            .repositories
            .entry(repository.clone())
            .or_insert_with(|| Repository {
                project,
                root: Some(store.root.clone()),
                changes: BTreeMap::new(),
            });
        if repo.root.as_ref() != Some(&store.root) {
            repo.root = None;
        }
        let linked = repo.changes.entry(change.to_string()).or_insert_with(|| {
            let row = self.report.changes.len();
            self.report.changes.push(
                json!({"repository":repository,"change":change,"stage":"unknown","closure":null}),
            );
            Linked {
                row,
                stage: ItemRow::of(item),
                items: Vec::new(),
            }
        });
        linked.items.push((self.report.items.len(), key.clone()));
        Ok(json!({"project":project,"repository":repository,"change":change}))
    }

    fn item(&mut self, key: &ItemKey, s: &series::Series, item: &series::Item) {
        let project = key.project;
        let source = item
            .source
            .as_ref()
            .map(|s| self.artifact(project, s.project.as_deref(), &s.file));
        let wait = item
            .waits_on
            .as_ref()
            .map(|w| self.question(project, &w.file, &w.question));
        let resolution = item.resolved_by.as_ref().map(|r| {
            if r.kind != "checkpoint" {
                return self.artifact(project, None, &r.target);
            }
            let found = self.projects[project].ledger.store().and_then(|store| {
                crate::commands::checkpoint::find(store.context("ledger unavailable")?, &r.target)
            });
            match found {
                Ok(cp) => json!({"project":project,"event":cp.event.event_id}),
                Err(error) => {
                    self.report
                        .gap(key, format!("checkpoint unavailable: {error:#}"));
                    Value::Null
                }
            }
        });
        let link = item.change.as_ref().map(|change| {
            self.link(key, item, change).unwrap_or_else(|error| {
                self.report.gap(key, format!("{error:#}"));
                json!({"slug":item.project,"change":change,"repository":null})
            })
        });
        if item.pending_transfer_key.is_some() {
            self.report
                .gap(key, "transfer pending without a recorded destination item");
        }
        let unmapped = item.stands() && link.is_none() && item.resolved_by.is_none();
        let proof = if link.is_some() {
            json!({"status":"indeterminate","reason":"ledger unavailable"})
        } else {
            json!({"status":"missing","reason": if item.resolved_by.is_some() {"resolution citation only"} else {"no change link"}})
        };
        self.selected.insert(key.clone(), self.report.items.len());
        self.report.items.push(json!({
            "deployment_applicability":"unknown",
            "standing":item.stands(), "proof_required":item.stands() && s.item_requires_proof(item), "proof":proof,
            "key":key, "in_root":self.roots.contains(&(project,key.series.clone())),
            "title":item.title,"state":item.state,"state_at":item.state_at,"note":item.note,"wave":item.wave,
            "source":source,"waits_on":wait,"resolved_by":item.resolved_by,"resolution":resolution,
            "link":link,"unmapped":unmapped,"depends_on":item.depends_on,"split_into":item.split_into,
            "transferred_from":item.transferred_from,"transferred_to":item.transferred_to,
            "pending_transfer":item.pending_transfer_target
        }));
    }

    // A series filename and item number can recur in a replacement journal.
    // An outgoing transfer alone cannot identify work at such a destination.
    fn destination(&mut self, origin: &ItemKey, to: &series::ItemRef) -> Result<ItemKey> {
        let project = self.project(origin.project, to.project.as_deref())?;
        let s = self.series(project, &to.series)?;
        let target = s
            .item(&to.item)
            .context("transfer destination item missing")?;
        let from = target
            .transferred_from
            .as_ref()
            .context("transfer origin missing")?;
        ensure!(
            from.series == origin.series
                && from.item == origin.item
                && self.project(project, from.project.as_deref())? == origin.project,
            "transfer origin mismatch"
        );
        Ok(ItemKey {
            project,
            series: to.series.clone(),
            item: to.item.clone(),
        })
    }

    // An explicit DFS stack keeps long chains off the call stack. Only an edge
    // into the current path is cyclic. Every incoming edge remains on its item.
    fn walk(&mut self, selected: Vec<ItemKey>) {
        enum Step {
            Enter(ItemKey),
            Leave(ItemKey),
        }
        let mut path = BTreeSet::new();
        let mut seen = BTreeSet::new();
        let mut stack: Vec<_> = selected.into_iter().rev().map(Step::Enter).collect();
        while let Some(step) = stack.pop() {
            let key = match step {
                Step::Leave(key) => {
                    path.remove(&key);
                    continue;
                }
                Step::Enter(key) => key,
            };
            if path.contains(&key) {
                self.report.gap(&key, "dependency cycle");
                continue;
            }
            if !seen.insert(key.clone()) {
                continue;
            }
            let s = match self.series(key.project, &key.series) {
                Ok(s) => s,
                Err(error) => {
                    self.report.gap(&key, format!("{error:#}"));
                    continue;
                }
            };
            let Some(item) = s.item(&key.item) else {
                self.report.gap(&key, "item not found");
                continue;
            };
            path.insert(key.clone());
            stack.push(Step::Leave(key.clone()));
            self.item(&key, &s, item);
            if let Some(to) = &item.transferred_to {
                match self.destination(&key, to) {
                    Ok(dest) => {
                        self.report.items[self.selected[&key]]["destination"] = json!(dest);
                        stack.push(Step::Enter(dest));
                    }
                    Err(error) => self
                        .report
                        .gap(to, format!("transfer unresolved: {error:#}")),
                }
            }
            let mut follow =
                |slug: Option<&str>, file: &str, id: &str| match self.project(key.project, slug) {
                    Ok(project) => stack.push(Step::Enter(ItemKey {
                        project,
                        series: file.to_string(),
                        item: id.to_string(),
                    })),
                    Err(error) => self.report.gap(
                        json!({"from":key,"slug":slug,"series":file,"item":id}),
                        format!("{error:#}"),
                    ),
                };
            for part in item.split_into.iter().rev() {
                follow(None, &key.series, part);
            }
            for dep in item.depends_on.iter().rev() {
                follow(
                    dep.project.as_deref(),
                    dep.series.as_deref().unwrap_or(&key.series),
                    &dep.item,
                );
            }
        }
    }

    fn finish(mut self) -> Report {
        for (id, repo) in self.repositories {
            let project = &self.projects[repo.project];
            if let Err(error) = repo.read(project, &mut self.report) {
                self.report
                    .gap(json!({"repository":id}), format!("{error:#}"));
            }
        }
        let incomplete_inputs = !self.report.unknowns.is_empty();
        deployment::project(&self.projects, &self.selected, &mut self.report);
        for (id, p) in self.projects.iter().enumerate() {
            let slugs: Vec<_> = self
                .slugs
                .iter()
                .filter_map(|(slug, result)| (result.as_ref().ok() == Some(&id)).then_some(slug))
                .collect();
            self.report
                .projects
                .push(json!({"project":id,"journal_dir":p.dir,"slugs":slugs}));
        }
        conclusion::project(&self.projects, &mut self.report, incomplete_inputs);
        self.report
    }
}

pub(crate) fn report(ctx: &Ctx, root: Root<'_>, json: bool) -> Result<i32> {
    let mut scope = Scope::default();
    scope.projects.push(Project {
        dir: journal::resolve_dir(&ctx.cwd)?,
        ledger: Ledger::local(ctx),
        log: OnceCell::new(),
        stamp: OnceCell::new(),
    });
    let selected = scope.select(root)?;
    scope.walk(selected);
    let report = scope.finish();
    if json {
        #[derive(Serialize)]
        struct Document {
            schema: &'static str,
            partial: bool,
            #[serde(flatten)]
            report: Report,
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&Document {
                schema: SETTLEMENT_SCHEMA,
                partial: !report.unknowns.is_empty(),
                report,
            })?
        );
    } else {
        let status = if report.unknowns.is_empty() {
            ""
        } else {
            " (partial)"
        };
        println!(
            "Settlement intent{status} · coverage judgment {} · local {} · whole {}",
            report.coverage_judgment,
            report.conclusion["local"].as_str().unwrap(),
            report.conclusion["whole"].as_str().unwrap()
        );
        let obligations: Vec<_> = report.obligations.iter().map(|o| json!(o)).collect();
        for (kind, rows) in [
            ("conclusion", std::slice::from_ref(&report.conclusion)),
            ("root", std::slice::from_ref(&report.root)),
            ("judgment", report.judgments.as_slice()),
            ("obligation", obligations.as_slice()),
            ("project", report.projects.as_slice()),
            ("series", report.series.as_slice()),
            ("item", report.items.as_slice()),
            ("change", report.changes.as_slice()),
            ("deployment", report.deployments.as_slice()),
            ("unknown", report.unknowns.as_slice()),
        ] {
            for row in rows {
                let fields = row
                    .as_object()
                    .expect("structured fact")
                    .iter()
                    .filter(|(_, v)| !v.is_null() && !v.as_array().is_some_and(Vec::is_empty))
                    .map(|(field, v)| format!("{field}={v}"))
                    .collect::<Vec<_>>();
                println!("{kind}  {}", fields.join("  "));
            }
        }
    }
    Ok(0)
}

impl Repository {
    fn read(self, project: &Project, report: &mut Report) -> Result<()> {
        ensure!(self.root.is_some(), "multiple ledger roots for repository");
        let store = project.ledger.store()?.context("ledger unavailable")?;
        let read = store.read()?;
        let repo = project
            .ledger
            .repo
            .as_deref()
            .context("repository unavailable")?;
        let events = store.repository_events()?;
        let mut workers: BTreeMap<String, Vec<Value>> = BTreeMap::new();
        let rounds = crate::commands::run::rounds(&events);
        let mut has_deferrals = false;
        for round in &rounds {
            let Some(crate::commands::run::RunSubject::Change { id }) = &round.subject else {
                continue;
            };
            if !self.changes.contains_key(id) {
                continue;
            }
            let Payload::RunDispatched {
                route,
                brief_event_id,
                ..
            } = &round.dispatch.payload
            else {
                continue;
            };
            has_deferrals |= round
                .ending
                .as_ref()
                .is_some_and(|e| !e.deferred.is_empty());
            workers.entry(id.clone()).or_default().push(json!({
                "dispatch":round.dispatch.event_id, "route":route,"brief":brief_event_id,
                "at":round.dispatch.created_at,
                "binding":round.binding.as_ref().map(|b|json!({"event":b.event.event_id,"conflicted":!b.conflicts.is_empty(),"role":b.role})),
                "ending":round.ending.as_ref().map(|e|json!({"event":e.event.event_id,"at":e.event.created_at,"outcome":e.outcome})),
            }));
        }
        if has_deferrals {
            for open in crate::commands::run::open_deferrals(&events) {
                if let Some(crate::commands::run::RunSubject::Change { id }) = open.subject {
                    if let Some(linked) = self.changes.get(&id) {
                        conclusion::worker_deferral(
                            report,
                            linked,
                            self.project,
                            &open.dispatch_event_id,
                            &open.finding,
                        );
                    }
                }
            }
        }
        for (change, mut linked) in self.changes {
            let subject = report.changes[linked.row].clone();
            report.changes[linked.row]["worker_reports"] =
                json!(workers.remove(&change).unwrap_or_default());
            let result = read.held_events(&change).and_then(|events| {
                ensure!(!events.is_empty(), "change absent from ledger");
                let state = read.project(&events)?;
                conclusion::ledger(report, &linked, self.project, &state);
                let row = &mut report.changes[linked.row];
                row["revision"] = json!(crate::journal_exchange::body_digest(
                    &serde_json::to_string(events.as_slice())?
                ));
                row["guard_history"] = json!(state.guard_decisions);
                if crate::operator_corrections::applies(&state) {
                    row["operator_corrections"] = json!(crate::operator_corrections::derive(
                        &state,
                        &rounds,
                        project.events().ok().map(|e| (project.dir.as_path(), e)),
                        false
                    ));
                }
                row["stage"] = json!(recorded_stage(&state, &mut linked.stage));
                row["closure"] = json!(state.closure.as_ref().map(|c| c.outcome));
                let history = History {
                    read: &read,
                    repo,
                    state: &state,
                    events: &events,
                };
                history.describe(self.project, &linked, report);
                Ok(())
            });
            if let Err(error) = result {
                report.gap(subject, format!("{error:#}"));
            }
        }
        Ok(())
    }
}

struct History<'a> {
    read: &'a LedgerRead<'a>,
    repo: &'a Path,
    state: &'a ChangeState,
    events: &'a [Event],
}

impl History<'_> {
    fn describe(&self, project: usize, linked: &Linked, report: &mut Report) {
        let state = self.state;
        let row = &mut report.changes[linked.row];
        let subject = json!({"repository":row["repository"],"change":state.change_id});
        if let Some(claim) = &state.claim {
            row["claim"] = json!({
                "id":claim.claim_id, "owner":claim.owner.actor,
                "stage":claim.progress.as_ref().map(|p|p.stage),
                "last_activity":claim.last_activity_at
            });
        }
        row["pending_landing"] = json!(state.pending_landing);
        row["provisional"] = provisional(state);
        row["receiver_verdicts"] = Value::Array(
            state
                .external_verdicts
                .iter()
                .map(|v| {
                    json!({
                        "event":v.event_id, "origin":v.origin_replica_id,
                        "revision":v.revision, "verdict":v.verdict
                    })
                })
                .collect(),
        );
        if let Some(c) = &state.closure {
            row["closure_event"] = json!(c.event_id);
            row["review_waiver"] = json!(c
                .authorization
                .as_ref()
                .and_then(|a| a.audit_debt_event_id.as_ref()));
            row["superseded_by"] = json!(c.superseded_by);
        }
        row["set_aside"] = json!(state.set_aside);
        let starts: BTreeMap<_, _> = self
            .events
            .iter()
            .filter_map(|event| match &event.payload {
                Payload::VerificationRunStarted { revision, .. } => {
                    Some((&event.event_id, revision))
                }
                _ => None,
            })
            .collect();
        row["runs"] = Value::Array(
            state
                .verification_runs
                .iter()
                .map(|r| {
                    json!({
                        "run_id":r.run_id, "at":r.created_at, "event":r.event,
                        "revision":starts.get(&r.run_id), "projected_revision":r.revision,
                        "selected":r.gates.iter().map(|g|&g.name).collect::<Vec<_>>(),
                        "terminals":r.terminals, "missing_gates":r.missing_gates,
                        "selection_complete":r.complete
                    })
                })
                .collect(),
        );
        let mut gaps = Vec::new();
        let mut observations = Vec::new();
        let entries: BTreeMap<_, _> = state
            .verifications
            .iter()
            .map(|v| (v.event_id.as_str(), v))
            .collect();
        let mut later = Vec::new();
        for event in self.events {
            if let Payload::PostIntegrationVerificationRecorded {
                gate,
                revision,
                tree,
                integrated_commit,
                result,
                runner,
                ..
            } = &event.payload
            {
                later.push(json!({"event_id":event.event_id,"origin":event.repository_id,"at":event.created_at,
                    "kind":"attested","gate":gate,"revision":revision,"tree":tree,"integrated_commit":integrated_commit,
                    "runner":runner,"result":result,"set_aside":state.set_aside.iter().any(|s|s.event_id==event.event_id)}));
            } else if let Some(mut receipt) = observation(event) {
                if let Some(entry) = entries.get(event.event_id.as_str()) {
                    receipt["projected_revision"] = json!(entry.revision);
                    if let Some(source) = &entry.base_pass {
                        receipt["source_event"] = json!(source.execution_event_id);
                        receipt["source_revision"] = json!(source.revision);
                        receipt["source_tree"] = json!(source.tree);
                        receipt["executed_at"] = json!(source.executed_at);
                    }
                }
                observations.push(receipt);
            }
        }
        for entry in &state.set_aside {
            gaps.push(format!(
                "withdrawn mapping for {} on {}",
                entry.reference, entry.event_id
            ));
        }
        row["after_integration"] = Value::Array(later);
        if let Err(error) = self.integration(row, &mut observations, &mut gaps) {
            gaps.push(format!("integration details unavailable: {error:#}"));
        }
        row["observations"] = Value::Array(observations);
        let proof = self.probes(row, &mut gaps);
        for (index, key) in &linked.items {
            let result = if project != key.project {
                json!({"status":"indeterminate","reason":"foreign item"})
            } else {
                proof.for_item(key)
            };
            if result["status"] == "indeterminate" {
                report.gap(
                    key,
                    result["reason"]
                        .as_str()
                        .unwrap_or("indeterminate probe evidence"),
                );
            }
            report.items[*index]["proof"] = result;
        }
        for gap in gaps {
            report.gap(&subject, gap);
        }
    }

    // The ledger follows rewrites for display. The original event and the
    // completion it cites are the record of what reached the target at the time.
    fn integration(
        &self,
        row: &mut Value,
        receipts: &mut Vec<Value>,
        gaps: &mut Vec<String>,
    ) -> Result<()> {
        let Some(c) = self
            .state
            .closure
            .as_ref()
            .filter(|c| c.outcome == Closure::Integrated)
        else {
            row["gate_basis"] = json!({"status":"not-integrated"});
            return Ok(());
        };
        let mut top = None;
        let mut recorded_tree = None;
        let (before, base, head, commit, after) = if let Some(landing) = &c.landing {
            let completion = self
                .read
                .landings()?
                .completion(&landing.attempt)
                .filter(|e| e.event_id == landing.completion_event_id)
                .context("landing completion unavailable")?;
            let Payload::LandingCompleted {
                members,
                tree,
                target_before,
                target_after,
                ..
            } = &completion.payload
            else {
                anyhow::bail!("invalid landing completion")
            };
            let member = members
                .iter()
                .find(|m| m.change_id == self.state.change_id && m.closure_event_id == c.event_id)
                .context("landing member unavailable")?;
            top = members.last().map(|m| m.change_id.as_str());
            recorded_tree = Some(tree);
            (
                Some(target_before),
                Some(&member.range_base),
                Some(&member.source_head),
                Some(&member.integrated_commit),
                Some(target_after),
            )
        } else {
            let event = self
                .events
                .iter()
                .find(|e| e.event_id == c.event_id)
                .context("closure event unavailable")?;
            match &event.payload {
                Payload::ChangeIntegrated {
                    target_before,
                    source_head,
                    integrated_commit,
                    ..
                } => (
                    Some(target_before),
                    Some(target_before),
                    Some(source_head),
                    Some(integrated_commit),
                    Some(integrated_commit),
                ),
                Payload::IntegrationAsserted {
                    target_before,
                    source_head,
                    integrated_commit,
                    ..
                } => (
                    target_before.as_ref(),
                    target_before.as_ref(),
                    Some(source_head),
                    Some(integrated_commit),
                    Some(integrated_commit),
                ),
                Payload::ChangeClosed {
                    integrated_commit, ..
                } => (None, None, None, integrated_commit.as_ref(), None),
                _ => anyhow::bail!("unexpected closure event"),
            }
        };
        let tree = commit.and_then(|rev| self.tree(rev, gaps));
        let target = c.target_branch.as_ref().and_then(|branch| {
            match gitio::branch_head(self.repo, branch) {
                Ok(tip) => Some(tip),
                Err(error) => {
                    gaps.push(format!("target {branch} unavailable: {error}"));
                    None
                }
            }
        });
        let mut reachable = None;
        if let (Some(tip), Some(rev)) = (&target, &c.integrated_commit) {
            let answer = self.read.rewrites()?.fate(rev)?;
            if !gitio::is_full_object_id(rev)
                || matches!(answer, Some(crate::rewrite::Fate::Dropped))
            {
                gaps.push(format!("no current commit for {rev}"));
            } else {
                match gitio::ancestry(self.repo, rev, tip) {
                    Ok(Ancestry::Ancestor) => reachable = Some(true),
                    Ok(Ancestry::NotAncestor) => reachable = Some(false),
                    Ok(Ancestry::Unanswered(why)) => gaps.push(why),
                    Err(error) => gaps.push(error.to_string()),
                }
            }
        }
        row["integration"] = json!({
            "event":c.event_id,"at":c.created_at,"origin":c.origin_replica_id,"kind":c.integration,"shape":c.shape,
            "target":c.target_branch,"target_before":before,"range_base":base,"source_head":head,
            "source_patchset":c.source_patchset_id,"integrated_commit":commit,"member_tree":tree,
            "landing":c.landing.as_ref().map(|l|json!({"attempt":l.attempt,"completion":l.completion_event_id,"tree":recorded_tree})),
            "target_after":after,"correspondence":c.correspondence,
            "projected":{"source_head":c.source_head,"range_base":c.range_base(),"integrated_commit":c.integrated_commit,
                "target_after":c.landing.as_ref().map(|l|&l.target_after).or(c.integrated_commit.as_ref())},
            "current_target":target,"reachable":reachable
        });
        row["gate_basis"] = self.gate_basis(c.authorization.as_ref(), top, receipts, gaps);
        Ok(())
    }

    fn gate_basis(
        &self,
        auth: Option<&crate::model::AuthorizationBasis>,
        top: Option<&str>,
        receipts: &mut Vec<Value>,
        gaps: &mut Vec<String>,
    ) -> Value {
        let Some(auth) = auth else {
            return json!({"status":"unrecorded"});
        };
        // A lower member can cite a gate run on the top member. Follow
        // only that completion's exact evidence references.
        let matches = |r: &Value, name: &str, id: &str| {
            r["event_id"] == id && r["gate"] == name && r["probe"].is_null()
        };
        let mut missing = Vec::new();
        let foreign = OnceCell::new();
        for (name, id) in &auth.gate_evidence {
            if receipts.iter().any(|r| matches(r, name, id)) {
                continue;
            }
            if let Some(change) = top.filter(|change| {
                *change != self.state.change_id && crate::ids::validate_id_component(change).is_ok()
            }) {
                let events = foreign.get_or_init(|| self.read.held_events(change));
                if let Ok(events) = events {
                    if let Some(receipt) = events
                        .iter()
                        .find(|e| e.event_id == *id && e.change_id == change)
                        .and_then(observation)
                        .filter(|r| matches(r, name, id))
                    {
                        receipts.push(receipt);
                        continue;
                    }
                }
            }
            gaps.push(format!("counted gate {name} receipt {id} unavailable"));
            missing.push(id);
        }
        let limits: BTreeMap<_, _> = auth
            .gates
            .iter()
            .filter(|(name, _)| auth.gate_evidence.contains_key(*name))
            .map(|(name, g)| {
                (
                    name,
                    json!({
                        "timeout_seconds":g.timeout,"budget_ms":g.budget_ms,"binds":g.binds
                    }),
                )
            })
            .collect();
        json!({
            "status":if auth.gate_evidence.is_empty(){"empty"}else{"recorded"},
            "evidence":auth.gate_evidence,"missing":missing,"limits":limits
        })
    }

    fn tree(&self, revision: &str, gaps: &mut Vec<String>) -> Option<String> {
        if gitio::is_full_object_id(revision) {
            if let Ok(tree) = gitio::commit_tree(self.repo, revision) {
                return Some(tree);
            }
        }
        gaps.push(format!("commit tree unavailable for {revision}"));
        None
    }

    fn probes(&self, row: &mut Value, gaps: &mut Vec<String>) -> Coverage {
        let state = self.state;
        let shipped = state
            .closure
            .as_ref()
            .is_some_and(|c| c.outcome == Closure::Integrated);
        let patchset = if shipped {
            state.closure_shipped_patchset()
        } else {
            state.latest_patchset()
        };
        let Some(ps) = patchset else {
            return Coverage::Missing("no patchset");
        };
        let Some((event, base, head)) = self.events.iter().find_map(|e| match &e.payload {
            Payload::PatchsetAdded {
                patchset_id,
                base,
                head,
                ..
            } if *patchset_id == ps.id => Some((e, base, head)),
            _ => None,
        }) else {
            return Coverage::Unknown("patchset event unavailable");
        };
        let exact = shipped
            && state
                .closure
                .as_ref()
                .is_some_and(|c| c.source_patchset_id.as_ref() == Some(&ps.id));
        let tree = self.tree(head, gaps);
        row["patchset"] = json!({
            "id":ps.id,"event":event.event_id,"origin":event.repository_id,"at":event.created_at,
            "role":if exact {"shipped"}else if shipped {"inferred"}else {"candidate"},
            "base":base,"head":head,"tree":tree,"projected_head":ps.head,"projected_base":ps.base,
            "brief":ps.brief_ref,"replayed_from":ps.replayed_identical_from,
            "claim_id":ps.claim_id,"claim_actor":ps.claim_actor
        });
        let Some(brief) = state.brief_for(ps) else {
            return Coverage::Missing("no bound brief");
        };
        let baseline = self.events.iter().find_map(|e| match &e.payload {
            Payload::BriefRecorded { base_revision, .. } if e.event_id == brief.event_id => {
                base_revision.as_deref()
            }
            _ => None,
        });
        row["brief"] = json!({"event":brief.event_id,"origin":brief.origin,"base":baseline,"projected_base":brief.base_revision,"version":ps.brief_version});
        if brief.acceptance_probes.is_empty() {
            return Coverage::Missing("no probes on bound brief");
        }
        let declarations = crate::declarations::for_change(self.repo, state);
        let gates = match &declarations {
            Ok(d) if !d.target_unreadable => Some(&d.gates),
            Ok(_) => {
                gaps.push("target declarations unavailable".to_string());
                None
            }
            Err(e) => {
                gaps.push(format!("probe bounds unavailable: {e:#}"));
                None
            }
        };
        let mut probes = Vec::new();
        let mut witnesses = BTreeMap::new();
        let local = row["repository"] == brief.origin;
        let distinct = crate::status::probe_base_dischargeable(baseline, head);
        let baseline_tree = baseline.and_then(|r| self.tree(r, gaps));
        row["brief"]["base_tree"] = json!(baseline_tree);
        for probe in &brief.acceptance_probes {
            let latest = |phase, revision: Option<&str>| {
                state.verifications.iter().rev().find(|entry| {
                    Some(entry.recorded_revision.as_str()) == revision
                        && state
                            .closure
                            .as_ref()
                            .is_none_or(|c| entry.event_id < c.event_id)
                        && entry.probe.as_ref().is_some_and(|p| {
                            p.brief_event_id == brief.event_id
                                && p.name == probe.name
                                && p.phase == phase
                        })
                })
            };
            let first = latest(ProbePhase::Baseline, baseline);
            let last = latest(ProbePhase::Final, Some(head));
            let bounds = gates.map(|g| g.effective_probe_bounds(probe));
            let pair = distinct
                && first.is_some_and(|e| {
                    e.result == VerifyResult::Fail
                        && !e.timed_out
                        && e.probe
                            .as_ref()
                            .is_some_and(|p| p.inconclusive_reason.is_none())
                })
                && last.is_some_and(|e| e.result == VerifyResult::Pass && !e.timed_out);
            let phases = first.zip(last);
            let live = phases
                .zip(bounds.as_ref())
                .map(|((first, last), b)| within_bounds(first, b) && within_bounds(last, b));
            let trees = phases.zip(baseline_tree.as_ref().zip(tree.as_ref())).map(
                |((first, last), (base_tree, head_tree))| {
                    phase_matches(first, base_tree) && phase_matches(last, head_tree)
                },
            );
            let (status, reason) = if !local {
                ("indeterminate", "foreign brief")
            } else if !shipped {
                ("missing", "not integrated")
            } else if !exact || row["integration"]["source_head"] != *head {
                ("indeterminate", "shipped source not established")
            } else if !distinct {
                ("indeterminate", "absent or identical baseline")
            } else if first.is_none() || last.is_none() {
                ("missing", "missing exact phase")
            } else if !pair {
                ("missing", "non-discriminating phase results")
            } else if trees != Some(true) || live.is_none() {
                ("indeterminate", "tree mismatch or unavailable inputs")
            } else if head != &ps.head || baseline != brief.base_revision.as_deref() {
                ("indeterminate", "rewritten source coordinates")
            } else if live == Some(false) {
                ("missing", "outside live bounds")
            } else {
                ("proved", "discriminating on shipped source")
            };
            probes.push(json!({"name":probe.name,"status":status,"reason":reason,
                "baseline":first.map(|e|&e.event_id),"final":last.map(|e|&e.event_id),
                "recorded_pair":pair,"live_bounds_satisfied":live,"historical_enforcement":null,
                "attested_phase":phases.map(|(a,b)|a.attested || b.attested),
                "live_bounds":bounds.as_ref().map(|b|json!({"timeout_seconds":b.timeout_seconds,"budget_ms":b.budget_ms,"sources":b.budget_sources}))}));
            for item in &probe.items {
                witnesses
                    .entry(item.clone())
                    .or_insert_with(Vec::new)
                    .push((probe.name.clone(), status));
            }
        }
        row["probes"] = Value::Array(probes);
        Coverage::Witnesses(witnesses)
    }
}

fn provisional(state: &ChangeState) -> Value {
    let obligations = crate::provisional::project_obligations(state);
    let mut rows = Vec::new();
    for (p, event) in obligations.iter().zip(&state.provisional_integrations) {
        let Payload::ChangeProvisionallyIntegrated {
            evaluated_tree,
            authorization,
            staging_before,
            ..
        } = &event.payload
        else {
            continue;
        };
        rows.push(json!({
            "event":p.event_id,"at":p.created_at,"origin":p.source_replica,"patchset":p.source_patchset_id,
            "source_head":p.source_head,"target":p.publication_target,"staging":p.staging_branch,
            "staging_before":staging_before,"commit":p.provisional_commit,"tree":evaluated_tree,
            "gate_evidence":authorization.gate_evidence,"disposition":p.disposition,"reason":p.reason,
            "refusal":p.refusal_event_id,"acceptance":p.integration_event_id,
            "accepted_patchset":p.accepted_patchset_id,"resolution":p.resolution_kind
        }));
    }
    Value::Array(rows)
}

// An attestation names a revision without claiming an observed checkout.
// A declared baseline overlay deliberately changes the tested tree.
fn phase_matches(entry: &VerificationEntry, tree: &str) -> bool {
    let overlay = entry
        .probe
        .as_ref()
        .is_some_and(|p| p.phase == ProbePhase::Baseline && !p.overlaid_paths.is_empty());
    !entry.tree_moved
        && entry.tree.as_deref().is_none_or(|t| t == tree)
        && (entry.attested
            || overlay
            || (entry.worktree_dirty != Some(true) && entry.tested_tree.as_deref() == Some(tree)))
}

fn within_bounds(
    entry: &VerificationEntry,
    bounds: &crate::gate_budget::EffectiveProbeBounds,
) -> bool {
    crate::status::probe_timeout_failure(
        entry.timed_out,
        entry.timing.run_ms,
        bounds.timeout_seconds,
    )
    .is_none()
        && bounds.budget_ms.is_none_or(|_| {
            crate::gate_budget::judge(
                bounds.budget_ms,
                &bounds.budget_sources,
                None,
                &entry.timing,
            )
            .accepted()
        })
}

enum Coverage {
    Unknown(&'static str),
    Missing(&'static str),
    Witnesses(BTreeMap<String, Vec<(String, &'static str)>>),
}

impl Coverage {
    fn for_item(&self, key: &ItemKey) -> Value {
        match self {
            Self::Unknown(reason) => json!({"status":"indeterminate","reason":reason}),
            Self::Missing(reason) => json!({"status":"missing","reason":reason}),
            Self::Witnesses(by_item) => {
                let Some(rows) = by_item.get(&format!("{}:{}", key.series, key.item)) else {
                    return json!({"status":"missing","reason":"no covering probe"});
                };
                let status = if rows.iter().any(|(_, s)| *s == "proved") {
                    "proved"
                } else if rows.iter().any(|(_, s)| *s == "indeterminate") {
                    "indeterminate"
                } else {
                    "missing"
                };
                json!({"status":status,"probes":rows.iter().map(|(n,_)|n).collect::<Vec<_>>()})
            }
        }
    }
}

// A verification result describes a command. A run header describes only
// the selected gates. Neither supplies a count of cases inside the command.
fn observation(event: &Event) -> Option<Value> {
    let mut row = match &event.payload {
        Payload::VerificationRecorded {
            gate,
            probe,
            run_id,
            revision,
            tree,
            tested_tree,
            result,
            exit_code,
            duration_ms,
            timing,
            timed_out,
            attested,
            runner,
            timeout_seconds,
            worktree_dirty,
            tree_moved,
            against_target,
            target_revision,
            landing,
            ..
        } => {
            // An inconclusive baseline uses the same result as a queue
            // refusal but carries a reason from an executed command.
            let inconclusive = probe
                .as_ref()
                .and_then(|p| p.inconclusive_reason.as_deref());
            let refused = *result == VerifyResult::NotAdmitted && inconclusive.is_none();
            let started = if *attested || (refused && exit_code.is_none()) {
                Some(false)
            } else if timing.run_ms.is_some() || exit_code.is_some() {
                Some(true)
            } else {
                None
            };
            let admitted = if refused {
                Some(false)
            } else {
                started.filter(|s| *s)
            };
            let zero = inconclusive == Some("zero-tests");
            json!({"kind":if *attested{"attested"}else{"direct"},"gate":gate,"probe":probe,"run_id":run_id,
                "revision":revision,"tree":tree,"tested_tree":tested_tree,
                "dirty":worktree_dirty,"tree_moved":tree_moved,
                "against_target":against_target,"target_revision":target_revision,"landing":landing,
                "result":result,"admitted":admitted,"command_started":started,
                "exit_code":exit_code,"runner":runner,
                "timed_out":timed_out,"timeout_seconds":timeout_seconds,"duration_ms":duration_ms,
                "timing":{"exclusive":timing.exclusive,"admission_ms":timing.admission_ms,
                    "wait_ms":timing.wait_ms,"prepare_ms":timing.prepare_ms,
                    "run_ms":timing.run_ms,"limit_ms":timing.execution_limit_ms,"limit_origin":timing.execution_limit_origin,
                    "budget":timing.budget_at_run.as_ref().map(|b|&b.verdict)},
                "cases":{"started":(zero || (refused && started==Some(false))).then_some(0),
                    "required":null,"timings":timing.check_timings}})
        }
        Payload::VerificationReused {
            run_id,
            gate,
            revision,
            tree,
            evidence_event_id,
            delta,
        } => json!({
            "kind":if delta.is_some(){"selected-out"}else{"reused"},"gate":gate,"run_id":run_id,
            "source_event":evidence_event_id,"revision":revision,"tree":tree,"command_started":false}),
        Payload::VerificationBaseReused {
            run_id,
            gate,
            revision,
            tree,
            witness,
        } => json!({
            "kind":"base-reused","gate":gate,"run_id":run_id,"baseline":witness.baseline_event_id,
            "revision":revision,"tree":tree,"target_revision":witness.target_revision,"command_started":false}),
        Payload::VerificationBypassed {
            gate,
            revision,
            tree,
            reason,
            ..
        } => json!({
            "kind":"bypassed","gate":gate,"revision":revision,"tree":tree,"reason":reason,"command_started":false}),
        _ => return None,
    };
    row["event_id"] = json!(event.event_id);
    row["change"] = json!(event.change_id);
    row["origin"] = json!(event.repository_id);
    row["at"] = json!(event.created_at);
    Some(row)
}
