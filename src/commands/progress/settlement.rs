//! Pull-only intent traversal. A project number denotes one resolved journal.
//! An omitted qualifier is relative to the owning series, including on a
//! dependency reached through another project.

use super::reader::{recorded_stage, ItemRow, Ledger};
use super::Ctx;
use crate::journal::{self, milestone, series, JournalEvent};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use serde_json::{json, Value};
use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::rc::Rc;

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
}

impl Project {
    fn events(&self) -> Result<&[JournalEvent]> {
        self.log
            .get_or_init(|| self.read().map_err(|e| format!("{e:#}")))
            .as_deref()
            .map_err(|e| anyhow::anyhow!("{e}"))
    }

    fn read(&self) -> Result<Vec<JournalEvent>> {
        for path in [&self.dir, &self.dir.join("events.jsonl")] {
            let meta = path
                .symlink_metadata()
                .with_context(|| format!("cannot inspect {}", path.display()))?;
            ensure!(!meta.is_symlink(), "redirected journal");
        }
        crate::perf::count("journal_projections", 1);
        journal::read_events_strict_in(&self.dir)?.context("missing journal log")
    }

    fn storage(&self, file: &str) -> Result<&'static str> {
        ensure!(
            series::bare_artifact_kind(file).is_some(),
            "invalid artifact name"
        );
        journal::ensure_storage_settled(&self.dir, self.events()?, file)?;
        journal::open_artifact_body_nofollow(&self.dir, file)?.context("artifact unavailable")?;
        Ok(if self.dir.join(file).try_exists()? {
            "live"
        } else {
            "archived"
        })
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
    unknowns: Vec<Value>,
}

impl Report {
    fn gap(&mut self, subject: impl Serialize, reason: impl ToString) {
        self.unknowns
            .push(json!({"subject":subject, "reason":reason.to_string()}));
    }
}

#[derive(Default)]
struct Scope {
    projects: Vec<Project>,
    slugs: BTreeMap<String, Reading<usize>>,
    series: BTreeMap<(usize, String), Reading<Rc<series::Series>>>,
    artifacts: BTreeMap<(usize, String), Value>,
    roots: BTreeSet<(usize, String)>,
    changes: BTreeSet<(String, String)>,
    repositories: BTreeMap<String, Option<PathBuf>>,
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
                }
                match p.storage(file) {
                    Ok(storage) => fact["storage"] = json!(storage),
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
        json!({"discussion":discussion,"question":question,"facts":facts})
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
        let root = self
            .repositories
            .entry(repository.clone())
            .or_insert_with(|| Some(store.root.clone()));
        if root.as_ref() != Some(&store.root) {
            *root = None;
            for row in &mut self.report.changes {
                if row["repository"] == *repository {
                    row["stage"] = json!("unknown");
                    row["closure"] = Value::Null;
                }
            }
            anyhow::bail!("multiple ledger roots for repository {repository}");
        }
        let id = (repository.clone(), change.to_string());
        if self.changes.insert(id) {
            let mut row =
                json!({"repository":repository,"change":change,"stage":"unknown","closure":null});
            match ledger.state(change) {
                Ok(Some(state)) => {
                    row["stage"] = json!(recorded_stage(&state, &mut ItemRow::of(item)));
                    row["closure"] = json!(state.closure.as_ref().map(|c| c.outcome));
                }
                Ok(None) => self.report.gap(&row, "change absent from ledger"),
                Err(error) => self.report.gap(&row, format!("{error:#}")),
            }
            self.report.changes.push(row);
        }
        Ok(json!({"project":project,"repository":repository,"change":change}))
    }

    fn item(&mut self, key: &ItemKey, item: &series::Item) {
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
        self.report.items.push(json!({
            "key":key, "in_root":self.roots.contains(&(project,key.series.clone())),
            "title":item.title,"state":item.state,"note":item.note,"wave":item.wave,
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
            self.item(&key, item);
            if let Some(to) = &item.transferred_to {
                match self.destination(&key, to) {
                    Ok(dest) => stack.push(Step::Enter(dest)),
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
        self.report
    }
}

pub(crate) fn report(ctx: &Ctx, root: Root<'_>, json: bool) -> Result<i32> {
    let mut scope = Scope::default();
    scope.projects.push(Project {
        dir: journal::resolve_dir(&ctx.cwd)?,
        ledger: Ledger::local(ctx),
        log: OnceCell::new(),
    });
    let selected = scope.select(root)?;
    scope.walk(selected);
    let report = scope.finish();
    if json {
        #[derive(Serialize)]
        struct Document {
            schema: &'static str,
            coverage_judgment: &'static str,
            partial: bool,
            #[serde(flatten)]
            report: Report,
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&Document {
                schema: SETTLEMENT_SCHEMA,
                coverage_judgment: "missing",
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
        println!("Settlement intent{status} · coverage judgment missing");
        for (kind, rows) in [
            ("root", std::slice::from_ref(&report.root)),
            ("project", report.projects.as_slice()),
            ("series", report.series.as_slice()),
            ("item", report.items.as_slice()),
            ("change", report.changes.as_slice()),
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
