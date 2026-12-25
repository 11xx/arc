use super::*;

pub const PLAN_SCHEMA: &str = "arc-landing-plan/1";

pub const MULTI_REPO_PLAN_SCHEMA: &str = "arc-multi-repo-landing-plan/1";

/// A refusal with the exit code of the blocker it answers to.
pub(super) struct Refusal {
    pub(super) code: i32,
    pub(super) message: String,
}

pub(super) fn refuse<T>(
    code: i32,
    message: impl Into<String>,
) -> Result<std::result::Result<T, Refusal>> {
    Ok(Err(Refusal {
        code,
        message: message.into(),
    }))
}

/// One member as the plan pins it. Commit compares a fresh reading of every
/// field with this one, and any difference refuses naming the field.
#[derive(Debug, Clone, Serialize)]
pub(super) struct MemberPin {
    pub(super) change_id: String,
    pub(super) slug: String,
    pub(super) patchset_id: String,
    pub(super) base: String,
    pub(super) head: String,
    /// Whether the landing replays the member onto a base other than the
    /// one its patchset records.
    pub(super) replayed: bool,
    /// The approval of the exact patchset a replayed member carries, which
    /// read its edit and not the base it lands on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) replayed_approval: Option<String>,
    /// Where the change's branch stands now.
    pub(super) branch_head: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) brief_digest: Option<String>,
    /// Every verdict recorded on the patchset, by event.
    pub(super) verdicts: Vec<String>,
    pub(super) external_verdicts: Vec<String>,
    pub(super) approval: ApprovalPin,
    pub(super) holds: Vec<String>,
    pub(super) blocking_findings: Vec<String>,
    /// The latest debt declared on the change, by event.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) debt: Option<String>,
    /// The debt this landing would declare in place of an absent approval.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) planned_debt: Option<PlannedDebt>,
    pub(super) lands_with: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) cross_repo_lands_with: Vec<CrossRepoLandsWithPartner>,
    pub(super) prerequisites: Vec<PrerequisitePin>,
    /// The member's required gates and their declaration identities.
    pub(super) gates: BTreeMap<String, String>,
    pub(super) gate_budgets: BTreeMap<String, BudgetConstraint>,
    pub(super) budget_rules: Option<crate::gate_budget::BudgetRules>,
    pub(super) policy: serde_json::Value,
    pub(super) danger: crate::model::DangerScope,
    pub(super) iterating: bool,
    /// Contribution trailers that landing would auto-stamp onto this member's
    /// commits when enabled and non-empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) auto_trailers: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct ApprovalPin {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) reviewed_with_findings: Option<crate::model::ReviewedWithFindings>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) replayed_approval: Option<crate::model::ReplayedIdentical>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) verdict_event_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) external_verdict_event_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) debt_event_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct PlannedDebt {
    pub(super) kind: crate::model::DebtMissing,
    pub(super) reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct PrerequisitePin {
    pub(super) change_id: String,
    /// `landing` for an earlier member of this landing, else the closure
    /// event that satisfied it.
    pub(super) satisfied_by: String,
}

pub(super) fn is_legacy_mode(mode: &crate::gate_budget::BudgetMode) -> bool {
    mode.is_legacy()
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct BudgetConstraint {
    concurrent_acceptance: Option<crate::gate_concurrency::AcceptanceRef>,
    pub(super) budget_ms: Option<u64>,
    pub(super) sources: Vec<crate::gate_budget::BudgetSource>,
    #[serde(default, skip_serializing_if = "is_legacy_mode")]
    pub(super) budget_mode: crate::gate_budget::BudgetMode,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) budget_mode_sources: Vec<crate::gate_budget::BudgetModeSource>,
    /// A condition of the moment of judgement, outside the pinned basis.
    #[serde(skip)]
    pub(super) suspension: Option<std::sync::Arc<crate::gate_suspension::Suspension>>,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct GateUnion {
    exclusive: Option<String>,
    admission_ms: Option<u128>,
    identity: String,
    pub(super) binds: &'static str,
    command: String,
    pub(super) required_by: Vec<String>,
}

/// What a landing would do, decided before anything is written.
#[derive(Debug, Clone, Serialize)]
pub(super) struct Plan {
    pub(super) schema: &'static str,
    /// `stack` when every member stands on the one before it, the first on
    /// the target; `composed` when arc replays a member onto another base.
    pub(super) shape: Shape,
    pub(super) target_branch: String,
    pub(super) target_before: String,
    /// The revision the landing installs: the top member's head for a
    /// stack, the composed head once a composed landing has replayed.
    pub(super) target_after: Option<String>,
    pub(super) tree: Option<String>,
    pub(super) members: Vec<MemberPin>,
    pub(super) components: Vec<Vec<String>>,
    pub(super) gates: BTreeMap<String, GateUnion>,
    pub(super) budget_rules: Option<crate::gate_budget::BudgetRules>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum Shape {
    Stack,
    Composed,
}

impl Plan {
    pub(super) fn after(&self) -> &str {
        self.target_after
            .as_deref()
            .expect("a landing about to move its target knows its head")
    }

    pub(super) fn installed_tree(&self) -> &str {
        self.tree
            .as_deref()
            .expect("a landing about to move its target knows its tree")
    }
}

/// A plan with the readings authorization is built from.
pub(super) struct Planned {
    pub(super) plan: Plan,
    pub(super) states: Vec<ChangeState>,
    pub(super) reports: Vec<crate::status::StatusReport>,
    pub(super) declarations: Vec<crate::integration::Declarations>,
    /// Every gate a member requires, under its one shared declaration (for stack landings).
    pub(super) gates: Vec<(String, crate::gates::Gate)>,
    /// Per-member, per-commit scoped contribution trailers keyed by original
    /// commit SHA (empty when auto-stamping is disabled or nothing is missing).
    pub(super) projected_trailers: Vec<BTreeMap<String, Vec<String>>>,
    /// Whether at least one member has missing applicable trailers to stamp.
    pub(super) any_stamping: bool,
    /// Every distinct `(gate_name, declaration_identity)` obligation across members,
    /// preserving distinct per-member `Witness:` / `Change-size:` inputs for composed landings.
    pub(super) composed_obligations: Vec<(String, crate::gates::Gate)>,
}

pub(super) fn brief_digest(state: &ChangeState) -> Option<String> {
    use sha2::{Digest, Sha256};
    state.latest_brief().map(|brief| {
        format!(
            "sha256:{}",
            hex::encode(Sha256::digest(brief.body.as_bytes()))
        )
    })
}

/// Blockers a landing answers itself: gates run once at the top head, an
/// earlier member satisfies a prerequisite, and the landing holds the whole
/// component. Every other blocker refuses.
pub(super) fn landing_answers(blocker: crate::blockers::Blocker, replayed: bool) -> bool {
    use crate::blockers::Blocker;
    matches!(
        blocker,
        Blocker::GatesNotGreen
            | Blocker::MergedTreeUnevaluated
            | Blocker::BlockedByChanges
            | Blocker::LandsWith
    ) || (replayed && blocker == Blocker::NeedsRebase)
}

/// The members in dependency order: each after every member it is
/// `blocked_by`, ties kept in the order given. `None` when the prerequisites
/// among them form a cycle.
pub(super) fn dependency_order(members: &[ChangeState]) -> Option<Vec<usize>> {
    let ids: Vec<&str> = members.iter().map(|m| m.change_id.as_str()).collect();
    let mut placed: Vec<usize> = Vec::new();
    while placed.len() < members.len() {
        let next = (0..members.len()).find(|index| {
            !placed.contains(index)
                && members[*index].blocked_by.iter().all(|prerequisite| {
                    ids.iter()
                        .position(|id| id == prerequisite)
                        .is_none_or(|position| placed.contains(&position))
                })
        })?;
        placed.push(next);
    }
    Some(placed)
}

/// Plan a stack landing of `references`. Reads only; a refusal carries the
/// exit code of the blocker it answers to.
pub(super) fn plan(
    ctx: &Ctx,
    store: &Store,
    references: &[String],
    target: Option<&str>,
    debt: Option<&str>,
    attempt: Option<&str>,
    no_trailers: bool,
) -> Result<std::result::Result<Planned, Refusal>> {
    gitio::forget_mutable_answers();
    use crate::blockers::Blocker;
    if references.is_empty() {
        bail!("name the changes to land, in landing order");
    }
    let mut ids = Vec::new();
    for reference in references {
        let id = store.resolve_change(reference)?;
        if ids.contains(&id) {
            bail!("{id} is named twice; each member lands once");
        }
        ids.push(id);
    }
    let states = store.readable_states()?;
    let mut members = Vec::new();
    for id in &ids {
        let state = states
            .get(id)
            .cloned()
            .with_context(|| format!("{id} cannot be read"))?;
        members.push(state);
    }
    let Some(order) = dependency_order(&members) else {
        return refuse(
            Blocker::BlockedByChanges.exit_code(),
            format!(
                "the prerequisites among {} form a cycle, so no member can land first",
                ids.join(", ")
            ),
        );
    };
    let members: Vec<ChangeState> = order.iter().map(|index| members[*index].clone()).collect();
    let ids: Vec<String> = order.iter().map(|index| ids[*index].clone()).collect();
    let explicit_target = target;
    let target = match target {
        Some(target) => target.to_string(),
        None => members[0].target_branch.clone(),
    };
    for member in &members {
        if member.is_closed() {
            return refuse(
                Blocker::Closed.exit_code(),
                format!("{} is already closed", member.change_id),
            );
        }
        if let Some(pending) = member
            .pending_landing
            .as_deref()
            .filter(|pending| Some(*pending) != attempt)
        {
            return refuse(
                Blocker::LandingPending.exit_code(),
                format!(
                    "{} is a member of pending landing {pending}; finish it with `arc land --recover \
                     --recover {pending}`",
                    member.change_id
                ),
            );
        }
        if explicit_target.is_none() && member.target_branch != target {
            return refuse(
                1,
                format!(
                    "{} targets {}, not {target}; one landing moves one target",
                    member.change_id, member.target_branch
                ),
            );
        }
    }
    let Ok(target_before) = gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, &target)) else {
        return refuse(
            Blocker::TargetUnreadable.exit_code(),
            format!("target branch {target:?} cannot be resolved"),
        );
    };

    // A member stands where it lands when its recorded base is the revision
    // before it: the target for the first, the previous member's landed head
    // for the rest. Every other member is replayed onto that revision, and
    // every member after a replayed one lands on a commit nobody recorded.
    let mut replayed = Vec::new();
    let mut tip = Some(target_before.clone());
    let mut commits = 0usize;
    for member in &members {
        let Some(patchset) = member.latest_patchset() else {
            return refuse(
                Blocker::NoValidApproval.exit_code(),
                format!("{} has no patchset; snapshot it first", member.change_id),
            );
        };
        crate::git_health::guard_shipped_patchset(
            &ctx.cwd,
            &patchset.base,
            &patchset.head,
            &target_before,
        )?;
        if gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, &member.branch))
            .ok()
            .as_deref()
            != Some(&patchset.head)
        {
            return refuse(
                Blocker::NoValidApproval.exit_code(),
                format!(
                    "{}'s branch moved from its recorded patchset {}; snapshot it first",
                    member.change_id, patchset.id
                ),
            );
        }
        let own: usize = gitio::git(
            &ctx.cwd,
            &[
                "rev-list",
                "--count",
                &format!("{}..{}", patchset.base, patchset.head),
            ],
        )?
        .trim()
        .parse()?;
        if own == 0 {
            return refuse(
                Blocker::NoValidApproval.exit_code(),
                format!(
                    "{}'s patchset {} has no commits to land",
                    member.change_id, patchset.id
                ),
            );
        }
        commits += own;
        let replays = tip.as_deref() != Some(patchset.base.as_str());
        replayed.push(replays);
        tip = (!replays).then(|| patchset.head.clone());
    }
    let shape = if replayed.contains(&true) {
        Shape::Composed
    } else {
        Shape::Stack
    };
    let target_after = tip;
    let tree = target_after
        .as_deref()
        .map(|after| gitio::commit_tree(&ctx.cwd, after))
        .transpose()?;

    // Must-land-together components travel whole.
    let mut components: Vec<Vec<String>> = Vec::new();
    for member in &members {
        let Some(report) =
            lands_with_report_ignoring(member, &states, &ctx.ignored_cross_repo_lands_with)
        else {
            continue;
        };
        if report.needs_withdrawal() {
            return refuse(
                Blocker::LandsWith.exit_code(),
                describe_block(&member.change_id, &report),
            );
        }
        let mut missing: Vec<String> = report
            .open_members
            .iter()
            .filter(|other| !ids.contains(other))
            .cloned()
            .collect();
        missing.extend(report.open_cross_repo.iter().cloned());
        if !missing.is_empty() {
            let mut all = ids.clone();
            all.extend(missing.iter().cloned());
            return refuse(
                Blocker::LandsWith.exit_code(),
                format!(
                    "{} must land with {}, which this landing leaves out: arc land --together {}",
                    member.change_id,
                    missing.join(", "),
                    all.join(" ")
                ),
            );
        }
        if !member.lands_with.is_empty() {
            let mut component: Vec<String> = member.lands_with.clone();
            component.push(member.change_id.clone());
            component.sort();
            if !components.contains(&component) {
                components.push(component);
            }
        }
    }

    // The destination governs every member: its policy at the revision the
    // landing starts from.
    let policy = crate::policy::load_at(&ctx.cwd, &target_before)?;
    super::super::gatekeeping::ensure_destination_actor(ctx, &policy)?;
    if policy.contribution.is_some() {
        return refuse(
            1,
            format!("{target} receives contributions one change at a time; integrate each"),
        );
    }
    let style = crate::style::resolved_style_with_policy(&policy, Default::default())?;
    if style.shape() != crate::integration::Shape::FfOnly {
        return refuse(
            1,
            format!(
                "{target} integrates with a merge commit; a landing fast-forwards it, so \
                 integrate each member"
            ),
        );
    }
    if policy.integration_history == crate::policy::History::Squash {
        let count = commits;
        if count > 1 {
            return refuse(
                1,
                format!(
                    "integration history is squash and the landing has {count} commits since \
                     {}; squash each member and land one commit",
                    crate::render::short_sha(&target_before)
                ),
            );
        }
    }

    let mut pins = Vec::new();
    let mut reports = Vec::new();
    let mut projected_states = Vec::new();
    let mut declarations_used = Vec::new();
    let mut projected_trailers_list = Vec::new();
    let auto_trailers = !no_trailers && policy.trailers.auto;
    let mut union: BTreeMap<String, GateUnion> = BTreeMap::new();
    let mut gate_declarations: BTreeMap<String, crate::gates::Gate> = BTreeMap::new();
    let mut composed_by_key: BTreeMap<(String, String), crate::gates::Gate> = BTreeMap::new();
    let mut composed_order: Vec<(String, String)> = Vec::new();
    let mut budget_rules = None;
    let top_index = members.len() - 1;
    let mut top_gates: BTreeMap<String, String> = BTreeMap::new();
    let mut earlier_heads: Vec<String> = Vec::new();
    for (index, member) in members.iter().enumerate() {
        let mut selected = member.clone();
        selected.target_branch = target.clone();
        ctx.ensure_target_declares_actor(&selected)?;
        let mut report = ctx.report_for_landing_member(
            store,
            &selected,
            &target,
            crate::integration::Shape::FfOnly,
            &earlier_heads,
        )?;
        let mut planned_debt = None;
        if report.blockers().contains(&Blocker::NoValidApproval) {
            if let Some(reason) = debt {
                let debt_plan = super::super::audit::plan_debt(
                    ctx,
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
                report = ctx.report_for_landing_member(
                    store,
                    &selected,
                    &target,
                    crate::integration::Shape::FfOnly,
                    &earlier_heads,
                )?;
            }
        }
        let observed_tree = gitio::merge_outcome(
            &ctx.cwd,
            &target_before,
            &member
                .latest_patchset()
                .context("a planned member has a patchset")?
                .head,
        )?
        .tree;
        if report.observed_target_head.as_deref() != Some(target_before.as_str())
            || report.merged_tree != observed_tree
        {
            return refuse(1, "landing readiness coordinates moved while planning");
        }
        if member.iterating {
            return refuse(
                Blocker::Iterating.exit_code(),
                format!(
                    "{} declares it is iterating; clear it with arc iterating {} --off",
                    member.change_id, member.change_id
                ),
            );
        }
        // Prerequisites: an earlier member satisfies one inside this
        // landing; any other must already be integrated.
        let mut prerequisites = Vec::new();
        for prerequisite in &member.blocked_by {
            if let Some(position) = ids.iter().position(|id| id == prerequisite) {
                if position >= index {
                    return refuse(
                        Blocker::BlockedByChanges.exit_code(),
                        format!(
                            "{} needs {prerequisite} first; name {prerequisite} before it",
                            member.change_id
                        ),
                    );
                }
                prerequisites.push(PrerequisitePin {
                    change_id: prerequisite.clone(),
                    satisfied_by: "landing".into(),
                });
                continue;
            }
            let ready = report
                .blocker_status
                .blockers_ready
                .iter()
                .find(|dependency| &dependency.change_id == prerequisite);
            match ready {
                Some(dependency) if dependency.integrated => prerequisites.push(PrerequisitePin {
                    change_id: prerequisite.clone(),
                    satisfied_by: states
                        .get(prerequisite)
                        .and_then(|state| state.closure.as_ref())
                        .map(|closure| closure.event_id.clone())
                        .unwrap_or_else(|| dependency.status.clone()),
                }),
                _ => {
                    return refuse(
                        Blocker::BlockedByChanges.exit_code(),
                        format!(
                            "{} needs {prerequisite}, which has not integrated and is not in \
                             this landing",
                            member.change_id
                        ),
                    )
                }
            }
        }
        // Its own attempt holds a member it is committing.
        let held_by_this_attempt =
            attempt.is_some() && member.pending_landing.as_deref() == attempt;
        if let Some(blocker) = report.blockers().iter().find(|blocker| {
            !landing_answers(**blocker, replayed[index])
                && !(held_by_this_attempt && **blocker == Blocker::LandingPending)
        }) {
            let mut explanation = crate::render::blocker_explanation(&selected, &report);
            if explanation.ends_with('\n') {
                explanation.pop();
            }
            return refuse(blocker.exit_code(), explanation);
        }
        let patchset = selected
            .latest_patchset()
            .context("a planned member has a patchset")?
            .clone();
        if replayed[index] && report.reviewed_with_findings.is_some() {
            return refuse(Blocker::NoValidApproval.exit_code(), format!(
                "{} has final-round findings on its recorded range; rebase and triage the replayed range before landing",
                member.change_id
            ));
        }
        let approval = crate::integration::approval(&selected, &report, &patchset.id);
        // Identify the review a composed replay must either preserve by
        // exact edit equality or account for with replayed-unread debt.
        let replayed_approval =
            (replayed[index] && planned_debt.is_none() && approval.audit_debt_event_id.is_none())
                .then(|| {
                    approval.verdict_event_id.clone().or_else(|| {
                        approval
                            .external_verdict
                            .as_ref()
                            .map(|external| external.event_id.clone())
                    })
                })
                .flatten();
        if let Some(read) = &replayed_approval {
            if let Some(reason) = debt {
                planned_debt = Some(PlannedDebt {
                    kind: crate::model::DebtMissing::ReplayedUnread,
                    reason: reason.trim().to_string(),
                });
            } else if approval.verdict_event_id.is_none() || approval.verdict_provisional.is_some()
            {
                return refuse(
                    Blocker::NoValidApproval.exit_code(),
                    format!("{} cannot carry approval {read} through replay; land with --debt <why>, or land it where it stands (replayed-unread)", member.change_id),
                );
            }
        }
        let declarations = ctx.declarations(&selected)?;
        let mut errors = declarations.gates.budget_errors();
        errors.extend(declarations.gates.declaration_errors());
        if !errors.is_empty() {
            return refuse(
                Blocker::GatesNotGreen.exit_code(),
                format!("{}: {}", member.change_id, errors.join("; ")),
            );
        }
        crate::gate_budget::merge_rules(&mut budget_rules, declarations.gates.budget.clone());
        let required: Vec<(String, String, String, bool, String, crate::gates::Gate)> =
            declarations
                .gates
                .required_for_event(&selected.profile, crate::model::GateEvent::Integration)
                .into_iter()
                .map(|(name, gate)| {
                    (
                        name.clone(),
                        crate::gates::definition_identity(gate),
                        crate::gates::declaration_identity(gate),
                        gate.binds.is_tree(),
                        gate.command.clone(),
                        (*gate).clone(),
                    )
                })
                .collect();
        let mut gates = BTreeMap::new();
        let mut def_gates = BTreeMap::new();
        for (name, def_identity, evidence_identity, binds_tree, command, declared) in required {
            let name = &name;
            match union.get_mut(name) {
                Some(existing) if existing.identity != def_identity => {
                    return refuse(
                        Blocker::GatesNotGreen.exit_code(),
                        format!(
                            "gate {name:?} is declared one way for {} and another for {}; \
                             one landing runs one declaration of each gate",
                            existing.required_by.join(", "),
                            member.change_id
                        ),
                    );
                }
                Some(existing) => {
                    existing.required_by.push(member.change_id.clone());
                    let combined = gate_declarations
                        .get_mut(name)
                        .expect("a union gate has a declaration");
                    if combined
                        .exclusive
                        .as_ref()
                        .zip(declared.exclusive.as_ref())
                        .is_some_and(|(left, right)| left != right)
                    {
                        return refuse(Blocker::GatesNotGreen.exit_code(), format!("gate {name:?} has conflicting exclusive locks across landing members"));
                    }
                    combined.absorb_budget(&declared);
                    combined.absorb_admission(&declared);
                    if index == top_index {
                        combined.gate_trailers = declared.gate_trailers.clone();
                    }
                    existing.exclusive = combined.exclusive.clone();
                    existing.admission_ms = crate::exclusive::Request::for_gate(combined)
                        .map(|request| request.admission.as_millis());
                }
                None => {
                    let exclusive = declared.exclusive.clone();
                    let admission_ms = crate::exclusive::Request::for_gate(&declared)
                        .map(|request| request.admission.as_millis());
                    gate_declarations.insert(name.clone(), declared.clone());
                    union.insert(
                        name.clone(),
                        GateUnion {
                            exclusive,
                            admission_ms,
                            identity: def_identity.clone(),
                            binds: if binds_tree { "tree" } else { "commit" },
                            command: command.clone(),
                            required_by: vec![member.change_id.clone()],
                        },
                    );
                }
            }
            let key = (name.clone(), evidence_identity.clone());
            match composed_by_key.get_mut(&key) {
                Some(existing) => {
                    existing.absorb_budget(&declared);
                    existing.absorb_admission(&declared);
                }
                None => {
                    composed_order.push(key.clone());
                    composed_by_key.insert(key, declared);
                }
            }
            gates.insert(name.clone(), evidence_identity);
            def_gates.insert(name.clone(), def_identity);
        }
        if index == top_index {
            top_gates = def_gates;
        }
        let (member_projected_trailers, member_auto_trailers) = if auto_trailers {
            let mut with_ctx = selected.clone();
            with_ctx.set_review_context(declarations.review_context.clone());
            // A replayed member lands on a base its pre-integration review did
            // not read, so review credit must not transfer onto replayed commits.
            let preview = crate::commands::rewrite::preview_range_trailers_for_landing(
                &ctx.cwd,
                &with_ctx,
                &policy,
                &report.danger,
                &patchset.base,
                &patchset.head,
                !replayed[index],
            )?;
            (preview.per_commit, preview.trailers)
        } else {
            (BTreeMap::new(), Vec::new())
        };
        projected_trailers_list.push(member_projected_trailers);
        let normalized =
            super::super::gatekeeping::normalized_declarations(declarations, &selected);
        pins.push(MemberPin {
            change_id: member.change_id.clone(),
            slug: member.slug.clone(),
            patchset_id: patchset.id.clone(),
            base: patchset.base.clone(),
            head: patchset.head.clone(),
            replayed: replayed[index],
            replayed_approval,
            branch_head: gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, &member.branch)).ok(),
            brief_digest: brief_digest(member),
            verdicts: member
                .verdicts
                .iter()
                .filter(|verdict| verdict.patchset_id == patchset.id)
                .map(|verdict| verdict.event_id.clone())
                .collect(),
            external_verdicts: member
                .external_verdicts
                .iter()
                .map(|verdict| verdict.event_id.clone())
                .collect(),
            approval: ApprovalPin {
                reviewed_with_findings: report.reviewed_with_findings.clone(),
                replayed_approval: report.replayed_approval.clone(),
                verdict_event_id: approval.verdict_event_id.clone(),
                external_verdict_event_id: approval
                    .external_verdict
                    .as_ref()
                    .map(|external| external.event_id.clone()),
                debt_event_id: planned_debt
                    .is_none()
                    .then(|| approval.audit_debt_event_id.clone())
                    .flatten(),
            },
            holds: member.holds.keys().cloned().collect(),
            blocking_findings: report.open_blocking_findings.clone(),
            debt: member.debt.as_ref().map(|debt| debt.event_id.clone()),
            planned_debt,
            lands_with: member.lands_with.clone(),
            cross_repo_lands_with: member.cross_repo_lands_with.clone(),
            prerequisites,
            gates,
            gate_budgets: normalized
                .gates
                .iter()
                .map(|(name, gate)| {
                    (
                        name.clone(),
                        BudgetConstraint {
                            concurrent_acceptance: gate.concurrent_acceptance.clone(),
                            budget_ms: gate.budget_ms,
                            sources: gate.budget_sources.clone(),
                            budget_mode: gate
                                .budget_mode
                                .unwrap_or(crate::gate_budget::BudgetMode::Legacy),
                            budget_mode_sources: gate.budget_mode_sources.clone(),
                            suspension: gate_declarations
                                .get(name)
                                .and_then(|declared| declared.budget_suspension.clone()),
                        },
                    )
                })
                .collect(),
            budget_rules: normalized.budget_rules.clone(),
            policy: serde_json::to_value(&normalized.policy)?,
            danger: report.danger.clone(),
            iterating: member.iterating,
            auto_trailers: member_auto_trailers,
        });
        earlier_heads.push(patchset.head.clone());
        reports.push(report);
        projected_states.push(selected);
        declarations_used.push(normalized);
    }
    // Mixed-policy landings resolve strictest-wins across all members sharing a gate.
    for pin in &mut pins {
        for (name, constraint) in &mut pin.gate_budgets {
            if let Some(union_gate) = gate_declarations.get(name) {
                let union_mode = union_gate.effective_budget_mode();
                let resolved = constraint.budget_mode.strictest(union_mode);
                constraint.budget_mode = resolved;
                if !resolved.is_legacy() {
                    constraint
                        .budget_mode_sources
                        .extend(union_gate.effective_budget_mode_sources().iter().cloned());
                    constraint
                        .budget_mode_sources
                        .sort_by(|a, b| (&a.source, a.mode).cmp(&(&b.source, b.mode)));
                    constraint.budget_mode_sources.dedup();
                } else {
                    constraint.budget_mode_sources.clear();
                }
                if constraint.suspension.is_none() {
                    constraint.suspension = union_gate.budget_suspension.clone();
                }
            }
        }
    }
    for ((name, _), gate) in &mut composed_by_key {
        if let Some(union_gate) = gate_declarations.get(name) {
            gate.budget_mode = crate::gate_budget::BudgetMode::strictest_opt(
                gate.budget_mode,
                union_gate.budget_mode,
            );
            gate.budget_mode_sources
                .extend(union_gate.effective_budget_mode_sources().iter().cloned());
            gate.budget_mode_sources
                .sort_by(|a, b| (&a.source, a.mode).cmp(&(&b.source, b.mode)));
            gate.budget_mode_sources.dedup();
        }
    }
    let composed_obligations: Vec<(String, crate::gates::Gate)> = composed_order
        .into_iter()
        .map(|key| {
            let gate = composed_by_key
                .remove(&key)
                .expect("ordered key exists in composed obligations");
            (key.0, gate)
        })
        .collect();
    // Every distinct gate obligation runs in this attempt across sequential
    // passes, whatever member profile or trailer declaration required it.
    // The strictest total bounds the complete pass schedule.
    let combined = crate::gates::GatesFile {
        budget: budget_rules.clone(),
        gates: gate_declarations
            .iter()
            .map(|(name, gate)| (name.clone(), gate.clone()))
            .collect(),
        ..Default::default()
    };
    let mut errors = combined.budget_errors();
    if let Some(rules) = &combined.budget {
        let passes = super::super::gatekeeping::group_landing_passes(&composed_obligations);
        let cost = passes.iter().try_fold(0_u64, |acc, pass| {
            let pass_cost = crate::gate_concurrency::total(pass)?;
            acc.checked_add(pass_cost)
        });
        match (cost, rules.total) {
            (Some(cost), Some(total)) if cost > total => errors.push(format!(
                "budget: integration sum {} exceeds total {} (combined landing suite)",
                crate::gate_budget::duration(cost), crate::gate_budget::duration(total)
            )),
            (None, _) => errors.push("combined integration budget is unavailable; declare every budget and check for overflow".into()),
            _ => {}
        }
    }
    if !errors.is_empty() {
        return refuse(
            Blocker::GatesNotGreen.exit_code(),
            format!(
                "combined suite for {}: {}",
                ids.join(", "),
                errors.join("; ")
            ),
        );
    }
    if union.is_empty() {
        return refuse(
            Blocker::GatesNotGreen.exit_code(),
            "no required gates declared for this landing; declare an integration gate before landing",
        );
    }
    // A stack runs at its top head: every gate a member requires must be one
    // the top head requires, under the same gate definition (distinct per-member
    // trailer obligations are each executed and bound individually at the top head).
    for (name, gate) in union.iter().filter(|_| shape == Shape::Stack) {
        if top_gates.get(name) != Some(&gate.identity) {
            return refuse(
                Blocker::GatesNotGreen.exit_code(),
                format!(
                    "{} requires gate {name:?}, which the top head {} does not declare the \
                     same way; the landing runs one gate set at the top head",
                    gate.required_by.join(", "),
                    crate::render::short_sha(target_after.as_deref().unwrap_or_default())
                ),
            );
        }
    }
    let any_stamping = pins.iter().any(|pin| !pin.auto_trailers.is_empty());
    let target_after = if any_stamping { None } else { target_after };
    if gitio::fresh_branch_head(&ctx.cwd, &target)? != target_before {
        return refuse(1, "landing target moved while planning");
    }
    Ok(Ok(Planned {
        plan: Plan {
            schema: PLAN_SCHEMA,
            shape,
            target_branch: target,
            target_before,
            target_after,
            tree,
            members: pins,
            components,
            gates: union,
            budget_rules,
        },
        states: projected_states,
        reports,
        declarations: declarations_used,
        gates: gate_declarations.into_iter().collect(),
        projected_trailers: projected_trailers_list,
        any_stamping,
        composed_obligations,
    }))
}

/// The facts a landing pins, read straight from the ledger and Git with no
/// judgement over them, so a moved one is named even where the fresh plan
/// would refuse for it.
pub(super) fn observe(
    ctx: &Ctx,
    store: &Store,
    members: &[String],
    target: &str,
) -> Result<serde_json::Value> {
    gitio::forget_mutable_answers();
    let states = store.readable_states()?;
    let mut observed = serde_json::Map::new();
    observed.insert(
        "target_before".into(),
        serde_json::json!(gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, target)).ok()),
    );
    for id in members {
        let Some(state) = states.get(id) else {
            observed.insert(id.clone(), serde_json::Value::Null);
            continue;
        };
        let patchset = state.latest_patchset();
        let branch_head = gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, &state.branch)).ok();
        let mut findings =
            crate::status::open_blocking_finding_ids(Some(&ctx.cwd), state, branch_head.as_deref());
        findings.sort();
        observed.insert(
            id.clone(),
            serde_json::json!({
                "lifecycle": state.closure.as_ref().map(|closure| format!("{:?}", closure.outcome)),
                "pending_landing": state.pending_landing,
                "patchset_id": patchset.map(|patchset| &patchset.id),
                "base": patchset.map(|patchset| &patchset.base),
                "head": patchset.map(|patchset| &patchset.head),
                "branch_head": gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, &state.branch)).ok(),
                "brief_digest": brief_digest(state),
                "verdicts": state.verdicts.iter().map(|verdict| &verdict.event_id).collect::<Vec<_>>(),
                "external_verdicts": state
                    .external_verdicts
                    .iter()
                    .map(|verdict| &verdict.event_id)
                    .collect::<Vec<_>>(),
                "holds": state.holds.keys().collect::<Vec<_>>(),
                "blocking_findings": findings,
                "debt": state.debt.as_ref().map(|debt| &debt.event_id),
                "lands_with": state.lands_with,
                "cross_repo_lands_with": state.cross_repo_lands_with,
                "blocked_by": state.blocked_by,
                "iterating": state.iterating,
            }),
        );
    }
    Ok(serde_json::Value::Object(observed))
}

/// The first observed fact that differs between two readings.
pub(super) fn moved_observation(
    pinned: &serde_json::Value,
    fresh: &serde_json::Value,
) -> Option<String> {
    if pinned["target_before"] != fresh["target_before"] {
        return Some("target_before".into());
    }
    let members = pinned.as_object()?;
    for (id, old) in members.iter().filter(|(key, _)| *key != "target_before") {
        let new = &fresh[id.as_str()];
        let (Some(old_fields), Some(new_fields)) = (old.as_object(), new.as_object()) else {
            if old != new {
                return Some(id.clone());
            }
            continue;
        };
        for (key, value) in old_fields {
            // Its own attempt holds a member once prepared.
            if key == "pending_landing" {
                continue;
            }
            if new_fields.get(key) != Some(value) {
                return Some(format!("{id}.{key}"));
            }
        }
    }
    None
}

/// The first field where two readings of a plan differ, named by member.
pub(super) fn moved_field(pinned: &Plan, fresh: &Plan) -> Result<Option<String>> {
    let pinned = serde_json::to_value(pinned)?;
    let fresh = serde_json::to_value(fresh)?;
    for key in [
        "target_branch",
        "target_before",
        "target_after",
        "tree",
        "components",
        "gates",
        "budget_rules",
    ] {
        if pinned[key] != fresh[key] {
            return Ok(Some(key.to_string()));
        }
    }
    let (Some(old), Some(new)) = (pinned["members"].as_array(), fresh["members"].as_array()) else {
        return Ok(Some("members".into()));
    };
    if old.len() != new.len() {
        return Ok(Some("members".into()));
    }
    for (old, new) in old.iter().zip(new) {
        let (Some(old_fields), Some(new_fields)) = (old.as_object(), new.as_object()) else {
            continue;
        };
        let mut keys: Vec<&String> = old_fields.keys().chain(new_fields.keys()).collect();
        keys.sort();
        keys.dedup();
        for key in keys {
            if old_fields.get(key) != new_fields.get(key) {
                return Ok(Some(format!(
                    "{}.{key}",
                    old["change_id"].as_str().unwrap_or("member")
                )));
            }
        }
    }
    Ok(None)
}

pub(super) fn print_plan(plan: &Plan, json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(plan)?);
        return Ok(());
    }
    match (&plan.target_after, &plan.tree) {
        (Some(after), Some(tree)) => println!(
            "land onto {} at {} -> {} (tree {})",
            plan.target_branch,
            crate::render::short_sha(&plan.target_before),
            crate::render::short_sha(after),
            crate::render::short_sha(tree)
        ),
        (None, Some(tree)) => println!(
            "land onto {} at {} (tree {}, auto-stamping contribution trailers)",
            plan.target_branch,
            crate::render::short_sha(&plan.target_before),
            crate::render::short_sha(tree)
        ),
        _ => println!(
            "land onto {} at {}, composed by replaying the members marked replayed",
            plan.target_branch,
            crate::render::short_sha(&plan.target_before),
        ),
    }
    for (index, member) in plan.members.iter().enumerate() {
        let basis = match (&member.approval, &member.planned_debt) {
            (_, Some(debt)) => format!("debt {} would be declared", debt.kind.as_str()),
            (_, None) if member.replayed_approval.is_some() => {
                format!(
                    "verdict {} if the replay is identical",
                    member.replayed_approval.as_deref().unwrap()
                )
            }
            (approval, None) => approval
                .verdict_event_id
                .as_deref()
                .map(|id| format!("verdict {id}"))
                .or_else(|| {
                    approval
                        .external_verdict_event_id
                        .as_deref()
                        .map(|id| format!("external verdict {id}"))
                })
                .or_else(|| {
                    approval
                        .debt_event_id
                        .as_deref()
                        .map(|id| format!("debt {id}"))
                })
                .unwrap_or_else(|| "no approval".into()),
        };
        println!(
            "  {}. {} ({}) {} {}..{}{}: {basis}",
            index + 1,
            member.slug,
            member.change_id,
            member.patchset_id,
            crate::render::short_sha(&member.base),
            crate::render::short_sha(&member.head),
            if member.replayed { ", replayed" } else { "" },
        );
        if !member.auto_trailers.is_empty() {
            println!("     auto-trailers: {}", member.auto_trailers.join("; "));
        }
    }
    for component in &plan.components {
        println!("  lands together: {}", component.join(", "));
    }
    for (name, gate) in &plan.gates {
        println!(
            "  gate {name} (binds {}): required by {}",
            gate.binds,
            gate.required_by.join(", ")
        );
    }
    Ok(())
}
