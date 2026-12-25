//! Registry-scoped gate costs without journal or change-state projection.

use super::*;
use crate::commands::gate_reports;

const WORKSPACE_GATES_SCHEMA: &str = "arc-workspace-gates/1";

#[derive(Serialize)]
struct WorkspacePerformanceItem {
    project: String,
    anchor: String,
    #[serde(flatten)]
    item: crate::gate_overruns::PerformanceItem,
}

#[derive(Serialize)]
struct Output {
    schema: &'static str,
    scope: BacklogScope,
    collection: CollectionManifest,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    performance_items: Vec<WorkspacePerformanceItem>,
    projects: Vec<ProjectGates>,
    unreachable: Vec<UnreachableProject>,
    retired: Vec<RetiredProject>,
}

#[derive(Serialize)]
struct ProjectGates {
    project: String,
    anchor: String,
    declares_gates: Option<bool>,
    report: Option<gate_reports::GateReport>,
}

pub(super) fn report(scope: WorkspaceScope, show_retired: bool, json: bool) -> Result<i32> {
    let cfg = crate::config::load()?;
    let scope = ResolvedWorkspaceScope::resolve(scope)?;
    let mut output = Output {
        schema: WORKSPACE_GATES_SCHEMA,
        scope: scope.view(),
        collection: CollectionManifest {
            discovered: 0,
            selected: 0,
            skipped: 0,
            empty: 0,
            non_empty: 0,
            failed: 0,
            retired: 0,
            failures: Vec::new(),
        },
        performance_items: Vec::new(),
        projects: Vec::new(),
        unreachable: Vec::new(),
        retired: Vec::new(),
    };
    let registered = crate::registry::projects(&cfg)?;
    let mut reports = observe_projects(
        &registered,
        |project| observed_in(&scope, project),
        None,
        |project, anchor| project_report(&cfg, project, anchor),
    );
    for (index, project) in registered.into_iter().enumerate() {
        let c = &mut output.collection;
        if let Some(retirement) = &project.retired {
            if scope.includes(project.anchor.as_deref()) {
                c.retired += 1;
                if show_retired {
                    output
                        .retired
                        .push(RetiredProject::of(&project, retirement));
                }
            }
            continue;
        }
        c.discovered += 1;
        if !scope.includes(project.anchor.as_deref()) {
            c.skipped += 1;
            continue;
        }
        c.selected += 1;
        if !project.reachable {
            if !project.is_orphan() {
                c.empty += 1;
                continue;
            }
            let reason = if project.anchor.is_some() {
                "anchor does not exist"
            } else {
                "journal name resolves to no single path"
            };
            output.unreachable.push(UnreachableProject {
                slug: project.slug.clone(),
                journal_dir: project.journal_dir.display().to_string(),
                anchor: project.anchor.as_ref().map(|p| p.display().to_string()),
                reason,
            });
            c.failed += 1;
            c.failures.push(CollectionFailure {
                project: project.label(),
                anchor: project.anchor.as_ref().map(|p| p.display().to_string()),
                component: "anchor",
                reason: reason.into(),
            });
            continue;
        }
        let anchor = project
            .anchor
            .as_deref()
            .expect("reachable project has an anchor");
        let result = reports
            .remove(&index)
            .expect("every selected project is read");
        match result {
            Ok(report) => {
                let declares_gates = !report.gates.is_empty();
                if report.failures.is_empty() {
                    if declares_gates {
                        c.non_empty += 1;
                    } else {
                        c.empty += 1;
                    }
                } else {
                    c.failed += 1;
                    for failure in &report.failures {
                        c.failures.push(CollectionFailure {
                            project: project.label(),
                            anchor: Some(anchor.display().to_string()),
                            component: "ledger",
                            reason: serde_json::to_string(failure)?,
                        });
                    }
                }
                output.projects.push(ProjectGates {
                    project: project.label(),
                    anchor: anchor.display().to_string(),
                    declares_gates: Some(declares_gates),
                    report: Some(report),
                });
            }
            Err(error) => {
                c.failed += 1;
                c.failures.push(CollectionFailure {
                    project: project.label(),
                    anchor: Some(anchor.display().to_string()),
                    component: "gates",
                    reason: format!("{error:#}"),
                });
                output.projects.push(ProjectGates {
                    project: project.label(),
                    anchor: anchor.display().to_string(),
                    declares_gates: None,
                    report: None,
                });
            }
        }
    }
    output.projects.sort_by(|a, b| {
        let paid = |project: &ProjectGates| {
            project
                .report
                .as_ref()
                .map(|report| report.landing.last_30_days.measured_ms)
        };
        paid(b)
            .cmp(&paid(a))
            .then_with(|| a.project.cmp(&b.project))
    });
    for project in &output.projects {
        if let Some(report) = &project.report {
            for item in &report.overruns.performance_items {
                output.performance_items.push(WorkspacePerformanceItem {
                    project: project.project.clone(),
                    anchor: project.anchor.clone(),
                    item: item.clone(),
                });
            }
        }
    }
    output.performance_items.sort_by(|a, b| {
        (
            a.item.state,
            std::cmp::Reverse(a.item.priority),
            std::cmp::Reverse(a.item.recent_unexplained_advisory_trees),
            &a.project,
            &a.item.key,
        )
            .cmp(&(
                b.item.state,
                std::cmp::Reverse(b.item.priority),
                std::cmp::Reverse(b.item.recent_unexplained_advisory_trees),
                &b.project,
                &b.item.key,
            ))
    });
    if json {
        println!("{}", serde_json::to_string_pretty(&output)?);
    } else {
        if !output.performance_items.is_empty() {
            let active = output
                .performance_items
                .iter()
                .filter(|entry| {
                    entry.item.state == crate::gate_overruns::PerformanceItemState::Active
                })
                .count();
            let priority = output
                .performance_items
                .iter()
                .filter(|entry| entry.item.priority)
                .count();
            let recovered = output.performance_items.len() - active;
            println!(
                "workspace performance items: {active} active ({priority} priority), {recovered} recovered"
            );
            for entry in &output.performance_items {
                let target = entry.item.key.target_branch.as_deref().unwrap_or("unknown");
                let badge = if entry.item.priority {
                    " [PRIORITY]"
                } else {
                    ""
                };
                let replaced = if entry.item.replaced {
                    " [replaced]"
                } else {
                    ""
                };
                println!(
                    "  [{}]{badge} {} {target}/{}{replaced}: recent {}/{} unexplained, lifetime {} advisory trees ({} changes)",
                    entry.item.state.as_str(),
                    entry.project,
                    entry.item.key.gate,
                    entry.item.recent_unexplained_advisory_trees,
                    entry.item.recent_window_trees,
                    entry.item.lifetime_advisory_overrun_trees,
                    entry.item.affected_changes.len(),
                );
            }
        }
        for project in &output.projects {
            println!(
                "{}: {}",
                project.project,
                match project.declares_gates {
                    Some(true) => "gates declared",
                    Some(false) => "no gates declared",
                    None => "unobserved",
                }
            );
            if let Some(report) = &project.report {
                gate_reports::render(report);
            }
        }
        for retired in &output.retired {
            retired.render();
        }
        render_collection(&output.collection);
    }
    for failure in &output.collection.failures {
        eprintln!(
            "cannot read {} [{}]: {}",
            failure.project, failure.component, failure.reason
        );
    }
    Ok(if output.collection.failed == 0 { 0 } else { 16 })
}

fn open_project_store(
    cfg: &crate::config::Config,
    project: &crate::registry::Project,
    anchor: &Path,
) -> Result<Option<Store>> {
    // A failed registry ledger lookup must not turn unreadable evidence into no runs.
    let ledger = match &project.ledger {
        Some(root) => Some(root.clone()),
        None => crate::registry::ledger_at(cfg, anchor)?,
    };
    ledger
        .as_deref()
        .map(|root| Store::open_at_for(root, anchor))
        .transpose()
        .map(Option::flatten)
}

fn project_report(
    cfg: &crate::config::Config,
    project: &crate::registry::Project,
    anchor: &Path,
) -> Result<gate_reports::GateReport> {
    let store = open_project_store(cfg, project, anchor)?;
    gate_reports::collect(anchor, store.as_ref())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn open_project_store_uses_anchor_operator_policy_and_clearance_under_data_root() {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("repo");
        let data_root = root.path().join("data-root");
        std::fs::create_dir_all(&repo).unwrap();
        crate::gitio::git(&repo, &["init", "-q", "-b", "master"]).unwrap();
        let common = crate::gitio::common_dir(&repo).unwrap();
        let op_dir = common.join("arc");
        std::fs::create_dir_all(&op_dir).unwrap();
        let op_policy = op_dir.join("operator-policy.toml");
        std::fs::write(&op_policy, "[policy]\nreview_clearance = \"assessed\"\n").unwrap();

        let cfg = crate::config::Config {
            sandbox: None,
            ai_home: root.path().join("ai"),
            config_path: root.path().join("config.toml"),
            worktrees_dir: root.path().join("worktrees"),
            data_root: Some(data_root),
            journal_dirs: BTreeMap::new(),
            journal_auto_log: false,
            identity_detect: false,
            provenance_git_identity: crate::config::GitIdentityMode::PerActor,
            intake: BTreeMap::new(),
        };
        let store_root = Store::root_for_common_dir(&cfg, &common);
        std::fs::create_dir_all(&store_root).unwrap();
        std::fs::write(
            store_root.join("config.json"),
            serde_json::json!({
                "schema_version": 1,
                "repository_id": "repo-gates-data-root",
                "created_at": "2026-12-25T00:00:00Z",
            })
            .to_string(),
        )
        .unwrap();

        let project = crate::registry::Project {
            slug: "repo".to_string(),
            journal_dir: root.path().join("journal"),
            anchor: Some(repo.clone()),
            anchor_source: crate::registry::AnchorSource::Binding,
            reachable: true,
            ledger: Some(store_root),
            ledger_root: None,
            retired: None,
        };
        let store = open_project_store(&cfg, &project, &repo).unwrap().unwrap();
        assert_eq!(
            store.operator_policy_path.as_deref(),
            Some(op_policy.as_path())
        );
        assert_eq!(
            store.review_clearance,
            crate::policy::ReviewClearance::Assessed
        );
    }
}
