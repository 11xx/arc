use super::*;

pub(super) fn workspace_inventory(
    ctx: &Ctx,
    scope: WorkspaceScope,
    storage: StorageSelection,
    show_retired: bool,
    json: bool,
) -> Result<i32> {
    let cfg = crate::config::load()?;
    let scope = ResolvedWorkspaceScope::resolve(scope)?;
    let observed_at = chrono::Utc::now();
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

    for project in crate::registry::projects(&cfg)? {
        if let Some(retirement) = &project.retired {
            if scope.includes(project.anchor.as_deref()) {
                retired_count += 1;
                if show_retired {
                    retired.push(RetiredProject::of(&project, retirement));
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
            let reason = match project.anchor {
                Some(_) => "anchor does not exist",
                None => "journal name resolves to no single path",
            };
            if project.is_orphan() {
                unreachable.push(UnreachableProject {
                    slug: project.slug.clone(),
                    journal_dir: project.journal_dir.display().to_string(),
                    anchor: project.anchor.as_ref().map(|p| p.display().to_string()),
                    reason,
                });
            }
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
        let mut row_failed = false;
        let mut entries = Vec::new();
        for archived in storage.stores() {
            match crate::journal::inventory_artifacts(ctx, &project.journal_dir, &anchor, *archived)
            {
                Ok(items) => entries.extend(items),
                Err(error) => {
                    row_failed = true;
                    failures.push(CollectionFailure {
                        project: project.label(),
                        anchor: Some(anchor.display().to_string()),
                        component: if *archived { "archive" } else { "journal" },
                        reason: format!("{error:#}"),
                    });
                }
            }
        }
        let facts = match crate::journal::reconciliation_facts(&project.journal_dir) {
            Ok(facts) => facts,
            Err(error) => {
                row_failed = true;
                failures.push(CollectionFailure {
                    project: project.label(),
                    anchor: Some(anchor.display().to_string()),
                    component: "events",
                    reason: format!("{error:#}"),
                });
                crate::journal::ReconciliationFacts::default()
            }
        };
        let mut artifacts: Vec<ReconciledArtifact> = entries
            .iter()
            .map(|entry| reconcile_artifact(entry, &facts))
            .collect();
        artifacts.sort_by(|a, b| {
            b.timestamp
                .cmp(&a.timestamp)
                .then_with(|| a.file.cmp(&b.file))
        });
        let row = ReconciledProject {
            project: project.label(),
            anchor: anchor.display().to_string(),
            journal_dir: project.journal_dir.display().to_string(),
            artifacts,
        };
        if row_failed {
            failed += 1;
            projects.push(row);
        } else if row.artifacts.is_empty() {
            empty += 1;
        } else {
            non_empty += 1;
            projects.push(row);
        }
    }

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
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&WorkspaceInventory {
                schema: "arc-workspace-inventory/2",
                scope: scope.view(),
                storage: storage.as_str(),
                observation: Observation {
                    started_at: observed_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                    finished_at: chrono::Utc::now()
                        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                    consistency: "sequential",
                },
                collection,
                projects,
                unreachable,
                retired,
            })?
        );
        return Ok(if partial { 16 } else { 0 });
    }

    println!("scope: {}", scope.text());
    println!("storage: {}", storage.as_str());
    render_collection(&collection);
    for project in &projects {
        println!("# {} ({})", project.project, project.anchor);
        for artifact in &project.artifacts {
            println!(
                "  {}  {}  {}  {}  {}",
                artifact.storage,
                artifact.timestamp,
                artifact.explanation,
                artifact.resolution.as_deref().unwrap_or("unknown"),
                artifact.file
            );
            if let Some(successor) = &artifact.superseded_by {
                let relocated = if artifact.superseded_by_relocated {
                    " (relocated)"
                } else {
                    ""
                };
                println!("    superseded by {successor}{relocated}");
            }
        }
    }
    for project in &unreachable {
        project.render();
    }
    render_retired(&retired);
    Ok(if partial { 16 } else { 0 })
}

pub(super) fn render_retired(retired: &[RetiredProject]) {
    if retired.is_empty() {
        return;
    }
    println!("retired:");
    for project in retired {
        project.render();
    }
}

#[derive(Serialize)]
pub(super) struct WorkspaceInventory {
    schema: &'static str,
    scope: BacklogScope,
    storage: &'static str,
    observation: Observation,
    collection: CollectionManifest,
    projects: Vec<ReconciledProject>,
    unreachable: Vec<UnreachableProject>,
    /// Retired registrations in scope, present only under `--retired`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    retired: Vec<RetiredProject>,
}

#[derive(Serialize)]
pub(super) struct ReconciledProject {
    project: String,
    anchor: String,
    journal_dir: String,
    /// Artifacts from the selected stores, newest first, keyed by filename
    /// rather than by topic: two files sharing a topic are two rows.
    artifacts: Vec<ReconciledArtifact>,
}

#[derive(Serialize)]
pub(super) struct ReconciledArtifact {
    file: String,
    topic: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    kind: Option<String>,
    timestamp: String,
    pub(super) storage: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) resolution: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    resolution_basis: Option<String>,
    /// The recorded successor this artifact was superseded by, when a
    /// transition named one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) superseded_by: Option<String>,
    /// Whether that successor was relocated out of the journal.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    superseded_by_relocated: bool,
    /// Why the artifact is where it is: `present`, `terminal`, `archived`, or
    /// `superseded`. Nothing is classified from one store's absence alone.
    pub(super) explanation: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    promotions: Option<Vec<crate::journal::InventoryPromotion>>,
}

pub(super) fn reconcile_artifact(
    entry: &crate::journal::ArtifactEntry,
    facts: &crate::journal::ReconciliationFacts,
) -> ReconciledArtifact {
    let consumed = facts.consumed.get(&entry.file);
    let superseded_by = facts.successors.get(&entry.file).cloned();
    let explanation = if superseded_by.is_some() {
        "superseded"
    } else if consumed.is_some() || entry.resolution.is_some() {
        "terminal"
    } else if entry.storage == "archived" {
        "archived"
    } else {
        "present"
    };
    ReconciledArtifact {
        file: entry.file.clone(),
        topic: entry.topic.clone(),
        kind: entry.kind.clone(),
        timestamp: entry.timestamp.clone(),
        storage: entry.storage.clone(),
        resolution: entry.resolution.clone(),
        resolution_basis: entry.resolution_basis.clone(),
        superseded_by_relocated: superseded_by
            .as_ref()
            .is_some_and(|successor| facts.relocated.contains_key(successor)),
        superseded_by,
        explanation,
        promotions: entry.promotions.clone(),
    }
}

/// The project's unretired forks, or the failure that names why they could
/// not be inventoried.
pub(super) fn fork_inventory(
    ctx: &Ctx,
    anchor: &Path,
) -> std::result::Result<Vec<crate::commands::fork::ForkEntry>, ComponentFailure> {
    let failure = |error: anyhow::Error| ComponentFailure {
        component: "forks",
        reason: format!("cannot inventory forks for {}: {error:#}", anchor.display()),
    };
    if !has_git_repository(anchor).map_err(failure)? {
        return Ok(Vec::new());
    }
    let fork_ctx = ctx.with_cwd(anchor.to_path_buf());
    Ok(crate::commands::fork::list_entries(&fork_ctx)
        .map_err(failure)?
        .into_iter()
        .filter(|entry| entry.retired.is_none())
        .collect())
}
