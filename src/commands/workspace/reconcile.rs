//! Workspace associations are projections over selected journal identities.
//! A reference cannot add its target to the selection.
use super::*;
use crate::journal::recurrence::{self, Filing, Local, Observation, Origin, Target};
use crate::registry::Project;
use serde_json::{json, Value};

const SCHEMA: &str = "arc-workspace-reconcile/1";

#[derive(PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(tag = "rule", rename_all = "kebab-case")]
enum Basis<'a> {
    KeyedSource {
        #[serde(flatten)]
        source: &'a Origin,
        route: Option<&'a str>,
    },
    DeclaredTarget {
        journal_dir: &'a Path,
        file: &'a str,
        entry: Option<&'a str>,
        digest: &'a str,
        storage: &'a str,
        route: Option<&'a str>,
    },
    Promotion {
        journal_dir: &'a Path,
        repository_id: &'a str,
        change_id: &'a str,
        slice: Option<&'a str>,
        route: Option<&'a str>,
    },
    Feedback {
        journal_dir: &'a Path,
        key: &'a str,
        route: &'a str,
    },
    FeedbackKey {
        key: &'a str,
        route: &'a str,
    },
    ItemKey {
        item_key: &'a str,
        route: Option<&'a str>,
    },
}

#[derive(Clone, Copy)]
struct Hit<'a> {
    project: &'a Project,
    file: &'a str,
    filing: &'a Filing,
    observation: &'a Observation,
}

impl Hit<'_> {
    fn row(&self) -> Value {
        let dir = self.project.journal_dir.display().to_string();
        json!({
            "journal_dir":dir, "slug":self.project.slug, "file":self.file,
            "storage":self.filing.storage, "feedback_key":self.filing.feedback_key,
            "route":self.filing.route, "disposition":self.filing.disposition,
            "observation":self.observation,
            "feedback":self.filing.feedback_key.as_ref().map(|_|format!("arc feedback --list -- {}",shell_quote(&self.project.slug))),
            "inspect":format!("ARC_JOURNAL_DIR={} arc journal reconcile --history -- {}",
                shell_quote(&dir),shell_quote(self.file))
        })
    }
}

#[derive(Default)]
struct Index<'a> {
    groups: BTreeMap<Basis<'a>, Vec<Hit<'a>>>,
    unavailable: BTreeSet<(&'a Path, &'a str, &'static str)>,
}

impl<'a> Index<'a> {
    fn add(&mut self, basis: Basis<'a>, hit: Hit<'a>) {
        self.groups.entry(basis).or_default().push(hit);
    }

    fn missing(&mut self, hit: Hit<'a>, reason: &'static str) {
        self.unavailable
            .insert((&hit.project.journal_dir, hit.file, reason));
    }

    fn target(&mut self, hit: Hit<'a>, target: &'a Target, owners: &'a Owners<'a>) {
        let dir = match &target.project {
            None => &hit.project.journal_dir,
            Some(slug) => {
                let Some(Some(dir)) = owners.by_slug.get(slug.as_str()) else {
                    self.missing(hit, "target owner unselected, ambiguous or unavailable");
                    return;
                };
                *dir
            }
        };
        let Some(destination) = owners
            .observed
            .get(dir)
            .and_then(|local| local.files.get(&target.file))
        else {
            self.missing(hit, "target not observed");
            return;
        };
        if destination.digest != target.digest {
            self.missing(hit, "target basis changed");
            return;
        }
        self.add(
            Basis::DeclaredTarget {
                journal_dir: dir,
                file: &target.file,
                entry: target.entry.as_deref(),
                digest: &target.digest,
                storage: destination.storage,
                route: hit.filing.route.as_deref(),
            },
            hit,
        );
    }

    fn collect(&mut self, project: &'a Project, local: &'a Local, owners: &'a Owners<'a>) {
        for (file, filing) in &local.files {
            let route = filing.route.as_deref();
            for observation in &filing.observations {
                let hit = Hit {
                    project,
                    file,
                    filing,
                    observation,
                };
                if let Some(source) = &observation.provenance {
                    self.add(Basis::KeyedSource { source, route }, hit);
                    self.add(
                        Basis::ItemKey {
                            item_key: &source.item_key,
                            route,
                        },
                        hit,
                    );
                }
                if let (Some(key), Some(route)) = (&filing.feedback_key, route) {
                    self.add(
                        Basis::Feedback {
                            journal_dir: &project.journal_dir,
                            key,
                            route,
                        },
                        hit,
                    );
                    self.add(Basis::FeedbackKey { key, route }, hit);
                }
                if let Some(target) = &observation.target {
                    self.target(hit, target, owners);
                }
                if matches!(observation.event.as_str(), "note" | "transition") {
                    if let Some(decision) = &filing.decision {
                        self.target(hit, decision, owners);
                    }
                    for promotion in &filing.promotions {
                        let Some(Some(dir)) = promotion
                            .anchor
                            .as_deref()
                            .and_then(|anchor| owners.by_anchor.get(Path::new(anchor)))
                        else {
                            self.missing(
                                hit,
                                "promotion owner unselected, ambiguous or unavailable",
                            );
                            continue;
                        };
                        self.add(
                            Basis::Promotion {
                                journal_dir: dir,
                                repository_id: &promotion.repository_id,
                                change_id: &promotion.change_id,
                                slice: promotion.slice.as_deref(),
                                route,
                            },
                            hit,
                        );
                    }
                }
            }
        }
    }
}

#[derive(Default)]
struct Owners<'a> {
    by_slug: BTreeMap<&'a str, Option<&'a PathBuf>>,
    by_anchor: BTreeMap<&'a Path, Option<&'a PathBuf>>,
    observed: BTreeMap<&'a PathBuf, Local>,
}

fn group(basis: &Basis<'_>, hits: &mut [Hit<'_>], projects: usize, limit: usize) -> Value {
    hits.sort_by_key(|h| {
        (
            h.observation.at,
            &h.project.journal_dir,
            h.file,
            &h.observation.evidence_id,
        )
    });
    let mut sources = BTreeSet::new();
    let mut unkeyed = 0;
    let mut evidence = 0;
    let first_disposition = hits
        .iter()
        .filter_map(|h| h.filing.disposition.as_ref()?.at)
        .min();
    let mut after = 0;
    for hit in hits.iter() {
        let obs = hit.observation;
        evidence += usize::from(obs.event == "evidence");
        if let Some(source) = &obs.provenance {
            if !sources.insert(source) {
                continue;
            }
        } else {
            unkeyed += 1;
        }
        if first_disposition
            .zip(obs.at)
            .is_some_and(|(closed, at)| at > closed)
        {
            after += 1;
        }
    }
    let rows: Vec<_> = hits.iter().take(limit).map(Hit::row).collect();
    json!({
        "basis":basis, "projects":projects, "occurrences":hits.len(),
        "observations":sources.len()+unkeyed, "unkeyed":unkeyed, "evidence_blocks":evidence,
        "first_at":hits.iter().filter_map(|h|h.observation.at).min(),
        "last_at":hits.iter().filter_map(|h|h.observation.at).max(),
        "first_disposition_at":first_disposition, "after_disposition":first_disposition.map(|_|after),
        "omitted":hits.len()-rows.len(), "rows":rows,
    })
}

fn render(report: &Value) {
    for (section, label) in [("groups", "group"), ("hints", "hint")] {
        for row in report[section].as_array().unwrap() {
            let basis = &row["basis"];
            let fields = basis
                .as_object()
                .unwrap()
                .iter()
                .filter(|(k, v)| *k != "rule" && !v.is_null())
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(" ");
            println!("{label} {} {fields}", basis["rule"].as_str().unwrap());
            println!(
                "  {} projects, {} occurrences, {} observations, {} evidence blocks",
                row["projects"], row["occurrences"], row["observations"], row["evidence_blocks"]
            );
            let after = row["after_disposition"]
                .as_u64()
                .map(|n| format!(", {n} after disposition"))
                .unwrap_or_default();
            println!(
                "  {} to {}{after}",
                row["first_at"].as_str().unwrap_or("?"),
                row["last_at"].as_str().unwrap_or("?")
            );
            let mut seen = BTreeSet::new();
            for hit in row["rows"].as_array().unwrap() {
                let inspect = hit["inspect"].as_str().unwrap();
                if seen.insert(inspect) {
                    println!("  {inspect}");
                }
                if let Some(feedback) = hit["feedback"].as_str() {
                    if seen.insert(feedback) {
                        println!("  {feedback}");
                    }
                }
            }
            if row["omitted"] != 0 {
                println!("  {} occurrences omitted", row["omitted"]);
            }
        }
    }
    for gap in report["unavailable"].as_array().unwrap() {
        println!(
            "  {}::{}: {}",
            gap["journal_dir"],
            gap["file"],
            gap["reason"].as_str().unwrap()
        );
    }
    println!("coverage: {}", report["coverage"].as_str().unwrap());
    for list in ["groups", "hints", "unavailable"] {
        let omitted = &report["omitted"][list];
        if omitted != 0 {
            println!("  {omitted} {list} omitted");
        }
    }
}

pub(super) fn report(
    scope: WorkspaceScope,
    show_retired: bool,
    limit: usize,
    json: bool,
) -> Result<i32> {
    let scope = ResolvedWorkspaceScope::resolve(scope)?;
    let cfg = crate::config::load()?;
    let mut discovery_gaps = Vec::new();
    let root = match &scope {
        ResolvedWorkspaceScope::Under(path) => Some(path.as_path()),
        ResolvedWorkspaceScope::Global => None,
    };
    let registered = match crate::registry::scoped_journal_projects(&cfg, root, &mut discovery_gaps)
    {
        Ok(found) => {
            for path in found.truncated_relative_prefixes {
                discovery_gaps.push(format!(
                    "relative discovery truncated under {}",
                    path.display()
                ));
            }
            found.projects
        }
        Err(e) => {
            discovery_gaps.push(format!("cannot enumerate registry: {e:#}"));
            Vec::new()
        }
    };
    let mut collection = CollectionManifest::default();
    let mut owners = Owners::default();
    let mut retired = Vec::new();
    let mut projects = Vec::new();
    for project in &registered {
        let selected = scope.includes(project.anchor.as_deref());
        if let Some(retirement) = &project.retired {
            if selected {
                collection.retired += 1;
                if show_retired {
                    retired.push(RetiredProject::of(project, retirement));
                }
            }
            continue;
        }
        collection.discovered += 1;
        if !selected {
            collection.skipped += 1;
            continue;
        }
        collection.selected += 1;
        let dir = &project.journal_dir;
        let mut failure = |component, reason| {
            collection.failed += 1;
            collection.failures.push(CollectionFailure {
                project: dir.display().to_string(),
                anchor: project.anchor.as_ref().map(|a| a.display().to_string()),
                component,
                reason,
            });
        };
        let Some(anchor) = project.anchor.as_deref().filter(|_| project.reachable) else {
            failure("anchor", "anchor unavailable or unresolved".into());
            continue;
        };
        if dir.to_str().is_none() || anchor.to_str().is_none() {
            failure(
                "anchor",
                "registration path cannot be represented in JSON".into(),
            );
            continue;
        }
        let local = match recurrence::read(dir) {
            Ok(local) => local,
            Err(e) => {
                failure("journal", format!("{e:#}"));
                continue;
            }
        };
        if let Some(gap) = local.gaps.first() {
            failure("journal", gap.clone());
        } else if local.files.is_empty() {
            collection.empty += 1;
        } else {
            collection.non_empty += 1;
        }
        projects.push(
            json!({"slug":project.slug,"journal_dir":dir,"anchor":anchor,
            "filings":local.files.len(),"coverage":local}),
        );
        owners
            .by_anchor
            .entry(anchor)
            .and_modify(|p| *p = None)
            .or_insert(Some(dir));
        owners
            .by_slug
            .entry(&project.slug)
            .and_modify(|p| *p = None)
            .or_insert(Some(dir));
        owners.observed.insert(dir, local);
    }

    let mut index = Index::default();
    for project in &registered {
        if let Some(local) = owners.observed.get(&project.journal_dir) {
            index.collect(project, local, &owners);
        }
    }
    let mut groups = Vec::new();
    let mut hints = Vec::new();
    let mut omitted_groups = 0;
    let mut omitted_hints = 0;
    let mut truncated = false;
    for (basis, mut hits) in index.groups {
        if hits.len() < 2 {
            continue;
        }
        let count = hits
            .iter()
            .map(|h| &h.project.journal_dir)
            .collect::<BTreeSet<_>>()
            .len();
        let hint = matches!(basis, Basis::FeedbackKey { .. } | Basis::ItemKey { .. });
        if matches!(basis, Basis::ItemKey { .. })
            && hits
                .iter()
                .all(|h| h.observation.provenance == hits[0].observation.provenance)
        {
            continue;
        }
        if count < 2 && !matches!(basis, Basis::Feedback { .. }) {
            continue;
        }
        let (out, omitted) = if hint {
            (&mut hints, &mut omitted_hints)
        } else {
            (&mut groups, &mut omitted_groups)
        };
        if out.len() == limit {
            *omitted += 1;
            truncated = true;
            continue;
        }
        truncated |= hits.len() > limit;
        out.push(group(&basis, &mut hits, count, limit));
    }
    let unavailable: Vec<_> = index
        .unavailable
        .iter()
        .take(limit)
        .map(|(dir, file, reason)| json!({"journal_dir":dir,"file":file,"reason":reason}))
        .collect();
    let omitted_refs = index.unavailable.len() - unavailable.len();
    let partial = !discovery_gaps.is_empty() || collection.failed != 0;
    let report = json!({"schema":SCHEMA,"scope":scope.view(),"collection":collection,
        "coverage":if partial {"partial"} else if !unavailable.is_empty() {"unknown targets"} else {"observed"},
        "discovery_gaps":discovery_gaps,"projects":projects,"retired":retired,
        "groups":groups,"hints":hints,"unavailable":unavailable,"limit":limit,
        "truncated":truncated || omitted_refs>0,
        "omitted":{"groups":omitted_groups,"hints":omitted_hints,"unavailable":omitted_refs}});
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        render(&report);
        for row in &retired {
            row.render();
        }
        render_collection(&collection);
    }
    for gap in discovery_gaps {
        eprintln!("{gap}");
    }
    for failure in collection.failures {
        eprintln!(
            "cannot read {} [{}]: {}",
            failure.project, failure.component, failure.reason
        );
    }
    Ok(if partial { 16 } else { 0 })
}
