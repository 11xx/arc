//! A composition diagnostic has no intent, attempt, checkout or install step.
//! Observations bracket each plan and a second independent plan checks the
//! entire selection before any result (including a conflict) is published.
mod diagnosis;

use super::*;
use crate::commands::gatekeeping;
use serde_json::{json, Value};
use std::time::Instant;

const SCHEMA: &str = "arc-composition-preview/1";
const GAP: &str = "Sequential installs can partially succeed. Intermediate and final compatibility are unverified.";

/// Discovery for execution can initialize or repair a ledger. A preview
/// requires the existing ledger, including for a qualified partner.
pub(super) fn store(ctx: &Ctx) -> Result<Store> {
    let root = if ctx.for_partner_repo {
        Store::root_for_common_dir(&crate::config::load()?, &gitio::common_dir(&ctx.cwd)?)
    } else {
        Store::resolve_root(&ctx.cwd)?
    };
    let mut store = Store::open_at_for(&root, &ctx.cwd)?.context("no existing landing ledger")?;
    store.read_only = true;
    store.review_clearance = crate::policy::load(&gitio::toplevel(&ctx.cwd)?)?
        .policy
        .review_clearance;
    Ok(store)
}

#[derive(Serialize)]
pub(super) struct Layer {
    change_id: String,
    before_tree: String,
    after_tree: String,
    parent_changed: bool,
    head_changed: bool,
    identical_edit: bool,
}

impl Layer {
    pub(super) fn read(
        cwd: &Path,
        member: &MemberPin,
        before: &str,
        after: &str,
        identical_edit: bool,
    ) -> Result<Self> {
        if !gitio::is_ancestor(cwd, before, after)? {
            bail!(
                "{}: projected range does not descend from the preceding layer",
                member.change_id
            );
        }
        Ok(Self {
            change_id: member.change_id.clone(),
            parent_changed: member.base != before,
            head_changed: member.head != after,
            before_tree: gitio::commit_tree(cwd, before)?,
            after_tree: gitio::commit_tree(cwd, after)?,
            identical_edit,
        })
    }
}

#[derive(Serialize)]
struct Failure {
    change_id: String,
    successful_prefix: Vec<String>,
    code: i32,
    message: String,
}

#[derive(Serialize, PartialEq)]
struct Obligation {
    gate: String,
    declaration: String,
    required_by: Vec<String>,
    budget_ms: Option<u64>,
    environment_probe_required: bool,
    suspension: Option<String>,
}

#[derive(Serialize)]
struct Repository {
    repository_id: String,
    project: String,
    mode: &'static str,
    plan: Plan,
    obligations: Vec<Obligation>,
    #[serde(skip)]
    authority: Option<crate::model::AuthorityObserved>,
    layers: Vec<Layer>,
    tree: Option<String>,
    failure: Option<Failure>,
    #[serde(skip)]
    tip: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    diagnosis: Option<diagnosis::Report>,
    replay_ms: u128,
    scratch_bytes: u64,
    #[serde(skip)]
    observed: Value,
    #[serde(skip)]
    projection: Vec<BTreeMap<String, Vec<String>>>,
    #[serde(skip)]
    evidence: Vec<BTreeMap<String, String>>,
}

impl Repository {
    fn confirm(&self, fresh: &Self) -> Result<()> {
        let changed = moved_observation(&self.observed, &fresh.observed)
            .or(moved_field(&self.plan, &fresh.plan)?)
            .or_else(|| (self.authority != fresh.authority).then(|| "integration authority".into()))
            .or_else(|| (self.observed != fresh.observed).then(|| "observation".into()))
            .or_else(|| (self.projection != fresh.projection).then(|| "projected trailers".into()))
            .or_else(|| (self.obligations != fresh.obligations).then(|| "gate obligations".into()))
            .or_else(|| (self.evidence != fresh.evidence).then(|| "gate evidence".into()));
        if let Some(field) = changed {
            bail!("{}: {field} moved during preview", self.project);
        }
        Ok(())
    }

    fn confirm_observation(&self, ctx: &Ctx, store: &Store, members: &[String]) -> Result<()> {
        let fresh = observe(ctx, store, members, &self.plan.target_branch)?;
        if self.observed != fresh {
            bail!(
                "{}: {} moved during preview",
                self.project,
                moved_observation(&self.observed, &fresh)
                    .as_deref()
                    .unwrap_or("member")
            );
        }
        if self.authority != crate::replica::observed_authority(store)? {
            bail!(
                "{}: integration authority moved during preview",
                self.project
            );
        }
        Ok(())
    }

    fn compose(&mut self, scratch: &Path) -> Result<()> {
        let start = Instant::now();
        let mut completed = Vec::new();
        let result = calculate(
            scratch,
            &self.plan,
            &self.projection,
            None,
            &mut completed,
            Some(&mut self.layers),
        )?;
        self.replay_ms = start.elapsed().as_millis();
        match result {
            Ok(tip) => {
                self.tree = Some(gitio::commit_tree(scratch, &tip)?);
                self.tip = Some(tip);
            }
            Err(refusal) => {
                self.failure = Some(Failure {
                    change_id: self.plan.members[completed.len()].change_id.clone(),
                    successful_prefix: completed.into_iter().map(|layer| layer.change_id).collect(),
                    code: refusal.code,
                    message: refusal.message,
                });
            }
        }
        Ok(())
    }
}

fn check_observed(plan: &Plan, observed: &Value) -> Result<()> {
    if observed["target_before"] != plan.target_before {
        bail!("target_before moved during preview");
    }
    for member in &plan.members {
        let row = &observed[&member.change_id];
        if row["head"] != member.head
            || row["base"] != member.base
            || row["patchset_id"] != member.patchset_id
            || row["branch_head"] != member.head
            || member.branch_head.as_ref() != Some(&member.head)
            || !row["pending_landing"].is_null()
            || !row["lifecycle"].is_null()
        {
            bail!("{}: member pins moved during preview", member.change_id);
        }
    }
    Ok(())
}

fn read(
    ctx: &Ctx,
    args: &LandArgs,
    group: &RepoGroup,
    order: usize,
    multi: bool,
    store: &Store,
) -> Result<std::result::Result<Repository, Refusal>> {
    let single = multi && group.member_ids.len() == 1;
    let target = match &args.target {
        Some(target) => target.clone(),
        None => store.state(&group.member_ids[0])?.target_branch,
    };
    let observed = observe(ctx, store, &group.member_ids, &target)?;
    if single {
        let step = match preflight_single_member(
            ctx,
            store,
            group,
            order,
            args.target.as_deref(),
            args.debt.as_deref(),
        )? {
            Ok(step) => step,
            Err(reason) => return Ok(Err(reason)),
        };
        let destination = crate::policy::load_at(&ctx.cwd, &step.plan_view.target_before)?;
        if crate::style::resolved_style_with_policy(&destination, Default::default())?.shape()
            != crate::integration::Shape::FfOnly
        {
            bail!(
                "{}: preview supports only fast-forward single-member integration",
                group.project
            );
        }
        let pin = &step.plan_view.members[0];
        if step.plan_view.target_before != pin.base
            || observed["target_before"] != pin.base
            || observed[&pin.change_id]["head"] != pin.head
            || observed[&pin.change_id]["patchset_id"] != pin.patchset_id
        {
            bail!(
                "{}: preview requires single-member integration from the pinned destination base",
                group.project
            );
        }
    }
    let planned = match plan(
        ctx,
        store,
        &group.member_ids,
        args.target.as_deref(),
        args.debt.as_deref(),
        None,
        args.no_trailers,
    )? {
        Ok(planned) => planned,
        Err(reason) => return Ok(Err(reason)),
    };
    let plan = planned.plan;
    if plan.target_branch != target {
        bail!("target branch moved during preview");
    }
    if multi && !single {
        if let Some(path) = gitio::worktree_for_branch(&ctx.cwd, &target)? {
            if gitio::fresh_read(|| gitio::head(&path))? != plan.target_before {
                bail!("{}: target checkout moved during preview", group.project);
            }
            gatekeeping::checkout_tracked_dirt(&path)?;
        }
    }
    let after = observe(ctx, store, &group.member_ids, &target)?;
    if let Some(field) = moved_observation(&observed, &after) {
        bail!("{field} moved while planning preview");
    }
    check_observed(&plan, &observed)?;
    check_observed(&plan, &after)?;
    for member in &plan.members {
        let range = format!("{}..{}", member.base, member.head);
        let objects = gitio::git(
            &ctx.cwd,
            &[
                "rev-list",
                "--objects",
                "--no-object-names",
                "--missing=print",
                &range,
            ],
        )?;
        if let Some(missing) = objects.lines().find_map(|line| line.strip_prefix('?')) {
            bail!("{}: missing source object {missing}", member.change_id);
        }
    }
    let obligations = planned
        .composed_obligations
        .iter()
        .map(|(name, gate)| {
            let identity = crate::gates::declaration_identity(gate);
            let members = plan
                .members
                .iter()
                .filter(|m| m.gates.get(name) == Some(&identity))
                .map(|m| m.change_id.clone())
                .collect();
            Obligation {
                gate: name.clone(),
                declaration: identity,
                required_by: members,
                budget_ms: gate.budget,
                environment_probe_required: gate.environment.is_some(),
                suspension: gate.budget_suspension.as_ref().map(|s| s.event_id.clone()),
            }
        })
        .collect();
    Ok(Ok(Repository {
        repository_id: group.repository_id.clone(),
        project: group.project.clone(),
        mode: if single { "integrate" } else { "land" },
        plan,
        observed,
        authority: crate::replica::observed_authority(store)?,
        projection: planned.projected_trailers,
        evidence: planned.reports.iter().map(reported_evidence).collect(),
        obligations,
        layers: Vec::new(),
        tree: None,
        failure: None,
        tip: None,
        diagnosis: None,
        replay_ms: 0,
        scratch_bytes: 0,
    }))
}

fn selection(ctx: &Ctx, args: &LandArgs) -> Result<(Vec<RepoGroup>, Selection)> {
    if args
        .changes
        .iter()
        .any(|reference| reference.contains(crate::journal::REFERENCE_SEPARATOR))
    {
        return resolve_groups(ctx, args);
    }
    let store = store(ctx)?;
    let member_ids = args
        .changes
        .iter()
        .map(|arg| store.resolve_change(arg))
        .collect::<Result<Vec<_>>>()?;
    Ok((
        vec![RepoGroup {
            repository_id: store.repository_id,
            project: local_project_name(&[], &ctx.cwd),
            anchor: ctx.cwd.clone(),
            is_local: true,
            member_ids,
        }],
        Selection::new(),
    ))
}

pub(super) fn run(ctx: &Ctx, args: &LandArgs) -> Result<i32> {
    if args.diagnose.is_some()
        && (!(2..=8).contains(&args.changes.len())
            || args.evidence.len() > 32
            || args
                .changes
                .iter()
                .any(|s| s.contains(crate::journal::REFERENCE_SEPARATOR)))
    {
        bail!("diagnosis needs 2–8 local members and at most 32 evidence references");
    }
    let (groups, selected) = selection(ctx, args)?;
    let multi = groups.len() > 1;
    let mut repositories: Vec<Repository> = Vec::new();
    let mut code = 0;
    for recheck in [false, true] {
        gitio::forget_answers();
        if recheck && selection(ctx, args)?.0 != groups {
            bail!("repository or member selection moved during preview");
        }
        let mut inputs = Vec::new();
        for group in &groups {
            let anchor = if group.is_local && !multi {
                &ctx.cwd
            } else {
                &group.anchor
            };
            let ignored = selected
                .iter()
                .filter(|(id, _)| id != &group.repository_id)
                .cloned()
                .collect();
            let local = ctx
                .with_partner_cwd(anchor.clone(), !group.is_local)
                .with_ignored_cross_repo_lands_with(ignored);
            let store = store(&local)?;
            if store.repository_id != group.repository_id {
                bail!(
                    "{}: repository identity moved during preview",
                    group.project
                );
            }
            gatekeeping::ensure_destination_actor(
                &local,
                &crate::policy::load(&gitio::toplevel(anchor)?)?,
            )?;
            if let Some(reason) = crate::replica::integration_refusal(&store)? {
                eprintln!("Cannot preview: {}: {reason}", group.project);
                return Ok(crate::replica::INTEGRATION_AUTHORITY_EXIT_CODE);
            }
            inputs.push((local, store));
        }
        if multi {
            if let Some(code) = check_closure(ctx, &groups, &selected, true)? {
                return Ok(code);
            }
        }
        for (index, (group, (local, store))) in groups.iter().zip(&inputs).enumerate() {
            let (result, bytes) = gitio::preview::isolated(&local.cwd, |scratch| {
                if recheck {
                    repositories[index].confirm_observation(local, store, &group.member_ids)?;
                }
                let mut result = read(local, args, group, index + 1, multi, store)?;
                if let Ok(repo) = &mut result {
                    if recheck {
                        repositories[index].confirm(repo)?;
                    } else if code == 0 {
                        repo.compose(scratch)?;
                        if let Some(check) = &args.diagnose {
                            repo.diagnosis = Some(diagnosis::compare(
                                local, store, scratch, repo, args, check,
                            )?);
                        }
                    }
                }
                Ok(result)
            })?;
            let mut repo = match result {
                Ok(repo) => repo,
                Err(refusal) => {
                    eprintln!("Cannot preview: {}: {}", group.project, refusal.message);
                    return Ok(refusal.code);
                }
            };
            if !recheck {
                repo.scratch_bytes = bytes;
                if let Some(failure) = &repo.failure {
                    code = failure.code;
                }
                repositories.push(repo);
            }
        }
        if recheck && multi {
            // Later repositories may take time. Check the entire vector again
            // after the last plan, with no shared object or ledger answers.
            for ((local, store), (repo, group)) in
                inputs.iter().zip(repositories.iter().zip(&groups))
            {
                gitio::preview::isolated(&local.cwd, |_| {
                    repo.confirm_observation(local, store, &group.member_ids)
                })?;
            }
        }
    }
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "schema": SCHEMA, "diagnostic_only": true, "gates_run": false,
                "compatibility_gap": multi.then_some(GAP), "repositories": repositories
            }))?
        );
    } else {
        println!("Diagnostic only. No gates run or changes installed.");
        if multi {
            println!("{GAP}");
        }
        for repo in &repositories {
            println!("{} ({})", repo.project, repo.repository_id);
            print_plan(&repo.plan, false)?;
            for layer in &repo.layers {
                println!(
                    "  {} tree {} -> {} (identical edit: {})",
                    layer.change_id, layer.before_tree, layer.after_tree, layer.identical_edit
                );
            }
            if let Some(report) = &repo.diagnosis {
                report.render();
            }
            if repo.tree.is_none() && repo.failure.is_none() {
                println!("  skipped after an earlier repository failed");
            }
            if let Some(failure) = &repo.failure {
                println!(
                    "  stopped at {} after [{}]: {}",
                    failure.change_id,
                    failure.successful_prefix.join(", "),
                    failure.message
                );
            }
        }
    }
    Ok(code)
}
