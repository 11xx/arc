use super::*;

/// Read each reported project's ledger once for what the backlog does not
/// carry. Failures belong to this observation even when an earlier read of
/// the ledger succeeded.
pub(super) fn report_ledger_facts(
    collected: &CollectedBacklog,
    mut facts_of: impl FnMut(
        &crate::registry::Project,
        chrono::DateTime<chrono::Utc>,
    ) -> (Option<report::LedgerFacts>, Vec<CollectionFailure>),
) -> (
    BTreeMap<String, report::LedgerFacts>,
    Vec<CollectionFailure>,
) {
    let observed = observed_at(&collected.backlog);
    let reported: BTreeSet<&str> = collected
        .backlog
        .projects
        .iter()
        .map(|project| project.journal_dir.as_str())
        .collect();
    let mut facts = BTreeMap::new();
    let mut failures = Vec::new();
    for project in &collected.registered {
        if project.retired.is_some()
            || !project.reachable
            || !collected.scope.includes(project.anchor.as_deref())
        {
            continue;
        }
        let key = project.journal_dir.display().to_string();
        if !reported.contains(key.as_str()) {
            continue;
        }
        let (ledger, failed) = facts_of(project, observed);
        failures.extend(failed);
        if let Some(ledger) = ledger {
            facts.insert(key, ledger);
        }
    }
    (facts, failures)
}

/// When `backlog`'s observation finished, which every age it reports is
/// measured against.
pub(super) fn observed_at(backlog: &Backlog) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::parse_from_rfc3339(&backlog.observation.finished_at)
        .ok()
        .map(|at| at.with_timezone(&chrono::Utc))
        .unwrap_or_else(chrono::Utc::now)
}

/// One project's ledger facts as of `observed`: how long every open change
/// has been open, and which closed changes left a worktree on disk. `None`
/// for a project with no ledger, or one that could not be read, which the
/// failures name.
pub(super) fn project_ledger_facts(
    project: &crate::registry::Project,
    observed: chrono::DateTime<chrono::Utc>,
) -> (Option<report::LedgerFacts>, Vec<CollectionFailure>) {
    let label = project.label();
    let mut failures = Vec::new();
    let Some(root) = &project.ledger else {
        return (None, failures);
    };
    let anchor = project.anchor.clone();
    let opened = match anchor.as_deref() {
        Some(anchor) => Store::open_at_for(root, anchor),
        None => Store::open_at(root),
    };
    let states = opened
        .and_then(|store| store.context("ledger is missing"))
        .and_then(|store| {
            let candidates = super::super::candidate::load_ledger(&store)?;
            let states = store.readable_states_shared()?;
            let unreadable = store
                .list_change_ids()?
                .into_iter()
                .filter(|id| !states.contains_key(id))
                .collect::<Vec<_>>();
            let pending = super::super::provisional::pending_transitions(
                anchor.as_deref().unwrap_or(root),
                &store,
            )?;
            Ok((states, candidates, unreadable, pending))
        });
    let (states, candidates, unreadable, pending) = match states {
        Ok(states) => states,
        Err(error) => {
            failures.push(CollectionFailure {
                project: label,
                anchor: anchor.as_ref().map(|path| path.display().to_string()),
                component: "report-ledger",
                reason: format!("{error:#}"),
            });
            return (None, failures);
        }
    };
    if !unreadable.is_empty() {
        failures.push(CollectionFailure {
            project: label.clone(),
            anchor: anchor.as_ref().map(|path| path.display().to_string()),
            component: "report-ledger",
            reason: format!("unreadable changes: {}", unreadable.join(", ")),
        });
    }
    let mut ledger = report::LedgerFacts {
        unjudged_siblings: unjudged_siblings(&candidates),
        unfinished_provisional_integrations: pending
            .into_iter()
            .map(|row| serde_json::to_value(row).expect("serializable pending transition"))
            .collect(),
        ..Default::default()
    };
    let canonical_anchor = anchor
        .as_ref()
        .and_then(|anchor| anchor.canonicalize().ok());
    for (change_id, state) in states.iter() {
        ledger.provisional_integrations.extend(
            crate::provisional::unresolved_at(state, observed)
                .into_iter()
                .map(|row| serde_json::to_value(row).expect("serializable provisional obligation")),
        );
        match &state.closure {
            None => {
                let days = u64::try_from((observed - state.opened_at).num_days()).unwrap_or(0);
                if let Some(brief) = state.latest_brief() {
                    let keys = report::BriefKeys {
                        plan: brief.plan_ref.clone().zip(brief.plan_slice.clone()),
                        digest: crate::journal_exchange::body_digest(&brief.body),
                    };
                    ledger.open_briefs.insert(change_id.clone(), keys);
                }
                ledger
                    .open
                    .insert(change_id.clone(), (state.title.clone(), days));
            }
            Some(_) => {
                // A change begun without a worktree records the main
                // checkout, which outlives every change by design; only
                // a separate checkout left behind is worth a look.
                let separate = |path: &&str| {
                    let path = Path::new(path);
                    path.exists()
                        && (anchor.is_none() || path.canonicalize().ok() != canonical_anchor)
                };
                if let Some(worktree) = state.worktree.as_deref().filter(separate) {
                    ledger
                        .closed_worktrees
                        .push((change_id.clone(), worktree.to_string()));
                }
            }
        }
    }
    (Some(ledger), failures)
}

/// For each promoted candidate, the registrations answering the same brief
/// version that nobody has judged, as (change, promoted, unjudged).
pub(super) fn unjudged_siblings(
    ledger: &super::super::candidate::Ledger,
) -> Vec<(String, String, Vec<String>)> {
    let mut facts: Vec<(String, String, Vec<String>)> = Vec::new();
    for selection in ledger.selections() {
        if ledger.promotion_of(&selection.event_id).is_none() {
            continue;
        }
        let Some(promoted) = ledger.registration(&selection.candidate_id) else {
            continue;
        };
        let unjudged: Vec<String> = ledger
            .siblings(promoted)
            .into_iter()
            .filter(|sibling| ledger.judgements_of(&sibling.candidate_id).is_empty())
            .filter(|sibling| {
                // A sibling that was itself promoted was judged by selection.
                !ledger.selections().any(|other| {
                    other.candidate_id == sibling.candidate_id
                        && ledger.promotion_of(&other.event_id).is_some()
                })
            })
            .map(|sibling| sibling.candidate_id.clone())
            .collect();
        let known = facts.iter().any(|(change, candidate, _)| {
            change == &selection.change_id && candidate == &promoted.candidate_id
        });
        if !unjudged.is_empty() && !known {
            facts.push((
                selection.change_id.clone(),
                promoted.candidate_id.clone(),
                unjudged,
            ));
        }
    }
    facts
}

/// The workspace backlog classified by the report's rules, with deltas
/// against a previous report when one is given.
pub(super) fn workspace_report(
    ctx: &Ctx,
    scope: WorkspaceScope,
    previous: Option<&Path>,
    show_retired: bool,
    journal: RowRead,
    json: bool,
) -> Result<i32> {
    let listed = Listed {
        unreachable: false,
        retired: show_retired,
    };
    let mut collected =
        collect_backlog(ctx, None, journal, scope, listed, RankBasis::Blocking, true)?;
    let (ledgers, failures) = report_ledger_facts(&collected, project_ledger_facts);
    let previous = match previous {
        Some(path) => Some(previous_report(path, &collected.scope.view())?),
        None => None,
    };
    let report = build_report(
        ctx,
        &mut collected,
        &ledgers,
        failures,
        previous.as_ref(),
        &mut Default::default(),
    )?;
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        report.render();
    }
    Ok(if collected.partial { 16 } else { 0 })
}

/// The report at `path`, which a report of `scope` is compared against: an
/// `arc workspace report --json` of the same schema and scope.
pub(super) fn previous_report(path: &Path, scope: &impl Serialize) -> Result<serde_json::Value> {
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("cannot read previous report {}", path.display()))?;
    let value: serde_json::Value = serde_json::from_str(&raw)
        .with_context(|| format!("previous report {} is not JSON", path.display()))?;
    let schema = value.get("schema").and_then(serde_json::Value::as_str);
    ensure!(
        schema == Some(report::SCHEMA),
        "previous report {} has schema {:?}; expected {}",
        path.display(),
        schema.unwrap_or("none"),
        report::SCHEMA
    );
    ensure!(
        value.get("scope") == Some(&serde_json::to_value(scope)?),
        "previous report {} has a different workspace scope; compare the same scope or start without --previous",
        path.display()
    );
    Ok(value)
}

/// The report of `collected` and its ledger facts, compared with `previous`
/// when one is given. Each failure enters the collection manifest and marks
/// the collection partial; every artifact that left the backlog since
/// `previous` is looked up in its journal, hot and archived, so its reason is
/// the recorded one.
pub(super) fn build_report(
    ctx: &Ctx,
    collected: &mut CollectedBacklog,
    ledgers: &BTreeMap<String, report::LedgerFacts>,
    mut failures: Vec<CollectionFailure>,
    previous: Option<&serde_json::Value>,
    health: &mut std::collections::HashMap<PathBuf, Vec<crate::git_health::Finding>>,
) -> Result<report::Report> {
    let mut fates = BTreeMap::new();
    if let Some(previous) = previous {
        let anchors: BTreeMap<String, String> = previous
            .get("projects")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|project| {
                Some((
                    project.get("project")?.as_str()?.to_string(),
                    project.get("anchor")?.as_str()?.to_string(),
                ))
            })
            .collect();
        let mut wanted: BTreeMap<(String, String), Vec<(String, String)>> = BTreeMap::new();
        for (project, file, dir) in report::departed(&collected.backlog, previous) {
            let (Some(dir), Some(anchor)) = (dir, anchors.get(&project).cloned()) else {
                continue;
            };
            wanted
                .entry((dir, anchor))
                .or_default()
                .push((project, file));
        }
        for ((dir, anchor), files) in wanted {
            let dir = PathBuf::from(dir);
            let anchor = PathBuf::from(anchor);
            let observation = (|| -> Result<_> {
                let facts = crate::journal::reconciliation_facts(&dir)?;
                let mut entries = Vec::new();
                for archived in [false, true] {
                    entries.extend(crate::journal::inventory_artifacts(
                        ctx, &dir, &anchor, archived,
                    )?);
                }
                Ok((facts, entries))
            })();
            let (facts, entries) = match observation {
                Ok(observation) => observation,
                Err(error) => {
                    let projects: BTreeSet<_> = files.iter().map(|(project, _)| project).collect();
                    for project in projects {
                        failures.push(CollectionFailure {
                            project: project.clone(),
                            anchor: Some(anchor.display().to_string()),
                            component: "departure-journal",
                            reason: format!(
                                "cannot reconcile departures in {}: {error:#}",
                                dir.display()
                            ),
                        });
                    }
                    continue;
                }
            };
            for (project, file) in files {
                if facts.relocated.contains_key(&file) {
                    fates.insert(
                        (project, file),
                        report::Fate {
                            explanation: "relocated".to_string(),
                            storage: "relocated".to_string(),
                            resolution: None,
                            superseded_by: None,
                        },
                    );
                    continue;
                }
                if let Some(entry) = entries.iter().find(|entry| entry.file == file) {
                    let reconciled = reconcile_artifact(entry, &facts);
                    fates.insert(
                        (project, file),
                        report::Fate {
                            explanation: reconciled.explanation.to_string(),
                            storage: reconciled.storage,
                            resolution: reconciled.resolution,
                            superseded_by: reconciled.superseded_by,
                        },
                    );
                }
            }
        }
    }
    for failure in failures {
        let collection = &mut collected.backlog.collection;
        if !collection
            .failures
            .iter()
            .any(|prior| prior.project == failure.project)
        {
            if let Some(project) = collected
                .backlog
                .projects
                .iter()
                .find(|project| project.project == failure.project)
            {
                collection.failed += 1;
                if project.is_empty() {
                    collection.empty -= 1;
                } else {
                    collection.non_empty -= 1;
                }
            }
        }
        collection.failures.push(failure);
        collected.partial = true;
    }
    collected.backlog.observation.finished_at =
        chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let mut report = report::build(&collected.backlog, previous, &fates, ledgers);
    let libraries: BTreeMap<_, _> = collected
        .backlog
        .projects
        .iter()
        .filter_map(|project| Some((project.journal_dir.as_str(), project.library.as_ref()?)))
        .collect();
    report.attach_libraries(&libraries);
    report.attach_progress(
        &collected
            .backlog
            .projects
            .iter()
            .filter_map(|project| Some((project.journal_dir.as_str(), project.progress.as_ref()?)))
            .collect(),
    );
    report.attach_milestones(
        &collected
            .backlog
            .projects
            .iter()
            .filter_map(|project| {
                Some((project.journal_dir.as_str(), project.milestones.as_ref()?))
            })
            .collect(),
    );
    report.attach_git_health(health);
    Ok(report)
}
