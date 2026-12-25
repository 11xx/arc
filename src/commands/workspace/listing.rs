use super::*;

#[derive(Serialize)]
pub(super) struct WorkspaceList {
    schema: &'static str,
    repos: Vec<RepoChanges>,
}

#[derive(Serialize)]
pub(super) struct RepoChanges {
    repo: String,
    changes: Vec<WorkspaceRow>,
}

#[derive(Serialize)]
pub(super) struct WorkspaceRow {
    change_id: String,
    slug: String,
    status: String,
    title: String,
    branch: String,
}

#[derive(Serialize)]
pub(super) struct WorkspaceInbox {
    schema: &'static str,
    repos: Vec<RepoInbox>,
}

#[derive(Serialize)]
pub(super) struct RepoInbox {
    repo: String,
    stale_filed_count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    filed_error: Option<String>,
    #[serde(flatten)]
    inbox: crate::inbox::Inbox,
}

/// Whether a project's complete change observation holds anything at all. A
/// held-only change or an uncollected deferred round is a reason for the
/// project to appear, not a case for the empty filter.
pub(super) fn inbox_has_rows(inbox: &crate::inbox::Inbox) -> bool {
    !inbox.needs_review.is_empty()
        || !inbox.opened.is_empty()
        || !inbox.iterating.is_empty()
        || !inbox.changes_requested.is_empty()
        || !inbox.ready_to_integrate.is_empty()
        || !inbox.blocked.is_empty()
        || !inbox.held.is_empty()
        || !inbox.in_progress.is_empty()
        || !inbox.stalled.is_empty()
        || !inbox.debt_owed.is_empty()
        || !inbox.unclassified.is_empty()
        || !inbox.deferred.is_empty()
}

pub(super) fn workspace_list(stores: &[(String, Store)], json: bool) -> Result<()> {
    let mut repos = Vec::new();
    for (repo, store) in stores {
        let states = match store.readable_states_shared() {
            Ok(states) => states,
            Err(error) => {
                eprintln!("warning: skipping {repo}: {error:#}");
                continue;
            }
        };
        let changes = states
            .values()
            .filter(|state| !state.is_closed())
            .map(|state| WorkspaceRow {
                change_id: state.change_id.clone(),
                slug: state.slug.clone(),
                status: change_status(state).to_string(),
                title: state.title.clone(),
                branch: state.branch.clone(),
            })
            .collect();
        repos.push(RepoChanges {
            repo: repo.clone(),
            changes,
        });
    }
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&WorkspaceList {
                schema: "arc-workspace/2",
                repos,
            })?
        );
    } else {
        if repos.is_empty() {
            println!("{}", nothing_found());
            return Ok(());
        }
        for repo in &repos {
            println!("# {}", repo.repo);
            if repo.changes.is_empty() {
                println!("  (no open changes)");
            }
            for row in &repo.changes {
                println!(
                    "  {}  [{}] {} ({})",
                    row.change_id, row.status, row.title, row.branch
                );
            }
        }
    }
    Ok(())
}

/// The inbox rollup for every registered project in scope. Each project is
/// observed from its own checkout, so gates, policy, and live heads are the
/// project's own and the rollup answers what a per-project tour would.
pub(super) fn workspace_inbox(ctx: &Ctx, scope: WorkspaceScope, json: bool) -> Result<()> {
    let cfg = crate::config::load()?;
    let scope = ResolvedWorkspaceScope::resolve(scope)?;
    let mut repos = Vec::new();
    for project in crate::registry::projects(&cfg)? {
        if !scope.includes(project.anchor.as_deref())
            || !project.reachable
            || project.retired.is_some()
        {
            continue;
        }
        let anchor = project
            .anchor
            .clone()
            .expect("a reachable project has an anchor");
        let observed = (|| -> Result<Option<RepoInbox>> {
            let filed = crate::journal::filed_report_in(&project.journal_dir, &anchor, None, 14);
            let inbox = match project
                .ledger
                .as_ref()
                .map(|root| Store::open_at_for(root, &anchor))
                .transpose()?
                .flatten()
            {
                Some(store) => Some(observe_changes(ctx, &store, &anchor)?),
                None if filed.as_ref().is_ok_and(|report| report.stale_count > 0)
                    || filed.is_err() =>
                {
                    Some(crate::inbox::Inbox::new(None))
                }
                None => None,
            };
            Ok(inbox.map(|inbox| RepoInbox {
                repo: project.label(),
                stale_filed_count: filed.as_ref().ok().map(|report| report.stale_count),
                filed_error: filed.err().map(|error| format!("{error:#}")),
                inbox,
            }))
        })();
        match observed {
            Ok(Some(repo)) => repos.push(repo),
            Ok(None) => {}
            Err(error) => eprintln!("warning: skipping {}: {error:#}", project.label()),
        }
    }
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&WorkspaceInbox {
                schema: "arc-workspace/2",
                repos,
            })?
        );
    } else {
        if repos.is_empty() {
            println!("{}", nothing_found());
            return Ok(());
        }
        for repo in &repos {
            println!("# {}", repo.repo);
            if let Some(count) = repo.stale_filed_count.filter(|count| *count > 0) {
                println!(
                    "  {count} filed items untouched for >14 days: arc journal list --filed --stale 14"
                );
            }
            if let Some(error) = &repo.filed_error {
                println!("  filed items: unavailable ({error})");
            }
            for (name, rows) in repo.inbox.sections() {
                if rows.is_empty() {
                    continue;
                }
                println!("  ## {name}");
                for row in rows {
                    println!("    {}  {}", row.change_id, row.title);
                }
            }
        }
    }
    Ok(())
}

/// Every artifact in the selected stores across the workspace, each with why
/// it is where it is. A reconciliation says what finished, what was shelved,
/// and what a transition superseded, so a hot row's absence is never read as
/// completion.
/// One project's pins in `workspace pins`.
#[derive(Serialize)]
pub(super) struct ProjectPins {
    project: String,
    slug: String,
    journal_dir: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    anchor: Option<String>,
    pins: Vec<crate::journal::PinRow>,
}

#[derive(Serialize)]
pub(super) struct PinsFailure {
    project: String,
    reason: String,
}

/// `arc workspace pins`: every selected project's standing references, and
/// the operator journal's when the scope is every project.
pub(super) fn workspace_pins(scope: WorkspaceScope, json: bool) -> Result<i32> {
    let cfg = crate::config::load()?;
    let scope = ResolvedWorkspaceScope::resolve(scope)?;
    let mut projects = Vec::new();
    let mut failures = Vec::new();
    for project in crate::registry::projects(&cfg)? {
        if project.retired.is_some() || !scope.includes(project.anchor.as_deref()) {
            continue;
        }
        match crate::journal::pin_rows(&project.journal_dir) {
            Ok(pins) if pins.is_empty() => {}
            Ok(pins) => projects.push(ProjectPins {
                project: project.label(),
                slug: project.slug.clone(),
                journal_dir: project.journal_dir.display().to_string(),
                anchor: project
                    .anchor
                    .as_ref()
                    .map(|path| path.display().to_string()),
                pins,
            }),
            Err(error) => failures.push(PinsFailure {
                project: project.label(),
                reason: format!("{error:#}"),
            }),
        }
    }
    let operator = match scope {
        ResolvedWorkspaceScope::Global => {
            match crate::config::global_journal_dir().and_then(|dir| {
                if dir.is_dir() {
                    crate::journal::pin_rows(&dir)
                } else {
                    Ok(Vec::new())
                }
            }) {
                Ok(pins) => pins,
                Err(error) => {
                    failures.push(PinsFailure {
                        project: "operator journal".to_string(),
                        reason: format!("{error:#}"),
                    });
                    Vec::new()
                }
            }
        }
        ResolvedWorkspaceScope::Under(_) => Vec::new(),
    };
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "schema": "arc-workspace-pins/1",
                "scope": scope.view(),
                "projects": projects,
                "operator_journal": operator,
                "failures": failures,
            }))?
        );
    } else {
        let now = chrono::Utc::now();
        if projects.is_empty() && operator.is_empty() {
            println!("pinned: (none)");
        }
        for project in &projects {
            println!("{} ({}):", project.project, project.pins.len());
            for row in &project.pins {
                crate::journal::render_pin_row(row, now);
            }
        }
        if !operator.is_empty() {
            println!("operator journal ({}):", operator.len());
            for row in &operator {
                crate::journal::render_pin_row(row, now);
            }
        }
    }
    for failure in &failures {
        eprintln!(
            "{}: unavailable ({})",
            failure.project,
            failure.reason.replace(['\n', '\r'], " ")
        );
    }
    Ok(if failures.is_empty() { 0 } else { 16 })
}
