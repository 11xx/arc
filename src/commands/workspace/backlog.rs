use super::*;

/// A project's library, shared between its retained read and report without
/// copying rows or projecting them through intermediate JSON values.
#[derive(Clone, Debug)]
pub(super) struct Library(std::sync::Arc<Vec<LibraryRow>>);

impl Serialize for Library {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

#[derive(Debug, Serialize)]
pub(super) struct LibraryRow {
    project: String,
    title: String,
    #[serde(flatten)]
    artifact: crate::journal::LibraryEntry,
}

/// Which fields the caller consumes from each project.
#[derive(Clone, Copy)]
pub(super) struct RowRead {
    /// Only the backlog publishes movement and debt paths. Report and watch
    /// classify inbox predicates and debt declarations without those ranges.
    pub(super) ranges: bool,
    pub(super) items: bool,
    pub(super) library: bool,
    pub(super) progress: bool,
    pub(super) series_summary: bool,
    pub(super) milestones: bool,
}

/// Observe one reachable project into its backlog row.
///
/// Components are read independently: a failed ledger read still leaves the
/// journal facts readable, and each failure is named on the row so the empty
/// half cannot pass for an empty project.
pub(super) fn project_row(
    ctx: &Ctx,
    project: &crate::registry::Project,
    anchor: &Path,
    cutoff: Option<chrono::DateTime<chrono::Utc>>,
    journal: RowRead,
    shared_registry: Option<&super::super::progress::reader::Registry>,
) -> ProjectBacklog {
    let mut failures: Vec<ComponentFailure> = Vec::new();
    let mut dependencies = BTreeSet::new();
    let shared = shared_registry.map(|registry| (registry, project.slug.as_str()));

    // Inventory, fork history and inbox all consult change states. Publish
    // the whole ledger read before their per-change reads can race it.
    let queues = match &project.ledger {
        Some(root) => ledger_queues(root, anchor, journal.ranges).unwrap_or_else(|error| {
            failures.push(ComponentFailure {
                component: "ledger",
                reason: format!("{error:#}"),
            });
            LedgerQueues::default()
        }),
        None => LedgerQueues::default(),
    };
    let (changes, (open_queue, forks, library, progress, series_summary, milestones)) =
        std::thread::scope(|scope| {
            let beside = scope.spawn(|| {
                (
                    crate::journal::collect_open_in(ctx, &project.journal_dir, anchor, None, true),
                    fork_inventory(ctx, anchor),
                    journal
                        .library
                        .then(|| crate::journal::library_artifacts(&project.journal_dir)),
                    journal.progress.then(|| {
                        super::super::progress::project_series(
                            &project.journal_dir,
                            Some(anchor),
                            shared,
                            chrono::Utc::now(),
                            &mut dependencies,
                        )
                    }),
                    if journal.series_summary {
                        super::super::progress::project_series(
                            &project.journal_dir,
                            Some(anchor),
                            shared,
                            chrono::Utc::now(),
                            &mut BTreeSet::new(),
                        )
                        .ok()
                        .unwrap_or_default()
                        .into_iter()
                        .map(|series| ActiveSeriesSummary {
                            topic: crate::journal::parse_artifact_name(&series.file)
                                .map(|(_, topic, _)| topic)
                                .unwrap_or_else(|| series.file.clone()),
                            title: series.title,
                            complete: series.counts.complete,
                            items: series.counts.items,
                            in_flight: series.counts.in_flight,
                            open: series.counts.open,
                            closed: series.counts.closed,
                        })
                        .collect()
                    } else {
                        Vec::new()
                    },
                    journal.milestones.then(|| {
                        super::super::milestone::project_milestones(
                            &project.journal_dir,
                            Some(anchor),
                            shared,
                            chrono::Utc::now(),
                        )
                    }),
                )
            });
            let changes = match &project.ledger {
                Some(root) => match Store::open_at_for(root, anchor) {
                    Ok(Some(store)) => match observe_changes(ctx, &store, anchor) {
                        Ok(inbox) => inbox,
                        Err(error) => {
                            failures.push(ComponentFailure {
                                component: "changes",
                                reason: format!("{error:#}"),
                            });
                            crate::inbox::Inbox::new(None)
                        }
                    },
                    Ok(None) => crate::inbox::Inbox::new(None),
                    Err(error) => {
                        failures.push(ComponentFailure {
                            component: "ledger",
                            reason: format!("{error:#}"),
                        });
                        crate::inbox::Inbox::new(None)
                    }
                },
                None => crate::inbox::Inbox::new(None),
            };
            let beside = beside
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
            (changes, beside)
        });

    let mut open_queue = match open_queue {
        Ok(queue) => queue,
        Err(error) => {
            failures.push(ComponentFailure {
                component: "journal",
                reason: format!("{error:#}"),
            });
            crate::journal::OpenItems::default()
        }
    };

    // Under --since the counts mean "filed since", not "outstanding": a
    // delta that reported the whole queue beside a delta heading would read
    // as a full report and be believed as one. Rows whose stamp does not
    // parse ride inside the tiers either way and are mirrored into their
    // own count, so the inclusion is a stated fact.
    let tiers = crate::journal::TierSelection::of(&open_queue, cutoff);
    let open_items = tiers.open.len();
    let later_items = tiers.later.len();
    let feature_requests = tiers.feature_requests.len();
    let unknown_rows: Vec<crate::journal::ArtifactEntry> = tiers
        .unknown_time
        .iter()
        .map(|entry| (*entry).clone())
        .collect();
    let backlog_items = if journal.items {
        Some(BacklogItems {
            pending: tiers.pending.iter().map(|entry| (*entry).clone()).collect(),
            open: tiers.open.iter().map(|entry| (*entry).clone()).collect(),
            later: tiers.later.iter().map(|entry| (*entry).clone()).collect(),
            feature_requests: tiers
                .feature_requests
                .iter()
                .map(|entry| (*entry).clone())
                .collect(),
        })
    } else {
        None
    };
    // Question obligations are reported in full, like review and debt:
    // only the journal artifact tiers are filtered by --since, because a
    // decision that predates a delta can still be blocking work now.
    let questions = open_queue.questions.clone();
    let (opening_question_count, closing_question_count) = questions
        .iter()
        .filter(|entry| entry.disposition == crate::journal::QuestionDisposition::Open)
        .fold((0, 0), |(opening, closing), entry| {
            if entry.question.placement == "opening" {
                (opening + 1, closing)
            } else {
                (opening, closing + 1)
            }
        });
    let decision_questions = opening_question_count + closing_question_count;
    // Fork inventory uses the same read-only resolver as `fork list`,
    // run from the project's anchor: no checkouts are created, no forks
    // retired, and no readiness is inferred. A reachable non-Git anchor
    // has journal facts but no repository fork namespace, so it has no
    // inventory to query. A Git repository is probed independently of
    // its ledger: a failed inventory is returned with project context,
    // an unreadable ahead count stays null rather than becoming zero,
    // and retired forks remain history.
    let forks: Vec<crate::commands::fork::ForkEntry> = match forks {
        Ok(forks) => forks,
        Err(failure) => {
            failures.push(failure);
            Vec::new()
        }
    };
    let fork_count = forks.len();
    let blocking = queues.needs_review.len() + decision_questions;
    let availability = open_items;
    let coverage = queues.debt_owed.len();
    let library = library
        .map(|result| match result {
            Ok(rows) => rows,
            Err(error) => {
                failures.push(ComponentFailure {
                    component: "library",
                    reason: format!("{error:#}"),
                });
                Vec::new()
            }
        })
        .map(|rows| {
            Library(std::sync::Arc::new(
                rows.into_iter()
                    .map(|mut artifact| {
                        let title = report::title_from_heading(
                            artifact.heading.take().as_deref(),
                            &artifact.topic,
                        );
                        LibraryRow {
                            project: project.label(),
                            title,
                            artifact,
                        }
                    })
                    .collect(),
            ))
        });
    let progress = progress.and_then(|read| {
        let series = read.and_then(|series| {
            Ok((!series.is_empty())
                .then(|| serde_json::to_value(series))
                .transpose()?)
        });
        series.unwrap_or_else(|error: anyhow::Error| {
            failures.push(ComponentFailure {
                component: "progress",
                reason: format!("{error:#}"),
            });
            None
        })
    });
    let milestones = milestones.and_then(|read| {
        let items = read.and_then(|milestones| {
            for ms in &milestones {
                dependencies.extend(ms.referenced_projects.iter().cloned());
            }
            Ok((!milestones.is_empty())
                .then(|| serde_json::to_value(milestones))
                .transpose()?)
        });
        items.unwrap_or_else(|error: anyhow::Error| {
            failures.push(ComponentFailure {
                component: "milestones",
                reason: format!("{error:#}"),
            });
            None
        })
    });
    ProjectBacklog {
        library,
        progress,
        active_series: series_summary,
        milestones,
        dependencies,
        project: project.label(),
        anchor: anchor.display().to_string(),
        journal_dir: project.journal_dir.display().to_string(),
        blocking,
        availability,
        coverage,
        needs_review: queues.needs_review,
        no_patchset: queues.no_patchset,
        shared_surfaces: queues.shared_surfaces,
        debt_owed: queues.debt_owed,
        open_items,
        later_items,
        feature_requests,
        pending_transitions: tiers.pending.len(),
        changes,
        unknown_time_items: unknown_rows,
        open_questions: questions,
        decision_questions,
        opening_question_count,
        closing_question_count,
        forks,
        fork_count,
        workbenches: std::mem::take(&mut open_queue.workbenches),
        // Age is a property of the whole queue, so it would contradict
        // counts that mean "filed since". A delta reports arrivals only.
        oldest_open_days: cutoff
            .is_none()
            .then(|| open_queue.oldest_open_days())
            .flatten(),
        items: backlog_items,
        failures,
    }
}

/// One backlog across every project the registry knows, ledger and journal
/// together.
///
/// Ranked by what is blocked, never by comparing items across projects: arc
/// records no priority that spans repositories, and inventing one here would
/// be a routing opinion rather than a derived fact.
/// One observation of the workspace backlog, shared by `workspace backlog`
/// and `workspace report` so both read the same projects the same way.
pub(super) struct CollectedBacklog {
    pub(super) backlog: Backlog,
    pub(super) scope: ResolvedWorkspaceScope,
    selection: BacklogSelection,
    pub(super) partial: bool,
    /// The registry the backlog was read from.
    pub(super) registered: Vec<crate::registry::Project>,
}

/// Which registrations a backlog names beyond its observed projects.
#[derive(Clone, Copy)]
pub(super) struct Listed {
    /// Every unreachable journal, temporary and scratch anchors included.
    pub(super) unreachable: bool,
    /// Retired registrations, which are otherwise only counted.
    pub(super) retired: bool,
}

pub(super) fn collect_backlog(
    ctx: &Ctx,
    since: Option<&str>,
    journal: RowRead,
    scope: WorkspaceScope,
    listed: Listed,
    rank_by: RankBasis,
    include_empty: bool,
) -> Result<CollectedBacklog> {
    let started_at = chrono::Utc::now();
    let cfg = crate::config::load()?;
    let scope = ResolvedWorkspaceScope::resolve(scope)?;
    let cutoff = match since {
        Some(raw) => Some(
            crate::journal::parse_since(raw)
                .with_context(|| format!("cannot read --since {raw:?}"))?,
        ),
        None => None,
    };
    let registered = crate::registry::projects(&cfg)?;
    let mut rows = observe_rows(
        ctx,
        &registered,
        |project| observed_in(&scope, project),
        cutoff,
        journal,
    );
    Ok(assemble_backlog(
        registered,
        scope,
        BacklogShape {
            started_at,
            cutoff,
            listed,
            rank_by,
            include_empty,
        },
        |index, project, anchor| {
            rows.remove(&index)
                .unwrap_or_else(|| project_row(ctx, project, anchor, cutoff, journal, None))
        },
    ))
}

/// Whether a backlog in `scope` observes `project`: a current registration
/// whose anchor is reachable and in scope.
pub(super) fn observed_in(
    scope: &ResolvedWorkspaceScope,
    project: &crate::registry::Project,
) -> bool {
    project.retired.is_none() && project.reachable && scope.includes(project.anchor.as_deref())
}

/// Everything about a backlog but its rows: when its observation started,
/// the arrivals cutoff, what it lists beyond observed projects, and its order.
#[derive(Clone, Copy)]
pub(super) struct BacklogShape {
    pub(super) started_at: chrono::DateTime<chrono::Utc>,
    pub(super) cutoff: Option<chrono::DateTime<chrono::Utc>>,
    pub(super) listed: Listed,
    pub(super) rank_by: RankBasis,
    pub(super) include_empty: bool,
}

/// The backlog of `registered` in `scope`: the census of every registration,
/// each observed project's row as `row_of` gives it, the ranking and the
/// summary.
pub(super) fn assemble_backlog(
    registered: Vec<crate::registry::Project>,
    scope: ResolvedWorkspaceScope,
    shape: BacklogShape,
    mut row_of: impl FnMut(usize, &crate::registry::Project, &Path) -> ProjectBacklog,
) -> CollectedBacklog {
    let BacklogShape {
        started_at,
        cutoff,
        listed,
        rank_by,
        include_empty,
    } = shape;
    let Listed {
        unreachable: show_unreachable,
        retired: show_retired,
    } = listed;
    // The report is built from `scope` after this; the hint records where it
    // was resolved to, which is the same fact in the form a command needs.
    let selection = BacklogSelection {
        scope: match &scope {
            ResolvedWorkspaceScope::Global => BacklogScopeRef::Global,
            ResolvedWorkspaceScope::Under(path) => {
                BacklogScopeRef::Under(path.display().to_string())
            }
        },
        since: cutoff.map(normalized_cutoff),
        active: false,
        show_unreachable,
        show_retired,
        rank_by: rank_by.as_str(),
    };
    let mut projects = Vec::new();
    let mut unreachable = Vec::new();
    let mut retired = Vec::new();
    let mut retired_count = 0usize;
    let mut failures: Vec<CollectionFailure> = Vec::new();
    let mut discovered = 0usize;
    let mut selected = 0usize;
    let mut skipped = 0usize;
    let mut empty = 0usize;
    let mut non_empty = 0usize;
    let mut failed = 0usize;
    for (index, project) in registered.iter().enumerate() {
        if let Some(retirement) = &project.retired {
            if scope.includes(project.anchor.as_deref()) {
                retired_count += 1;
                if show_retired {
                    retired.push(RetiredProject::of(project, retirement));
                }
            }
            continue;
        }
        discovered += 1;
        if !scope.includes(project.anchor.as_deref()) {
            skipped += 1;
            continue;
        }
        selected += 1;
        if !project.reachable {
            // An orphan holds work nobody can reach, so the census counts it
            // as a failed observation: an anchor that is not there is not a
            // project with no work. A journal at a vanished path that holds
            // nothing and was never bound is housekeeping, observed empty.
            if !project.is_orphan() {
                empty += 1;
                continue;
            }
            let reason = match project.anchor {
                Some(_) => "anchor does not exist",
                None => "journal name resolves to no single path",
            };
            unreachable.push(UnreachableProject {
                slug: project.slug.clone(),
                journal_dir: project.journal_dir.display().to_string(),
                anchor: project.anchor.as_ref().map(|p| p.display().to_string()),
                reason,
            });
            failures.push(CollectionFailure {
                project: project.label(),
                anchor: project.anchor.as_ref().map(|p| p.display().to_string()),
                component: "anchor",
                reason: reason.to_string(),
            });
            failed += 1;
            continue;
        }
        let anchor = project
            .anchor
            .clone()
            .expect("a reachable project has an anchor");
        let entry = row_of(index, project, &anchor);
        for failure in &entry.failures {
            failures.push(CollectionFailure {
                project: project.label(),
                anchor: Some(anchor.display().to_string()),
                component: failure.component,
                reason: failure.reason.clone(),
            });
        }
        if !entry.failures.is_empty() {
            // A project whose read failed is neither empty nor healthy: its
            // partial facts stay in the report beside the named failure.
            failed += 1;
            projects.push(entry);
        } else if entry.is_empty() {
            empty += 1;
            if include_empty {
                projects.push(entry);
            }
        } else {
            non_empty += 1;
            projects.push(entry);
        }
    }
    projects.sort_by(|a, b| {
        rank_by
            .value(b)
            .cmp(&rank_by.value(a))
            .then_with(|| b.blocking.cmp(&a.blocking))
            .then_with(|| b.availability.cmp(&a.availability))
            .then_with(|| b.coverage.cmp(&a.coverage))
            .then_with(|| a.project.cmp(&b.project))
    });
    let summary = BacklogSummary::derive(&projects, &unreachable);
    let collection = CollectionManifest {
        discovered,
        selected,
        skipped,
        empty,
        non_empty,
        failed,
        retired: retired_count,
        failures,
    };
    let partial = collection.failed > 0;

    let backlog = Backlog {
        schema: "arc-workspace-backlog/19",
        scope: scope.view(),
        observation: Observation {
            started_at: started_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            finished_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            consistency: "sequential",
        },
        collection,
        ordering: Ordering {
            basis: rank_by.as_str(),
            direction: "descending",
        },
        selection: JournalSelection {
            since: cutoff.map(normalized_cutoff),
            journal_counts: if cutoff.is_some() {
                "arrivals"
            } else {
                "outstanding"
            },
            includes_unknown_time: cutoff.is_some(),
        },
        summary,
        projects,
        unreachable,
        retired,
    };
    CollectedBacklog {
        backlog,
        scope,
        selection,
        partial,
        registered,
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn workspace_backlog(
    ctx: &Ctx,
    since: Option<&str>,
    show_items: bool,
    active: bool,
    all: bool,
    scope: WorkspaceScope,
    listed: Listed,
    rank_by: RankBasis,
    json: bool,
) -> Result<i32> {
    let show_unreachable = listed.unreachable;
    let CollectedBacklog {
        mut backlog,
        scope,
        mut selection,
        partial,
        ..
    } = collect_backlog(
        ctx,
        since,
        RowRead {
            ranges: true,
            items: show_items,
            library: false,
            progress: false,
            series_summary: true,
            milestones: false,
        },
        scope,
        listed,
        rank_by,
        false,
    )?;
    selection.active = active;
    if active {
        backlog.projects.retain(ProjectBacklog::has_active_work);
        for project in &mut backlog.projects {
            project.debt_owed.clear();
            project.shared_surfaces.clear();
            project.coverage = 0;
            project.changes.debt_owed.clear();
            project.changes.debt_owed_by_kind.clear();
            project.changes.debt_owed_by_importance.clear();
        }
        backlog.summary = BacklogSummary::derive(&backlog.projects, &backlog.unreachable);
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&backlog)?);
        return Ok(if partial { 16 } else { 0 });
    }
    let Backlog {
        collection,
        summary,
        projects,
        unreachable,
        retired,
        ..
    } = backlog;

    println!("scope: {}", scope.text());
    println!("ordering: {} (descending)", rank_by.as_str());
    if active {
        println!("filter: active (open changes, active series, open workbenches)");
    }
    render_collection(&collection);
    if let Some(raw) = since {
        println!("since {raw}: journal counts are what was filed since, not what is outstanding");
        if summary.unknown_time_items > 0 {
            println!(
                "  {} item(s) with an unreadable timestamp are included and counted as unknown-time",
                summary.unknown_time_items
            );
        }
    }
    summary.render();
    render_retired(&retired);
    if projects.is_empty() && unreachable.is_empty() {
        if active {
            println!("nothing active in this workspace scope");
        } else {
            println!("nothing outstanding in this workspace scope");
        }
        // Over an empty scope too: this is when a reader is likeliest to
        // wonder whether the query found nothing or the report was trimmed.
        println!("detail: {}", selection.detail_command());
        return Ok(if partial { 16 } else { 0 });
    }
    // Rows name each artifact by an address `arc journal show` reads from any
    // checkout; an unreadable registry falls back to the journal directory.
    let registered = crate::config::load()
        .and_then(|cfg| crate::registry::projects(&cfg))
        .unwrap_or_default();
    let change_limit = if all {
        usize::MAX
    } else {
        BACKLOG_CHANGES_DEFAULT_LIMIT
    };
    let series_limit = if all {
        usize::MAX
    } else {
        BACKLOG_SERIES_DEFAULT_LIMIT
    };
    let question_limit = if all {
        usize::MAX
    } else {
        BACKLOG_QUESTIONS_DEFAULT_LIMIT
    };
    let debt_limit = if all {
        usize::MAX
    } else {
        BACKLOG_DEBT_DEFAULT_LIMIT
    };
    let surface_limit = if all {
        usize::MAX
    } else {
        SHARED_SURFACES_SHOWN
    };
    for project in &projects {
        println!("# {} ({})", project.project, project.anchor);

        // 1. Active open changes first (needs-review, inbox open buckets, no-patchset).
        let buckets: Vec<String> = project
            .changes
            .sections()
            .iter()
            .filter(|(name, rows)| {
                !rows.is_empty() && !matches!(*name, "needs-review" | "debt-owed")
            })
            .map(|(name, rows)| format!("{name} {}", rows.len()))
            .collect();
        let deferred = project.changes.deferred.len();
        if !buckets.is_empty() || deferred > 0 {
            println!(
                "  changes: {}{}",
                buckets.join(" · "),
                if deferred > 0 {
                    format!(" · deferred {deferred}")
                } else {
                    String::new()
                }
            );
        }
        let review_titles: BTreeMap<&str, &str> = project
            .changes
            .needs_review
            .iter()
            .map(|row| (row.change_id.as_str(), row.title.as_str()))
            .collect();
        let no_patchset_set: BTreeSet<&str> =
            project.no_patchset.iter().map(String::as_str).collect();
        let mut open_change_lines: Vec<String> = Vec::new();
        let mut listed_change_ids: BTreeSet<&str> = BTreeSet::new();
        for change in &project.needs_review {
            listed_change_ids.insert(change.change_id.as_str());
            let seen = match &change.superseded_verdict {
                Some(verdict) => format!(", {verdict} superseded"),
                None => String::new(),
            };
            let stale = match change.behind_target {
                Some(0) => String::new(),
                Some(behind) => format!(", {behind} behind target"),
                None => ", target distance unknown".to_string(),
            };
            let overlap = match &change.target_path_overlap {
                Some(paths) if paths.is_empty() => String::new(),
                Some(paths) => format!(", {} overlapping paths", paths.len()),
                None => ", target path overlap unknown".to_string(),
            };
            let title = review_titles
                .get(change.change_id.as_str())
                .copied()
                .filter(|t| !t.is_empty())
                .map(|t| format!(" — {t}"))
                .unwrap_or_default();
            open_change_lines.push(format!(
                "  needs-review  {}  waiting {}d{seen}{stale}{overlap}, {}{title}",
                change.change_id,
                change.waiting_days,
                identity_text(
                    "recorded",
                    &change.recorded_by,
                    change.on_behalf_of.as_deref(),
                    change.recorded_model.as_deref(),
                    change.recorded_harness.as_deref(),
                    change.recorded_session.as_deref(),
                )
            ));
        }
        let active_buckets: [(&str, &[crate::inbox::InboxRow]); 8] = [
            ("ready-to-integrate", &project.changes.ready_to_integrate),
            ("changes-requested", &project.changes.changes_requested),
            ("iterating", &project.changes.iterating),
            ("in-progress", &project.changes.in_progress),
            ("blocked", &project.changes.blocked),
            ("held", &project.changes.held),
            ("stalled", &project.changes.stalled),
            ("unclassified", &project.changes.unclassified),
        ];
        for (bucket, rows) in active_buckets {
            for row in rows {
                listed_change_ids.insert(row.change_id.as_str());
                let no_ps = if no_patchset_set.contains(row.change_id.as_str()) {
                    " (no patchset)"
                } else {
                    ""
                };
                open_change_lines.push(format!(
                    "  {bucket:<18}  {}  {}{no_ps}",
                    row.change_id, row.title
                ));
            }
        }
        for change in &project.no_patchset {
            if !listed_change_ids.contains(change.as_str()) {
                open_change_lines.push(format!(
                    "  no-patchset   {change}  open, nothing recorded to review"
                ));
            }
        }
        for line in open_change_lines.iter().take(change_limit) {
            println!("{line}");
        }
        if let Some(omitted) = open_change_lines
            .len()
            .checked_sub(change_limit)
            .filter(|omitted| *omitted > 0)
        {
            println!("  changes       (+{omitted} more open changes — pass --all to expand)");
        }

        // 2. Active progress series summary per project.
        for series in project.active_series.iter().take(series_limit) {
            let status = if series.items == 0 {
                "no items (0 open)".to_string()
            } else if series.open == 0 && series.in_flight == 0 {
                if series.closed > 0 {
                    format!(
                        "{}/{} ({} closed, 0 open — ready to retire)",
                        series.complete, series.items, series.closed
                    )
                } else {
                    format!(
                        "{}/{} (100% — ready to retire)",
                        series.complete, series.items
                    )
                }
            } else {
                format!(
                    "{}/{} ({} open, {} in flight)",
                    series.complete, series.items, series.open, series.in_flight
                )
            };
            println!(
                "  series        {}  {}  {status}",
                series.topic, series.title
            );
        }
        if let Some(omitted) = project
            .active_series
            .len()
            .checked_sub(series_limit)
            .filter(|omitted| *omitted > 0)
        {
            println!(
                "  series        (+{omitted} more active series — pass --all or arc progress)"
            );
        }

        // 3. Open workbenches, unanswered questions (capped unless --all), forks, and journal counts.
        for workbench in &project.workbenches {
            println!(
                "  workbench     {}  {}; {}",
                workbench.name(),
                workbench.facts(),
                workbench.purpose()
            );
        }
        if project.decision_questions > 0 || !project.open_questions.is_empty() {
            println!(
                "  questions     {} waiting on open artifact(s) ({} opening, {} closing), {} on consumed/archived",
                project.decision_questions,
                project.opening_question_count,
                project.closing_question_count,
                project.open_questions.len() - project.decision_questions,
            );
            let mut ordered_questions: Vec<&crate::journal::WorkspaceQuestion> =
                project.open_questions.iter().collect();
            ordered_questions.sort_by_key(|q| {
                if q.disposition == crate::journal::QuestionDisposition::Open {
                    0
                } else {
                    1
                }
            });
            for question in ordered_questions.iter().take(question_limit) {
                let disposition = match question.disposition {
                    crate::journal::QuestionDisposition::Open => "open",
                    crate::journal::QuestionDisposition::Consumed => "consumed",
                    crate::journal::QuestionDisposition::Archived => "archived",
                    crate::journal::QuestionDisposition::Missing => "missing",
                };
                println!(
                    "    [{}] {}  {}  {}",
                    disposition,
                    question.question.file,
                    question.question.question,
                    question.question.heading.as_deref().unwrap_or(""),
                );
            }
            if let Some(omitted) = ordered_questions
                .len()
                .checked_sub(question_limit)
                .filter(|omitted| *omitted > 0)
            {
                println!("    (+{omitted} more question(s) — pass --all to expand)");
            }
        }
        let age = match project.oldest_open_days {
            Some(days) => format!(", oldest {days}d"),
            None => String::new(),
        };
        println!(
            "  journal       {} open, {} later, {} feature-request{}",
            project.open_items, project.later_items, project.feature_requests, age
        );
        if project.pending_transitions > 0 {
            println!(
                "  recovery      {} pending transitions",
                project.pending_transitions
            );
        }
        for fork in &project.forks {
            let ahead = fork
                .ahead
                .map(|count| format!("+{count}"))
                .unwrap_or_else(|| "+?".to_string());
            println!(
                "  fork          {}  {}  {} over {}",
                fork.slug,
                fork.branch,
                ahead,
                fork.base_branch.as_deref().unwrap_or("unknown")
            );
        }
        if show_items {
            if let Some(items) = &project.items {
                for item in items
                    .open
                    .iter()
                    .chain(items.later.iter())
                    .chain(items.feature_requests.iter())
                    .chain(items.pending.iter())
                {
                    crate::journal::render_open_entry_at(
                        item,
                        &crate::journal::project_address_prefix(
                            &registered,
                            std::path::Path::new(&project.journal_dir),
                        ),
                    );
                }
            }
        }

        // 4. Bounded historical debt-owed summary at the bottom of each project block.
        if !active && !project.debt_owed.is_empty() {
            let by_kind = crate::inbox::debt_kind_counts(
                project
                    .debt_owed
                    .iter()
                    .map(|debt| Some(debt.effective_missing)),
            );
            let by_importance = crate::inbox::debt_importance_counts(
                project.debt_owed.iter().map(|debt| debt.importance),
            );
            let legacy = project
                .debt_owed
                .iter()
                .filter(|debt| debt.missing_basis == DebtMissingBasis::LegacyDefault)
                .count();
            let legacy_note = if legacy > 0 {
                format!(", {legacy} legacy-untyped")
            } else {
                String::new()
            };
            let (mut within_7d, mut days_8_to_30, mut over_30d, mut oldest_days) =
                (0usize, 0usize, 0usize, 0u64);
            for debt in &project.debt_owed {
                oldest_days = oldest_days.max(debt.age_days);
                if debt.age_days <= 7 {
                    within_7d += 1;
                } else if debt.age_days <= 30 {
                    days_8_to_30 += 1;
                } else {
                    over_30d += 1;
                }
            }
            let mut age_parts = Vec::new();
            if within_7d > 0 {
                age_parts.push(format!("<=7d {within_7d}"));
            }
            if days_8_to_30 > 0 {
                age_parts.push(format!("8-30d {days_8_to_30}"));
            }
            if over_30d > 0 {
                age_parts.push(format!(">30d {over_30d}"));
            }
            println!(
                "  debt-summary  {} outstanding{} ({}); importance: {}; age: {} (oldest {}d)",
                project.debt_owed.len(),
                legacy_note,
                crate::inbox::DebtKindCount::render(&by_kind),
                crate::inbox::DebtImportanceCount::render(&by_importance),
                age_parts.join(", "),
                oldest_days,
            );
            for change in project.debt_owed.iter().take(debt_limit) {
                println!(
                    "  debt-owed     {}  [{}] {}d, {}, {}{}{}",
                    change.change_id,
                    change.importance.as_str(),
                    change.age_days,
                    crate::render::debt_line(
                        Some(change.effective_missing),
                        change.production.as_ref(),
                        change.coverage.as_deref(),
                        change.ineligible.as_ref()
                    )
                    .trim_end_matches(','),
                    if change.missing_basis == DebtMissingBasis::LegacyDefault {
                        " (legacy event, no kind recorded), "
                    } else {
                        ""
                    },
                    identity_text(
                        "declared",
                        &change.declared_by,
                        change.on_behalf_of.as_deref(),
                        change.declared_model.as_deref(),
                        change.declared_harness.as_deref(),
                        change.declared_session.as_deref(),
                    ),
                    if change.surfaces.is_none() {
                        ", surfaces unknown"
                    } else {
                        ""
                    }
                );
            }
            if let Some(omitted) = project
                .debt_owed
                .len()
                .checked_sub(debt_limit)
                .filter(|omitted| *omitted > 0)
            {
                println!("  debt-owed     (+{omitted} more: pass --all or arc list --debt)");
            }
            // The text view is read to decide what to open next, so it names the
            // most-carried paths and counts the rest. `--json` carries them all.
            let mut shared: Vec<_> = project.shared_surfaces.iter().collect();
            shared.sort_by(|(left_path, left), (right_path, right)| {
                right
                    .len()
                    .cmp(&left.len())
                    .then_with(|| left_path.cmp(right_path))
            });
            for (surface, changes) in shared.iter().take(surface_limit) {
                let carriers = if all || changes.len() <= BACKLOG_SHARED_SURFACE_CHANGES_LIMIT {
                    changes.join(", ")
                } else {
                    format!(
                        "{}, +{} more",
                        changes[..BACKLOG_SHARED_SURFACE_CHANGES_LIMIT].join(", "),
                        changes.len() - BACKLOG_SHARED_SURFACE_CHANGES_LIMIT
                    )
                };
                println!(
                    "  shared        {surface}  unread by {} changes: {carriers}",
                    changes.len(),
                );
            }
            if let Some(rest) = shared
                .len()
                .checked_sub(surface_limit)
                .filter(|rest| *rest > 0)
            {
                println!("  shared        +{rest} more paths carried by more than one obligation");
            }
        }
    }
    if !unreachable.is_empty() {
        let temporary = unreachable
            .iter()
            .filter(|project| project.is_temporary_or_scratch())
            .count();
        let durable = unreachable.len() - temporary;
        println!(
            "maintenance: {} unreachable journals ({temporary} temporary/scratch, {durable} other)",
            unreachable.len()
        );
        if show_unreachable {
            println!("unreachable:");
            for project in &unreachable {
                project.render();
            }
        } else {
            for project in unreachable
                .iter()
                .filter(|project| !project.is_temporary_or_scratch())
            {
                project.render();
            }
            if temporary > 0 {
                println!(
                    "  {temporary} temporary/scratch journals hidden; rerun with --unreachable to expand"
                );
            }
        }
    }
    // The footer closes the report, after every project section. Only the
    // human path carries it: JSON is one parseable value and must not grow a
    // trailing line.
    println!("detail: {}", selection.detail_command());
    Ok(if partial { 16 } else { 0 })
}

/// The two ledger buckets a lead reads across projects: what awaits a verdict,
/// and what shipped owing one.
/// What one project's ledger owes, read once so the buckets cannot disagree.
#[derive(Default)]
pub(super) struct LedgerQueues {
    needs_review: Vec<ReviewOwed>,
    no_patchset: Vec<String>,
    debt_owed: Vec<DebtOwed>,
    shared_surfaces: BTreeMap<String, Vec<String>>,
}

pub(super) fn ledger_queues(root: &Path, anchor: &Path, ranges: bool) -> Result<LedgerQueues> {
    let Some(store) = Store::open_at_for(root, anchor)? else {
        return Ok(LedgerQueues::default());
    };
    let states = store.readable_states_shared()?;
    let now = chrono::Utc::now();
    let surfaces = ranges.then(|| {
        crate::commands::messaging::DebtSurfaces::read(
            root,
            states.values().filter_map(|state| {
                state
                    .debt
                    .as_ref()
                    .filter(|_| state.debt_outstanding())
                    .map(|debt| (state, debt))
            }),
        )
    });
    let mut movements = if ranges {
        target_movements(
            root,
            states
                .values()
                .filter(|state| !state.is_closed() && crate::inbox::needs_review(state))
                .filter_map(|state| state.latest_patchset().map(|patchset| (state, patchset))),
        )
    } else {
        BTreeMap::new()
    };
    let mut needs_review = Vec::new();
    let mut no_patchset = Vec::new();
    let mut debt_owed = Vec::new();
    for state in states.values() {
        // Audit debt outlives integration, so it is asked of every change;
        // a review verdict is only owed while the change is still open.
        if state.debt_outstanding() {
            if let Some(debt) = &state.debt {
                debt_owed.push(DebtOwed {
                    surfaces: surfaces.as_ref().and_then(|read| read.of(state, debt)),
                    change_id: state.change_id.clone(),
                    declared_at: debt.declared_at,
                    age_days: days_between(debt.declared_at, now),
                    missing: debt.missing,
                    effective_missing: debt.missing.unwrap_or(DebtMissing::IndependentReview),
                    missing_basis: if debt.missing.is_some() {
                        DebtMissingBasis::Recorded
                    } else {
                        DebtMissingBasis::LegacyDefault
                    },
                    typed: debt.missing.is_some(),
                    importance: debt.importance.rank,
                    importance_source: debt.importance.source,
                    coverage: debt.coverage.clone(),
                    ineligible: debt.ineligible.clone(),
                    production: debt.production.clone(),
                    declared_by: debt.actor.clone(),
                    reason: debt.reason.clone(),
                    patchset_id: debt.patchset_id.clone(),
                    on_behalf_of: debt.on_behalf_of.clone(),
                    declared_model: debt.model.clone(),
                    declared_harness: debt.harness.clone(),
                    declared_session: debt.session.clone(),
                });
            }
        }
        if !state.is_closed() && crate::inbox::needs_review(state) {
            // A change with no patchset is waiting on work, not on a person.
            // Reporting it beside changes that carry a reviewable revision
            // makes a queue of empty changes read as review backlog.
            match state.latest_patchset() {
                Some(patchset) => {
                    let (behind_target, target_path_overlap) = movements
                        .remove(state.change_id.as_str())
                        .unwrap_or_default();
                    needs_review.push(ReviewOwed {
                        change_id: state.change_id.clone(),
                        recorded_by: patchset.actor.clone(),
                        on_behalf_of: patchset.on_behalf_of.clone(),
                        recorded_model: patchset.model.clone(),
                        recorded_harness: patchset.harness.clone(),
                        recorded_session: patchset.session.clone(),
                        patchsets: state.patchsets.len(),
                        waiting_days: days_between(patchset.created_at, now),
                        superseded_verdict: state
                            .latest_verdict()
                            .and_then(|verdict| wire_name(&verdict.verdict)),
                        behind_target,
                        target_path_overlap,
                    });
                }
                None => no_patchset.push(state.change_id.clone()),
            }
        }
    }
    needs_review.sort_by(|a, b| a.change_id.cmp(&b.change_id));
    no_patchset.sort();
    debt_owed.sort_by(|a, b| {
        crate::inbox::debt_sort_key(
            a.importance,
            Some(a.effective_missing),
            a.ineligible.as_ref(),
            Some(a.declared_at),
            &a.change_id,
        )
        .cmp(&crate::inbox::debt_sort_key(
            b.importance,
            Some(b.effective_missing),
            b.ineligible.as_ref(),
            Some(b.declared_at),
            &b.change_id,
        ))
    });
    Ok(LedgerQueues {
        shared_surfaces: shared_surfaces(&debt_owed),
        needs_review,
        no_patchset,
        debt_owed,
    })
}

/// Paths named by more than one outstanding obligation. Debt is recorded per
/// change, so a path carried by several is invisible from any one of them,
/// and reading the change that finally touches it reads only the newest of
/// the readings nobody has done.
pub(super) fn shared_surfaces(debts: &[DebtOwed]) -> BTreeMap<String, Vec<String>> {
    let mut by_path: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for debt in debts {
        let Some(surfaces) = &debt.surfaces else {
            continue;
        };
        for surface in surfaces {
            by_path
                .entry(surface.clone())
                .or_default()
                .push(debt.change_id.clone());
        }
    }
    by_path.retain(|_, changes| changes.len() > 1);
    by_path
}

pub(super) type Movement = (Option<usize>, Option<Vec<String>>);

/// One checkout and one observation. Resolve each name once so aliases of
/// the same tip share both questions. If resolution fails, let each Git
/// command answer the original range independently.
pub(super) fn target_movements<'a>(
    root: &Path,
    reviewable: impl Iterator<Item = (&'a ChangeState, &'a crate::state::Patchset)>,
) -> BTreeMap<&'a str, Movement> {
    let mut tips = BTreeMap::new();
    let mut resolve = |name: &'a str| {
        tips.entry(name)
            .or_insert_with(|| {
                crate::gitio::rev_parse(root, name).unwrap_or_else(|_| name.to_owned())
            })
            .clone()
    };
    let mut distances = BTreeMap::new();
    let mut ranges = BTreeSet::new();
    let mut changes = Vec::new();
    for (state, patchset) in reviewable {
        let base = resolve(&patchset.base);
        let target = (base.clone(), resolve(&state.target_branch));
        let patch = (base, resolve(&patchset.head));
        distances
            .entry(target.clone())
            .or_insert_with(|| crate::gitio::ahead_count(root, &target.0, &target.1).ok());
        ranges.insert(target.clone());
        ranges.insert(patch.clone());
        changes.push((state.change_id.as_str(), target, patch));
    }
    // Batch setup needs object types, ancestry and rename configuration
    // before diff-tree. Below four distinct ranges, direct diffs cost less.
    let paths = if ranges.len() < 4 {
        ranges
            .into_iter()
            .filter_map(|range| {
                let paths = crate::gitio::changed_paths(root, &range.0, &range.1).ok()?;
                Some((range, paths))
            })
            .collect()
    } else {
        crate::gitio::changed_paths_of(root, &ranges.into_iter().collect::<Vec<_>>())
    };
    changes
        .into_iter()
        .map(|(change, target, patch)| {
            // A count covers base..target even when the triple-dot diff needs
            // another merge base. An unreadable side leaves overlap unknown.
            let overlap = paths
                .get(&target)
                .zip(paths.get(&patch))
                .map(|(target, patch)| {
                    let touched: BTreeSet<_> = patch.iter().collect();
                    target
                        .iter()
                        .filter(|path| touched.contains(path))
                        .cloned()
                        .collect()
                });
            (change, (distances[&target], overlap))
        })
        .collect()
}
