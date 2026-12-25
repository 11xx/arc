use super::*;

#[derive(Debug, Clone, Serialize)]
pub(super) struct MultiRepoPlan {
    schema: &'static str,
    repositories: Vec<MultiRepoStepPlan>,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct MultiRepoStepPlan {
    order: usize,
    project: String,
    repository_id: String,
    anchor: String,
    target_branch: String,
    pub(super) target_before: String,
    mode: &'static str,
    pub(super) members: Vec<MultiRepoMemberPlan>,
    #[serde(skip_serializing_if = "Option::is_none")]
    landing_plan: Option<Plan>,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct MultiRepoMemberPlan {
    pub(super) change_id: String,
    slug: String,
    pub(super) patchset_id: String,
    pub(super) base: String,
    pub(super) head: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    planned_debt: Option<PlannedDebt>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct RepoGroup {
    pub(super) repository_id: String,
    pub(super) project: String,
    pub(super) anchor: PathBuf,
    pub(super) is_local: bool,
    pub(super) member_ids: Vec<String>,
}

pub(super) struct PreparedRepoStep {
    group: RepoGroup,
    target_branch: String,
    needs_debt: bool,
    pub(super) plan_view: MultiRepoStepPlan,
}

pub(super) struct LandedRepoStep {
    project: String,
    anchor: PathBuf,
    target_branch: String,
    changes: Vec<(String, String)>,
}

/// Dispatch `arc land` when at least one argument carries a `<project>::<change>`
/// qualifier. If all resolved arguments live in one repository, runs the single-
/// repository path there; if they span 2+ repositories, runs two-phase
/// coordinated multi-repository landing.
pub(super) fn land_cross_repo_or_dispatch(ctx: &Ctx, args: LandArgs) -> Result<i32> {
    let (groups, seen_members) = resolve_groups(ctx, &args)?;
    // If all references resolved to a single repository, delegate to the
    // single-repository landing path in that repository.
    if groups.len() == 1 {
        let group = groups.into_iter().next().expect("one group");
        let target_ctx = if group.is_local {
            ctx.with_cwd(ctx.cwd.clone())
        } else {
            ctx.with_partner_cwd(group.anchor.clone(), true)
        };
        let store = target_ctx.store()?;
        target_ctx.ensure_declared_actor(&store)?;
        if let Some(refusal) = crate::replica::integration_refusal(&store)? {
            eprintln!("Cannot land: {refusal}");
            return Ok(crate::replica::INTEGRATION_AUTHORITY_EXIT_CODE);
        }
        if args.dry_run {
            return match plan(
                &target_ctx,
                &store,
                &group.member_ids,
                args.target.as_deref(),
                args.debt.as_deref(),
                None,
                args.no_trailers,
            )? {
                Ok(planned) => {
                    print_plan(&planned.plan, args.json)?;
                    Ok(0)
                }
                Err(refusal) => {
                    eprintln!("Cannot land: {}", refusal.message);
                    Ok(refusal.code)
                }
            };
        }
        let mut first = Attempted::default();
        let code = run_attempt(
            &target_ctx,
            &store,
            &args,
            &group.member_ids,
            None,
            &mut first,
        )?;
        if code == 0 || !first.gate_failed {
            return Ok(code);
        }
        return split(&target_ctx, &store, &args, first, code);
    }

    land_multi_repo(ctx, &args, groups, &seen_members)
}

pub(super) type Selection = BTreeSet<(String, String)>;

pub(super) fn resolve_groups(ctx: &Ctx, args: &LandArgs) -> Result<(Vec<RepoGroup>, Selection)> {
    if args.changes.is_empty() {
        bail!("name the changes to land, in landing order");
    }
    let local_store = if args.preview {
        preview::store(ctx)?
    } else {
        ctx.store()?
    };
    let local_repo_id = local_store.repository_id.clone();
    let local_anchor = gitio::primary_worktree(&ctx.cwd).unwrap_or_else(|_| ctx.cwd.clone());
    let cfg = crate::config::load()?;
    let projects = crate::registry::journal_projects(&cfg)?;
    let local_project_label = local_project_name(&projects, &ctx.cwd);

    // Cache opened stores per repository_id for reference resolution.
    let mut stores_by_id: BTreeMap<String, (PathBuf, String, bool, Store)> = BTreeMap::new();
    stores_by_id.insert(
        local_repo_id.clone(),
        (
            local_anchor.clone(),
            local_project_label.clone(),
            true,
            local_store,
        ),
    );

    let mut groups: Vec<RepoGroup> = Vec::new();
    let mut seen_members: BTreeSet<(String, String)> = BTreeSet::new();
    let mut seen_repos: BTreeSet<String> = BTreeSet::new();

    for raw in &args.changes {
        let (repo_id, project, anchor, is_local, change_id) = match parse_cross_repo_ref(raw)? {
            None => {
                let change_id = stores_by_id[&local_repo_id].3.resolve_change(raw)?;
                (
                    local_repo_id.clone(),
                    local_project_label.clone(),
                    local_anchor.clone(),
                    true,
                    change_id,
                )
            }
            Some((prefix, partner_ref)) => {
                let (_proj, anchor, project_name) = resolve_partner_project(&projects, prefix)?;
                let store = if args.preview {
                    preview::store(&ctx.with_partner_cwd(anchor.clone(), true))?
                } else {
                    Store::discover_for_partner(&anchor, false)?
                };
                let repo_id = store.repository_id.clone();
                let is_local = repo_id == local_repo_id;
                let entry = stores_by_id
                    .entry(repo_id.clone())
                    .or_insert_with(|| (anchor.clone(), project_name.clone(), is_local, store));
                let change_id = entry.3.resolve_change(partner_ref).with_context(|| {
                    format!(
                        "cannot resolve {partner_ref:?} in registered project {}",
                        entry.1
                    )
                })?;
                (
                    repo_id,
                    entry.1.clone(),
                    entry.0.clone(),
                    entry.2,
                    change_id,
                )
            }
        };

        if !seen_members.insert((repo_id.clone(), change_id.clone())) {
            bail!("{project}::{change_id} is named twice; each member lands once");
        }
        if let Some(last) = groups.last_mut().filter(|g| g.repository_id == repo_id) {
            last.member_ids.push(change_id);
        } else {
            if !seen_repos.insert(repo_id.clone()) {
                bail!(
                    "changes for repository {project} must be grouped contiguously so landing \
                     order across repositories is unambiguous"
                );
            }
            groups.push(RepoGroup {
                repository_id: repo_id,
                project,
                anchor,
                is_local,
                member_ids: vec![change_id],
            });
        }
    }

    Ok((groups, seen_members))
}

pub(super) fn format_member_arg(group: &RepoGroup, change_id: &str) -> String {
    if group.is_local {
        change_id.to_string()
    } else {
        format!("{}::{change_id}", group.project)
    }
}

pub(super) fn format_cross_repo_command(groups: &[RepoGroup], extras: &[String]) -> String {
    let mut parts: Vec<String> = Vec::new();
    for group in groups {
        for member in &group.member_ids {
            parts.push(format_member_arg(group, member));
        }
    }
    for extra in extras {
        if !parts.contains(extra) {
            parts.push(extra.clone());
        }
    }
    format!("arc land --together {}", parts.join(" "))
}

/// Phase 1 read-only preflight for a repository contributing one change to a
/// coordinated multi-repo landing. Verifies integration authority, openness,
/// target cleanliness, rebase/target readiness, gates, probes, and approval
/// (or `--debt`), ignoring only the mutual cross-repo `lands-with` partners
/// being landed together.
pub(super) fn preflight_single_member(
    repo_ctx: &Ctx,
    store: &Store,
    group: &RepoGroup,
    order: usize,
    target_override: Option<&str>,
    debt: Option<&str>,
) -> Result<std::result::Result<PreparedRepoStep, Refusal>> {
    use crate::blockers::Blocker;
    gitio::forget_mutable_answers();

    let change_id = &group.member_ids[0];
    let state = store.state(change_id)?;
    if state.closure.is_some() {
        return refuse(
            Blocker::Closed.exit_code(),
            format!("{}::{change_id} is already closed", group.project),
        );
    }
    if let Some(pending) = &state.pending_landing {
        return refuse(
            Blocker::LandingPending.exit_code(),
            format!(
                "{}::{change_id} is a member of pending landing {pending}; finish it with \
                 `arc land --recover {pending}`",
                group.project
            ),
        );
    }
    if state.iterating && debt.is_none() {
        return refuse(
            Blocker::Iterating.exit_code(),
            format!(
                "{}::{change_id} declares it is iterating; clear it with `arc iterating \
                 {change_id} --off`",
                group.project
            ),
        );
    }

    let target = target_override.unwrap_or(&state.target_branch).to_string();
    let mut selected = state.clone();
    selected.target_branch = target.clone();
    repo_ctx.ensure_target_declares_actor(&selected)?;

    let Ok(target_before) = gitio::fresh_read(|| gitio::branch_head(&repo_ctx.cwd, &target)) else {
        return refuse(
            Blocker::TargetUnreadable.exit_code(),
            format!(
                "{}::{change_id}: target branch {target:?} cannot be resolved",
                group.project
            ),
        );
    };

    let policy = crate::policy::load_at(&repo_ctx.cwd, &target_before)?;
    super::super::gatekeeping::ensure_destination_actor(repo_ctx, &policy)?;
    if policy.contribution.is_some() {
        return refuse(
            1,
            format!(
                "{}::{change_id}: {target} is a contribution target and cannot be integrated directly",
                group.project
            ),
        );
    }
    let style = crate::style::resolved_style_with_policy(&policy, Default::default())?;
    let shape = style.shape();

    let Some(patchset) = selected.latest_patchset().cloned() else {
        return refuse(
            Blocker::NoValidApproval.exit_code(),
            format!(
                "{}::{change_id} has no patchset; snapshot it first",
                group.project
            ),
        );
    };

    if shape == crate::integration::Shape::FfOnly {
        let (ancestor, contained) =
            crate::integration::ancestry(&repo_ctx.cwd, &target_before, &patchset.head)?;
        if !crate::integration::ff_eligible(ancestor, contained) {
            return refuse(
                Blocker::NeedsRebase.exit_code(),
                format!(
                    "{}::{change_id} has diverged from {target} ({}); rebase it with `arc \
                     rebase {change_id}` before landing",
                    group.project,
                    crate::render::short_sha(&target_before)
                ),
            );
        }
    }

    // Check target checkout cleanliness before mutating ANY repository.
    if let Some(checkout_path) = gitio::worktree_for_branch(&repo_ctx.cwd, &target)? {
        if gitio::fresh_read(|| gitio::head(&checkout_path))? != target_before {
            return refuse(
                1,
                format!(
                    "{}::{change_id}: target checkout {} is not at {}",
                    group.project,
                    checkout_path.display(),
                    crate::render::short_sha(&target_before)
                ),
            );
        }
        if let Err(error) = super::super::gatekeeping::checkout_tracked_dirt(&checkout_path) {
            return refuse(
                1,
                format!(
                    "{}::{change_id}: target checkout is dirty: {error:#}",
                    group.project
                ),
            );
        }
    }

    let mut report = repo_ctx.report_for_integration(store, &selected, &target, shape)?;
    let mut needs_debt = false;
    let mut planned_debt = None;
    if report.blockers().contains(&Blocker::NoValidApproval) {
        if let Some(reason) = debt {
            let debt_plan = super::super::audit::plan_debt(
                repo_ctx,
                store,
                &selected,
                reason,
                None,
                &super::super::audit::IneligibleInputs::default(),
            )?;
            if let Payload::DebtDeclared { missing, .. } = debt_plan.payload() {
                planned_debt = Some(PlannedDebt {
                    kind: *missing,
                    reason: reason.trim().to_string(),
                });
            }
            selected = debt_plan.projected(store, &selected)?;
            selected.target_branch = target.clone();
            report = repo_ctx.report_for_integration(store, &selected, &target, shape)?;
            needs_debt = true;
        }
    }

    if let Some(&first_blocker) = report.blockers().first() {
        let mut explanation = crate::render::blocker_explanation(&selected, &report);
        if explanation.ends_with('\n') {
            explanation.pop();
        }
        let blocker_names: Vec<&str> = report.blockers().iter().map(|b| b.as_str()).collect();
        return refuse(
            first_blocker.exit_code(),
            format!(
                "{}::{change_id} is not ready [{}]:\n{explanation}",
                group.project,
                blocker_names.join(", ")
            ),
        );
    }

    let plan_view = MultiRepoStepPlan {
        order,
        project: group.project.clone(),
        repository_id: group.repository_id.clone(),
        anchor: group.anchor.display().to_string(),
        target_branch: target.clone(),
        target_before,
        mode: "integrate",
        members: vec![MultiRepoMemberPlan {
            change_id: change_id.clone(),
            slug: selected.slug.clone(),
            patchset_id: patchset.id,
            base: patchset.base,
            head: patchset.head,
            planned_debt,
        }],
        landing_plan: None,
    };

    Ok(Ok(PreparedRepoStep {
        group: RepoGroup {
            repository_id: group.repository_id.clone(),
            project: group.project.clone(),
            anchor: group.anchor.clone(),
            is_local: group.is_local,
            member_ids: group.member_ids.clone(),
        },
        target_branch: target,
        needs_debt,
        plan_view,
    }))
}

pub(super) fn print_multi_repo_plan(plan: &MultiRepoPlan, json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(plan)?);
        return Ok(());
    }
    println!(
        "multi-repo land ({} repositories, in declared order):",
        plan.repositories.len()
    );
    for step in &plan.repositories {
        println!(
            "  {}. {} ({}) -> {} at {} ({}):",
            step.order,
            step.project,
            step.repository_id,
            step.target_branch,
            crate::render::short_sha(&step.target_before),
            step.mode
        );
        for member in &step.members {
            let debt_note = member
                .planned_debt
                .as_ref()
                .map(|d| format!(" [debt: {}]", d.kind.as_str()))
                .unwrap_or_default();
            println!(
                "     - {} ({}) {} {}..{}{debt_note}",
                member.slug,
                member.change_id,
                member.patchset_id,
                crate::render::short_sha(&member.base),
                crate::render::short_sha(&member.head),
            );
        }
    }
    Ok(())
}

pub(super) fn print_partial_landing_recovery(
    landed: &[LandedRepoStep],
    failed: &PreparedRepoStep,
    remaining: &[PreparedRepoStep],
    reason: &str,
) {
    eprintln!(
        "Partial multi-repo landing: {} earlier repository(ies) already landed, but {} failed:",
        landed.len(),
        failed.group.project
    );
    eprintln!("Already landed (do not re-run):");
    for step in landed {
        for (change_id, commit) in &step.changes {
            eprintln!(
                "  - {} ({}): {} -> {} at {}",
                step.project,
                step.anchor.display(),
                change_id,
                step.target_branch,
                commit
            );
        }
    }
    eprintln!("Failed:");
    eprintln!(
        "  - {} ({}): {} ({reason})",
        failed.group.project,
        failed.group.anchor.display(),
        failed.group.member_ids.join(", ")
    );
    if !remaining.is_empty() {
        eprintln!("Not attempted:");
        for step in remaining {
            eprintln!(
                "  - {} ({}): {}",
                step.group.project,
                step.group.anchor.display(),
                step.group.member_ids.join(", ")
            );
        }
    }
    eprintln!("Recovery:");
    eprintln!(
        "  Already-landed cross-repo partners now read as integrated and no longer block \
         remaining repositories."
    );
    if remaining.is_empty() {
        if failed.group.member_ids.len() == 1 {
            let change_id = &failed.group.member_ids[0];
            eprintln!(
                "  1. In {}: if {} moved, run `arc rebase {change_id}` (then re-verify/review as \
                 needed), and finish with `arc land {change_id}`",
                failed.group.anchor.display(),
                failed.target_branch
            );
        } else {
            eprintln!(
                "  1. In {}: resolve the failure (e.g. `arc rebase <change>` if {} moved), then \
                 finish with `arc land --together {}`",
                failed.group.anchor.display(),
                failed.target_branch,
                failed.group.member_ids.join(" ")
            );
        }
    } else {
        let mut cmd_args: Vec<String> = failed.group.member_ids.clone();
        for step in remaining {
            for id in &step.group.member_ids {
                cmd_args.push(format!("{}::{id}", step.group.project));
            }
        }
        eprintln!(
            "  1. In {}: resolve the failure (e.g. `arc rebase {}` if {} moved, then re-verify/\
             review as needed), and finish the remaining repositories with `arc land --together {}`",
            failed.group.anchor.display(),
            failed.group.member_ids[0],
            failed.target_branch,
            cmd_args.join(" ")
        );
    }
}

/// Every selected repository must include all open partners.
pub(super) fn check_closure(
    ctx: &Ctx,
    groups: &[RepoGroup],
    selected_set: &Selection,
    preview: bool,
) -> Result<Option<i32>> {
    use crate::blockers::Blocker;

    // 1. Closure check across ALL open same-repo and cross-repo lands-with edges.
    for group in groups {
        let group_ctx = ctx.with_partner_cwd(group.anchor.clone(), !group.is_local);
        let store = if preview {
            preview::store(&group_ctx)?
        } else {
            group_ctx.store()?
        };
        let states = store.readable_states()?;
        for member_id in &group.member_ids {
            let state = states
                .get(member_id)
                .with_context(|| format!("{}::{member_id} cannot be read", group.project))?;
            let Some(report) = lands_with_report(state, &states) else {
                continue;
            };
            if report.needs_withdrawal() {
                eprintln!(
                    "Cannot land: {}::{}",
                    group.project,
                    describe_block(member_id, &report)
                );
                return Ok(Some(Blocker::LandsWith.exit_code()));
            }
            let mut missing: Vec<String> = Vec::new();
            for other in &report.open_members {
                if !group.member_ids.contains(other) {
                    missing.push(format_member_arg(group, other));
                }
            }
            for partner in &report.cross_repo_members {
                if partner.status == "open"
                    && !selected_set.contains(&(
                        partner.partner_repository_id.clone(),
                        partner.partner_change_id.clone(),
                    ))
                {
                    missing.push(format!(
                        "{}::{}",
                        partner.partner_project, partner.partner_change_id
                    ));
                }
            }
            if !missing.is_empty() {
                let cmd = format_cross_repo_command(groups, &missing);
                eprintln!(
                    "Cannot land: {}::{member_id} must land with {}, which this landing leaves \
                     out: {cmd}",
                    group.project,
                    missing.join(", ")
                );
                return Ok(Some(Blocker::LandsWith.exit_code()));
            }
        }
    }

    Ok(None)
}

/// Two-phase coordinated multi-repository `arc land`:
/// Phase 1 verifies closure and readiness across EVERY repository before
/// mutating ANY repository. Phase 2 integrates each repository in declared
/// command order, reporting exact partial-landing recovery instructions if a
/// later repository fails at install time.
pub(super) fn land_multi_repo(
    ctx: &Ctx,
    args: &LandArgs,
    groups: Vec<RepoGroup>,
    selected_set: &BTreeSet<(String, String)>,
) -> Result<i32> {
    if let Some(code) = check_closure(ctx, &groups, selected_set, false)? {
        return Ok(code);
    }
    // 2. Phase 1: Read-only preflight across ALL repositories before mutating ANY.
    let mut prepared: Vec<PreparedRepoStep> = Vec::with_capacity(groups.len());
    for (index, group) in groups.iter().enumerate() {
        let ignored: BTreeSet<(String, String)> = selected_set
            .iter()
            .filter(|(repo_id, _)| repo_id != &group.repository_id)
            .cloned()
            .collect();
        let group_ctx = ctx
            .with_partner_cwd(group.anchor.clone(), !group.is_local)
            .with_ignored_cross_repo_lands_with(ignored);
        let store = group_ctx.store()?;
        group_ctx.ensure_declared_actor(&store)?;
        if let Some(refusal) = crate::replica::integration_refusal(&store)? {
            eprintln!("Cannot land: {}: {refusal}", group.project);
            return Ok(crate::replica::INTEGRATION_AUTHORITY_EXIT_CODE);
        }

        if group.member_ids.len() == 1 {
            match preflight_single_member(
                &group_ctx,
                &store,
                group,
                index + 1,
                args.target.as_deref(),
                args.debt.as_deref(),
            )? {
                Ok(step) => prepared.push(step),
                Err(refusal) => {
                    eprintln!("Cannot land: {}", refusal.message);
                    return Ok(refusal.code);
                }
            }
        } else {
            let planned = match plan(
                &group_ctx,
                &store,
                &group.member_ids,
                args.target.as_deref(),
                args.debt.as_deref(),
                None,
                args.no_trailers,
            )? {
                Ok(planned) => planned,
                Err(refusal) => {
                    eprintln!("Cannot land: {}: {}", group.project, refusal.message);
                    return Ok(refusal.code);
                }
            };
            if let Some(checkout_path) =
                gitio::worktree_for_branch(&group_ctx.cwd, &planned.plan.target_branch)?
            {
                if gitio::fresh_read(|| gitio::head(&checkout_path))? != planned.plan.target_before
                {
                    eprintln!(
                        "Cannot land: {}: target checkout {} is not at {}",
                        group.project,
                        checkout_path.display(),
                        crate::render::short_sha(&planned.plan.target_before)
                    );
                    return Ok(1);
                }
                if let Err(error) = super::super::gatekeeping::checkout_tracked_dirt(&checkout_path)
                {
                    eprintln!(
                        "Cannot land: {}: target checkout is dirty: {error:#}",
                        group.project
                    );
                    return Ok(1);
                }
            }
            let members = planned
                .plan
                .members
                .iter()
                .map(|m| MultiRepoMemberPlan {
                    change_id: m.change_id.clone(),
                    slug: m.slug.clone(),
                    patchset_id: m.patchset_id.clone(),
                    base: m.base.clone(),
                    head: m.head.clone(),
                    planned_debt: m.planned_debt.clone(),
                })
                .collect();
            let target_branch = planned.plan.target_branch.clone();
            let target_before = planned.plan.target_before.clone();
            let plan_view = MultiRepoStepPlan {
                order: index + 1,
                project: group.project.clone(),
                repository_id: group.repository_id.clone(),
                anchor: group.anchor.display().to_string(),
                target_branch: target_branch.clone(),
                target_before,
                mode: "land",
                members,
                landing_plan: Some(planned.plan),
            };
            prepared.push(PreparedRepoStep {
                group: RepoGroup {
                    repository_id: group.repository_id.clone(),
                    project: group.project.clone(),
                    anchor: group.anchor.clone(),
                    is_local: group.is_local,
                    member_ids: group.member_ids.clone(),
                },
                target_branch,
                needs_debt: false,
                plan_view,
            });
        }
    }

    if args.dry_run {
        let multi_plan = MultiRepoPlan {
            schema: MULTI_REPO_PLAN_SCHEMA,
            repositories: prepared.into_iter().map(|step| step.plan_view).collect(),
        };
        print_multi_repo_plan(&multi_plan, args.json)?;
        return Ok(0);
    }

    // 3. Phase 2: Ordered sequential integration across repositories.
    let mut landed: Vec<LandedRepoStep> = Vec::new();
    for (step_idx, step) in prepared.iter().enumerate() {
        // Bypass ONLY cross-repo partners in later (not yet integrated) repos;
        // earlier repos are already integrated and naturally satisfy their edges.
        let remaining_cross_repo: BTreeSet<(String, String)> = prepared[step_idx + 1..]
            .iter()
            .flat_map(|later| {
                later
                    .group
                    .member_ids
                    .iter()
                    .map(|id| (later.group.repository_id.clone(), id.clone()))
            })
            .collect();
        let step_ctx = ctx
            .with_partner_cwd(step.group.anchor.clone(), !step.group.is_local)
            .with_ignored_cross_repo_lands_with(remaining_cross_repo);

        let result: Result<i32> = if step.group.member_ids.len() == 1 {
            let debt = step
                .needs_debt
                .then(|| super::super::gatekeeping::DebtDeclaration {
                    reason: args.debt.clone().unwrap_or_default(),
                    kind: None,
                    read: Default::default(),
                    importance: None,
                });
            super::super::gatekeeping::integrate(
                &step_ctx,
                &step.group.member_ids,
                super::super::gatekeeping::IntegrateArgs {
                    provisional: false,
                    for_replica: None,
                    for_forge: None,
                    shape: None,
                    tags: Vec::new(),
                    into: args.target.clone(),
                    message: None,
                    cleanup: args.cleanup,
                    discard: args.discard,
                    dry_run: false,
                    json: false,
                    expect_basis: None,
                    debt,
                    no_trailers: args.no_trailers,
                },
            )
        } else {
            let store = step_ctx.store()?;
            let mut attempted = Attempted::default();
            run_attempt(
                &step_ctx,
                &store,
                args,
                &step.group.member_ids,
                None,
                &mut attempted,
            )
        };

        match result {
            Ok(0) => {
                let store = step_ctx.store()?;
                let mut changes = Vec::with_capacity(step.group.member_ids.len());
                for change_id in &step.group.member_ids {
                    let st = store.state(change_id)?;
                    let commit = st
                        .closure
                        .as_ref()
                        .and_then(|c| c.integrated_commit.clone())
                        .unwrap_or_else(|| "unknown".into());
                    println!(
                        "landed ({}/{}) {}: {} -> {} at {}",
                        step_idx + 1,
                        prepared.len(),
                        step.group.project,
                        change_id,
                        step.target_branch,
                        crate::render::short_sha(&commit)
                    );
                    changes.push((change_id.clone(), commit));
                }
                let _ = std::io::stdout().flush();
                landed.push(LandedRepoStep {
                    project: step.group.project.clone(),
                    anchor: step.group.anchor.clone(),
                    target_branch: step.target_branch.clone(),
                    changes,
                });
                if step_idx + 1 < prepared.len() {
                    super::super::pause_until_released("ARC_MULTI_LAND_PAUSE")?;
                }
            }
            Ok(code) => {
                if !landed.is_empty() {
                    print_partial_landing_recovery(
                        &landed,
                        step,
                        &prepared[step_idx + 1..],
                        &format!("exited with code {code}"),
                    );
                }
                return Ok(code);
            }
            Err(error) => {
                if !landed.is_empty() {
                    print_partial_landing_recovery(
                        &landed,
                        step,
                        &prepared[step_idx + 1..],
                        &format!("{error:#}"),
                    );
                }
                return Err(error);
            }
        }
    }

    println!(
        "multi-repo land complete: {} repositories landed in order",
        landed.len()
    );
    Ok(0)
}
