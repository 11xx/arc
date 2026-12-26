use super::*;

pub(super) fn landing_pins(plan: &Plan) -> Vec<crate::model::LandingPin> {
    plan.members
        .iter()
        .map(|member| crate::model::LandingPin {
            change_id: member.change_id.clone(),
            patchset_id: member.patchset_id.clone(),
            base: member.base.clone(),
            head: member.head.clone(),
            brief_digest: member.brief_digest.clone(),
        })
        .collect()
}

/// A must-land-together component, or a member that lands alone, as a
/// split moves it: whole, its members in landing order.
pub(super) type Node = Vec<String>;

/// The plan's members contracted into must-land-together nodes, ordered so
/// every prerequisite inside the landing comes before its dependent, ties in
/// landing order. `Err` holds the nodes a prerequisite cycle runs through:
/// no part of such a landing can land before another.
pub(super) fn contracted(plan: &Plan) -> std::result::Result<Vec<Node>, Vec<Node>> {
    let order: Vec<&String> = plan.members.iter().map(|m| &m.change_id).collect();
    let mut nodes: Vec<Node> = Vec::new();
    for id in &order {
        if nodes.iter().any(|node| node.contains(id)) {
            continue;
        }
        let component = plan
            .components
            .iter()
            .find(|component| component.contains(id));
        nodes.push(
            order
                .iter()
                .filter(|other| {
                    *other == id || component.is_some_and(|component| component.contains(other))
                })
                .map(|other| (*other).clone())
                .collect(),
        );
    }
    let node_of = |id: &str| nodes.iter().position(|node| node.iter().any(|m| m == id));
    let mut needs = vec![std::collections::BTreeSet::new(); nodes.len()];
    for member in &plan.members {
        let Some(dependent) = node_of(&member.change_id) else {
            continue;
        };
        for prerequisite in &member.prerequisites {
            if let Some(first) =
                node_of(&prerequisite.change_id).filter(|first| *first != dependent)
            {
                needs[dependent].insert(first);
            }
        }
    }
    let mut placed: Vec<usize> = Vec::new();
    while placed.len() < nodes.len() {
        let next = (0..nodes.len()).find(|index| {
            !placed.contains(index) && needs[*index].iter().all(|need| placed.contains(need))
        });
        match next {
            Some(next) => placed.push(next),
            None => {
                return Err((0..nodes.len())
                    .filter(|index| !placed.contains(index))
                    .map(|index| nodes[index].clone())
                    .collect())
            }
        }
    }
    Ok(placed
        .into_iter()
        .map(|index| nodes[index].clone())
        .collect())
}

/// One line of a split's report.
pub(super) struct SplitRow {
    attempt: Option<String>,
    parent: Option<String>,
    members: Vec<String>,
    outcome: String,
}

pub(super) struct SplitRun {
    used: u32,
    rows: Vec<SplitRow>,
}

/// Split a landing whose gates failed: a prefix child and a suffix child
/// of its contracted dependency order, each a new attempt naming its
/// parent, the suffix only once the prefix landed, and a failed child split
/// again while `--max-attempts` allows. The failed parent closes nothing.
pub(super) fn split(
    ctx: &Ctx,
    store: &Store,
    args: &LandArgs,
    first: Attempted,
    code: i32,
) -> Result<i32> {
    let plan = first.plan.context("an attempt that gated has a plan")?;
    let parent = first.attempt.context("an attempt that gated has an id")?;
    let nodes = match contracted(&plan) {
        Ok(nodes) => nodes,
        Err(cycle) => {
            eprintln!(
                "landing {parent} is unsplittable: its must-land-together components and \
                 prerequisites form a cycle through {}, so no part of it can land before \
                 another",
                cycle
                    .iter()
                    .map(|node| node.join("+"))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            return Ok(code);
        }
    };
    if nodes.len() < 2 {
        eprintln!(
            "landing {parent} is one must-land-together component; there is nothing to split"
        );
        return Ok(code);
    }
    let budget = 2 * nodes.len() - 1;
    if args.max_attempts <= 1 {
        eprintln!(
            "split: `--max-attempts N` retries halves of its {} components in dependency \
             order, each half on what landed before it; finding every failing component \
             takes at most {budget} attempts",
            nodes.len()
        );
        return Ok(code);
    }
    let mut run = SplitRun {
        used: 1,
        rows: vec![SplitRow {
            attempt: Some(parent.clone()),
            parent: None,
            members: nodes.concat(),
            outcome: "a gate failed; split".into(),
        }],
    };
    let landed = split_nodes(ctx, store, args, &nodes, &parent, &mut run)?;
    println!(
        "landing attempts ({} of at most {}):",
        run.used, args.max_attempts
    );
    for row in &run.rows {
        println!(
            "  {}{}: {}: {}",
            row.attempt.as_deref().unwrap_or("(none)"),
            row.parent
                .as_deref()
                .map(|parent| format!(" from {parent}"))
                .unwrap_or_default(),
            row.members.join(" "),
            row.outcome
        );
    }
    Ok(if landed { 0 } else { code })
}

/// Land `nodes` as a prefix child and then a suffix child of `parent`.
/// Whether every member of `nodes` landed.
pub(super) fn split_nodes(
    ctx: &Ctx,
    store: &Store,
    args: &LandArgs,
    nodes: &[Node],
    parent: &str,
    run: &mut SplitRun,
) -> Result<bool> {
    let (prefix, suffix) = nodes.split_at(nodes.len().div_ceil(2));
    if !split_child(ctx, store, args, prefix, parent, run)? {
        if !suffix.is_empty() {
            run.rows.push(SplitRow {
                attempt: None,
                parent: Some(parent.to_string()),
                members: suffix.concat(),
                outcome: "blocked: the prefix before it did not land".into(),
            });
        }
        return Ok(false);
    }
    if suffix.is_empty() {
        return Ok(true);
    }
    split_child(ctx, store, args, suffix, parent, run)
}

/// One child attempt of a split, split again when its gates fail and the
/// budget allows. Whether every member of `nodes` landed.
pub(super) fn split_child(
    ctx: &Ctx,
    store: &Store,
    args: &LandArgs,
    nodes: &[Node],
    parent: &str,
    run: &mut SplitRun,
) -> Result<bool> {
    let members = nodes.concat();
    if run.used >= args.max_attempts {
        run.rows.push(SplitRow {
            attempt: None,
            parent: Some(parent.to_string()),
            members,
            outcome: format!(
                "not attempted: --max-attempts {} is spent",
                args.max_attempts
            ),
        });
        return Ok(false);
    }
    run.used += 1;
    let mut attempted = Attempted::default();
    let code = run_attempt(ctx, store, args, &members, Some(parent), &mut attempted)?;
    let landed = code == 0;
    run.rows.push(SplitRow {
        attempt: attempted.attempt.clone(),
        parent: Some(parent.to_string()),
        members,
        outcome: if landed {
            "landed".into()
        } else if attempted.gate_failed && nodes.len() > 1 {
            "a gate failed; split".into()
        } else if attempted.gate_failed {
            "a gate failed".into()
        } else {
            format!("refused (exit {code})")
        },
    });
    if landed {
        return Ok(true);
    }
    match (&attempted.attempt, attempted.gate_failed && nodes.len() > 1) {
        (Some(attempt), true) => split_nodes(ctx, store, args, nodes, attempt, run),
        _ => Ok(false),
    }
}

/// What one attempt did, beside its exit code.
#[derive(Default)]
pub(super) struct Attempted {
    attempt: Option<String>,
    /// A required gate failed: the one outcome splitting answers.
    pub(super) gate_failed: bool,
    plan: Option<Plan>,
}

/// One attempt at landing `changes`, from plan to completion. A split
/// child names the attempt it was split from.
pub(super) fn run_attempt(
    ctx: &Ctx,
    store: &Store,
    args: &LandArgs,
    changes: &[String],
    parent: Option<&str>,
    report: &mut Attempted,
) -> Result<i32> {
    let started_at = chrono::Utc::now();
    let mut stage_recorder = crate::verification_timing::LandingStageRecorder::new();
    let planned = match plan(
        ctx,
        store,
        changes,
        args.target.as_deref(),
        args.debt.as_deref(),
        None,
        args.no_trailers,
    )? {
        Ok(planned) => planned,
        Err(refusal) => {
            eprintln!("Cannot land: {}", refusal.message);
            return Ok(refusal.code);
        }
    };
    report.plan = Some(planned.plan.clone());
    let mut pinned = planned.plan;
    let gate_declarations = planned.gates;
    let projected_trailers = planned.projected_trailers;
    let any_stamping = planned.any_stamping;
    let composed_obligations = planned.composed_obligations;
    let member_ids: Vec<String> = pinned
        .members
        .iter()
        .map(|member| member.change_id.clone())
        .collect();
    let observed = observe(ctx, store, &member_ids, &pinned.target_branch)?;

    // Intent, durable before anything moves.
    let attempt = crate::ids::new_identifier();
    report.attempt = Some(attempt.clone());
    let pins = landing_pins(&pinned);
    let mut intent = landing::Intent {
        schema: landing::INTENT_SCHEMA.into(),
        attempt: attempt.clone(),
        phase: landing::Phase::Prepared,
        target_branch: pinned.target_branch.clone(),
        target_before: pinned.target_before.clone(),
        target_after: pinned.target_after.clone(),
        members: pins.clone(),
        composed: Vec::new(),
        parent: parent.map(str::to_string),
        completion: None,
    };
    store.write_landing_intent(&intent)?;
    {
        let _repository_events = stage_recorder.time_lock(|| store.lock_repository_events())?;
        let mut prepared = ctx.event(
            store,
            Store::REPOSITORY_SCOPE,
            Payload::LandingPrepared {
                attempt: attempt.clone(),
                target_branch: pinned.target_branch.clone(),
                target_before: pinned.target_before.clone(),
                members: pins,
                parent: parent.map(str::to_string),
            },
        )?;
        store.append_local_repository_event(&mut prepared)?;
    }
    println!("landing: {attempt}");
    crash_point("prepared");

    let top = pinned
        .members
        .last()
        .context("a plan has members")?
        .change_id
        .clone();
    // A composed attempt replays first, and an attempt with auto-trailers
    // stamps each layer bottom-to-top first: the head it gates is the one it
    // installs. A stack whose members carry distinct per-member trailer
    // obligations also gates per distinct `(gate, declaration_identity)` at
    // the top head so one member's combined receipt never authorizes another.
    let needs_compose = pinned.shape == Shape::Composed || any_stamping;
    let has_distinct_obligations = composed_obligations.len() != gate_declarations.len();
    let mut verification_collector =
        crate::verification_timing::VerificationStageCollector::new(stage_recorder.origin_ns());
    let composed_evidence = if needs_compose || has_distinct_obligations {
        if needs_compose {
            match compose(ctx, store, &mut pinned, &mut intent, &projected_trailers) {
                Ok(Ok(())) => {}
                Ok(Err(refusal)) => {
                    abandon(ctx, store, &attempt, &refusal.message)?;
                    eprintln!("Cannot land: {}; nothing closed", refusal.message);
                    return Ok(refusal.code);
                }
                Err(error) => {
                    abandon(
                        ctx,
                        store,
                        &attempt,
                        &format!("composition failed: {error:#}"),
                    )?;
                    return Err(error);
                }
            }
            crash_point("composed");
        }
        // The gates every member requires run at the landing head, once per
        // distinct `(gate, gate_trailers)` obligation, in a checkout the
        // attempt owns, with no ledger or change lock held.
        verification_collector.begin();
        let gated = gate_composed(
            ctx,
            store,
            &pinned,
            &composed_obligations,
            &top,
            &attempt,
            &mut verification_collector,
        );
        verification_collector.end();
        match gated {
            Ok((0, evidence)) => Some(evidence),
            Ok((_, evidence)) => {
                if let Some(BudgetRefusal::Observed(reason)) = budget_refusal(
                    &pinned,
                    &store.state(&top)?,
                    &SelectedEvidence::Composed(evidence),
                ) {
                    abandon(ctx, store, &attempt, &reason)?;
                    eprintln!("Cannot land: {reason}; nothing closed");
                    return Ok(crate::blockers::Blocker::GatesNotGreen.exit_code());
                }
                report.gate_failed = true;
                let head_label = if needs_compose { "composed" } else { "top" };
                abandon(
                    ctx,
                    store,
                    &attempt,
                    &format!("a required gate failed at the {head_label} head"),
                )?;
                eprintln!(
                    "Cannot land: a required gate failed at the {head_label} head; nothing closed"
                );
                return Ok(crate::blockers::Blocker::GatesNotGreen.exit_code());
            }
            Err(error) => {
                abandon(
                    ctx,
                    store,
                    &attempt,
                    &format!("gates did not run: {error:#}"),
                )?;
                return Err(error);
            }
        }
    } else {
        // One gate run at the top head, with no ledger or change lock held:
        // a gate command may itself run arc.
        verification_collector.begin();
        let gated = super::super::gatekeeping::verify_landing_stack(
            ctx,
            &top,
            super::super::gatekeeping::VerifyArgs {
                event: Some(crate::model::GateEvent::Integration),
                all: true,
                parallel: false,
                rerun: false,
                gate: None,
                command: None,
                probe: None,
                brief_version: None,
                probe_phase: None,
                attest: false,
                after_integration: false,
                result: None,
                tested_revision: None,
                execution_host: None,
                runner: None,
                environment: None,
                note: None,
                waive_dirty: None,
                falsified_by: None,
                predicted: None,
                against: None,
                dry_run: false,
                json: false,
                bypass: None,
                landing: Some(attempt.clone()),
            },
            &pinned.target_branch,
            &gate_declarations,
            &mut verification_collector,
        );
        verification_collector.end();
        let gate_code = match gated {
            Ok(code) => code,
            Err(error) => {
                abandon(
                    ctx,
                    store,
                    &attempt,
                    &format!("gates did not run: {error:#}"),
                )?;
                return Err(error);
            }
        };
        if gate_code != 0 {
            let mut state = store.state(&top)?;
            state.target_branch = pinned.target_branch.clone();
            let top_report = ctx.report_for_integration(
                store,
                &state,
                &pinned.target_branch,
                crate::integration::Shape::FfOnly,
            )?;
            if let Some(BudgetRefusal::Observed(reason)) = budget_refusal(
                &pinned,
                &state,
                &SelectedEvidence::Stack(reported_evidence(&top_report)),
            ) {
                abandon(ctx, store, &attempt, &reason)?;
                eprintln!("Cannot land: {reason}; nothing closed");
                return Ok(crate::blockers::Blocker::GatesNotGreen.exit_code());
            }
            report.gate_failed = true;
            abandon(
                ctx,
                store,
                &attempt,
                "a required gate failed at the top head",
            )?;
            eprintln!("Cannot land: a required gate failed at the top head; nothing closed");
            return Ok(crate::blockers::Blocker::GatesNotGreen.exit_code());
        }
        None
    };
    stage_recorder.set_verification(verification_collector.finish_verification());
    stage_recorder.extend_hook_intervals(verification_collector.hook_intervals());
    crash_point("gated");
    #[cfg(debug_assertions)]
    crate::import_authorization::test_rendezvous("landing-gated")?;
    super::super::pause_until_released("ARC_LAND_PAUSE")?;

    commit(
        ctx,
        store,
        args,
        pinned,
        &observed,
        intent,
        started_at,
        composed_evidence,
        stage_recorder,
    )
}

/// Replay every member the plan marks replayed, in landing order, onto the
/// head the members before it left, and pin the result. Each member's
/// original commits and the commits they landed as are recorded in the
/// intent alone, so nothing outside the attempt resolves a trial commit. A
/// conflict stops the attempt, naming the member and the rebase that gives
/// it a reviewable patchset on the target.
pub(super) fn compose(
    ctx: &Ctx,
    store: &Store,
    plan: &mut Plan,
    intent: &mut landing::Intent,
    projected_trailers: &[BTreeMap<String, Vec<String>>],
) -> Result<std::result::Result<(), Refusal>> {
    let sign = gitio::commit_gpgsign(&ctx.cwd)?.then_some(None);
    let mut composed = Vec::new();
    let tip = match calculate(
        &ctx.cwd,
        plan,
        projected_trailers,
        sign,
        &mut composed,
        None,
    )? {
        Ok(tip) => tip,
        Err(refusal) => return Ok(Err(refusal)),
    };
    gitio::update_ref(&ctx.cwd, &landing::pin_ref(&intent.attempt), &tip)?;
    plan.tree = Some(gitio::commit_tree(&ctx.cwd, &tip)?);
    plan.target_after = Some(tip.clone());
    intent.target_after = Some(tip.clone());
    intent.composed = composed;
    store.write_landing_intent(intent)?;
    println!("composed: {tip}");
    Ok(Ok(()))
}

/// Compute the ordered parent chain. Only the installing caller pins it.
pub(super) fn calculate(
    cwd: &Path,
    plan: &Plan,
    projected_trailers: &[BTreeMap<String, Vec<String>>],
    sign: Option<Option<&str>>,
    composed: &mut Vec<landing::ComposedMember>,
    mut inspect: Option<&mut Vec<preview::Layer>>,
) -> Result<std::result::Result<String, Refusal>> {
    let empty_trailers = BTreeMap::new();
    let mut tip = plan.target_before.clone();
    for (index, member) in plan.members.iter().enumerate() {
        let member_trailers = projected_trailers.get(index).unwrap_or(&empty_trailers);
        let (landed, commits) = if member.replayed {
            let replayed_tip = match gitio::replay_range(cwd, &member.base, &member.head, &tip)? {
                gitio::RangeReplay::Replayed { tip } => tip,
                gitio::RangeReplay::Conflict { detail } => {
                    return refuse(
                        crate::blockers::Blocker::NeedsRebase.exit_code(),
                        format!(
                            "{} conflicts when replayed onto {}{}; give it a patchset on \
                             the target with `arc rebase {}`, have it reviewed, and land again",
                            member.change_id,
                            crate::render::short_sha(&tip),
                            if detail.is_empty() {
                                String::new()
                            } else {
                                format!(" ({})", detail.lines().next().unwrap_or_default())
                            },
                            member.change_id
                        ),
                    );
                }
            };
            let original = gitio::git(
                cwd,
                &[
                    "rev-list",
                    "--topo-order",
                    "--reverse",
                    &member.head,
                    &format!("^{}", member.base),
                ],
            )?;
            let replayed = gitio::git(
                cwd,
                &[
                    "rev-list",
                    "--topo-order",
                    "--reverse",
                    &replayed_tip,
                    &format!("^{tip}"),
                ],
            )?;
            let original: Vec<&str> = original.lines().collect();
            let replayed: Vec<&str> = replayed.lines().collect();
            if original.len() != replayed.len() {
                return refuse(
                    crate::blockers::Blocker::NeedsRebase.exit_code(),
                    format!(
                        "{} replayed onto {} as {} commits from {}; give it a patchset on the \
                         target with `arc rebase {}`",
                        member.change_id,
                        crate::render::short_sha(&tip),
                        replayed.len(),
                        original.len(),
                        member.change_id
                    ),
                );
            }
            let replayed_trailers: BTreeMap<String, Vec<String>> = original
                .iter()
                .zip(&replayed)
                .filter_map(|(orig, repl)| {
                    member_trailers
                        .get(*orig)
                        .filter(|lines| !lines.is_empty())
                        .map(|lines| ((*repl).to_string(), lines.clone()))
                })
                .collect();
            if replayed_trailers.is_empty() {
                let pairs = original
                    .iter()
                    .zip(&replayed)
                    .map(|(from, to)| (from.to_string(), to.to_string()))
                    .collect();
                (replayed_tip, pairs)
            } else {
                let (stamped_tip, stamped_pairs) = super::super::rewrite::stamp_commit_range(
                    cwd,
                    &tip,
                    &replayed_tip,
                    &tip,
                    &replayed_trailers,
                    sign,
                )?;
                let by_replayed: BTreeMap<&str, &str> = stamped_pairs
                    .iter()
                    .map(|(from, to)| (from.as_str(), to.as_str()))
                    .collect();
                let pairs = original
                    .iter()
                    .zip(&replayed)
                    .map(|(from, mid)| {
                        let to = by_replayed.get(mid).copied().unwrap_or(mid);
                        (from.to_string(), to.to_string())
                    })
                    .collect();
                (stamped_tip, pairs)
            }
        } else {
            super::super::rewrite::stamp_commit_range(
                cwd,
                &member.base,
                &member.head,
                &tip,
                member_trailers,
                sign,
            )?
        };
        let requires_identity = member.replayed_approval.is_some() && member.planned_debt.is_none();
        let identical = if requires_identity || inspect.is_some() {
            gitio::identical_change_diff(cwd, &member.base, &member.head, &tip, &landed)?
        } else {
            false
        };
        if let Some(layers) = inspect.as_deref_mut() {
            layers.push(preview::Layer::read(cwd, member, &tip, &landed, identical)?);
        }
        if requires_identity && !identical {
            let detail = replay_difference(cwd, &member.base, &member.head, &tip, &landed)
                .unwrap_or_default();
            return refuse(
                crate::blockers::Blocker::NoValidApproval.exit_code(),
                format!("{}'s composed replay differs from its reviewed edit (replayed-unread){detail}; land with --debt <why> or record and review a rebased patchset", member.change_id),
            );
        }
        composed.push(landing::ComposedMember {
            change_id: member.change_id.clone(),
            parent: tip.clone(),
            tip: landed.clone(),
            commits,
        });
        tip = landed;
    }
    Ok(Ok(tip))
}

/// Diagnostic only. A failed explanation cannot change a refusal or its exit code.
fn replay_difference(
    cwd: &Path,
    base: &str,
    head: &str,
    parent: &str,
    landed: &str,
) -> Result<String> {
    let original = gitio::raw_tree_diff_between(cwd, base, head)?;
    let replay = gitio::raw_tree_diff_between(cwd, parent, landed)?;
    let mut paths = BTreeMap::new();
    for entry in &original {
        paths.insert(&entry.path, (Some(entry), None));
    }
    for entry in &replay {
        paths.entry(&entry.path).or_default().1 = Some(entry);
    }
    paths.retain(|_, (before, after)| before != after);
    if paths.is_empty() {
        return Ok(String::new());
    }
    let mut shown = Vec::new();
    for (path, entries) in paths.iter().take(3) {
        let mut label = format!("\"{}\"", path.escape_ascii());
        if let (Some(before), Some(after)) = entries {
            if before.old_mode == after.old_mode
                && before.new_mode == after.new_mode
                && edited_lines(cwd, before)
                    .is_some_and(|lines| Some(lines) == edited_lines(cwd, after))
            {
                label.push_str(" (edit moved or its context changed)");
            }
        }
        shown.push(label);
    }
    let mut detail = format!(" on {}", shown.join(", "));
    if paths.len() > shown.len() {
        detail.push_str(&format!(" and {} more", paths.len() - shown.len()));
    }
    Ok(detail)
}

/// Keep the signed lines and missing-newline markers, ignoring hunk positions
/// and headings. Binary diffs and changes without text hunks give no proof.
fn edited_lines(cwd: &Path, entry: &gitio::RawTreeDiffEntry) -> Option<Vec<u8>> {
    if !entry.old_mode.starts_with("100") || !entry.new_mode.starts_with("100") {
        return None;
    }
    let diff = gitio::diff_blobs_u0(cwd, &entry.old_oid, &entry.new_oid).ok()?;
    let lines: Vec<u8> = diff
        .split_inclusive(|b| *b == b'\n')
        .skip_while(|line| !line.starts_with(b"@@ "))
        .filter(|line| !line.starts_with(b"@@ "))
        .flatten()
        .copied()
        .collect();
    (!lines.is_empty()).then_some(lines)
}

/// An attempt owns its gate checkout. Drop releases a leased slot or
/// removes a disposable worktree.
pub(super) enum GateCheckout {
    Slot(crate::slots::HeldSlot, std::path::PathBuf),
    Scratch(super::super::gatekeeping::ScratchWorktree),
}

impl GateCheckout {
    fn path(&self) -> &std::path::Path {
        match self {
            GateCheckout::Slot(held, _) => &held.path,
            GateCheckout::Scratch(scratch) => &scratch.path,
        }
    }
}

impl Drop for GateCheckout {
    fn drop(&mut self) {
        if let GateCheckout::Slot(held, cwd) = self {
            match crate::slots::release_held(held, cwd) {
                Ok(None) => {}
                Ok(Some(kept)) => eprintln!("warning: {kept}"),
                Err(error) => eprintln!(
                    "warning: {} keeps its lease ({error:#}); once resolved, run `arc slots \
                     release {} --token {}`",
                    held.name, held.name, held.token
                ),
            }
        }
    }
}

pub(super) fn gate_checkout(
    ctx: &Ctx,
    store: &Store,
    attempt: &str,
    commit: &str,
) -> Result<GateCheckout> {
    let toplevel = gitio::toplevel(&ctx.cwd)?;
    if let Some(declaration) = crate::warm_worktree::slot_declaration(&toplevel, true)? {
        let pool = crate::slots::Pool::declared(&ctx.cwd, &declaration)?;
        let branch = format!("landing/{attempt}");
        let leased = match crate::slots::lease(
            &ctx.cwd,
            pool,
            &declaration,
            &crate::slots::LeaseRequest {
                wait_for_warm: false,
                change_id: Some(attempt),
                branch: Some(&branch),
                target: commit,
                actor: Some(&ctx.actor),
                session: ctx.session.as_deref(),
            },
        ) {
            Ok(leased) => leased,
            Err(error) if error.is::<crate::slots::Exhausted>() => {
                return scratch_checkout(ctx, attempt, commit, true);
            }
            Err(error) => return Err(error),
        };
        let path = crate::config::resolved(&leased.path);
        let states = store.readable_states()?;
        let open_change = states
            .values()
            .filter(|state| state.closure.is_none())
            .find(|state| {
                state.worktree.as_deref().is_some_and(|worktree| {
                    crate::config::resolved(std::path::Path::new(worktree)) == path
                })
            })
            .map(|state| state.change_id.clone());
        let held = leased.hold_detached(&ctx.cwd, &declaration, commit, open_change.as_deref())?;
        println!("slot: {} at {}", held.name, held.path.display());
        return Ok(GateCheckout::Slot(held, ctx.cwd.clone()));
    }
    scratch_checkout(ctx, attempt, commit, false)
}

fn scratch_checkout(
    ctx: &Ctx,
    attempt: &str,
    commit: &str,
    exhausted: bool,
) -> Result<GateCheckout> {
    let path = super::super::lifecycle::worktree_path_for(&ctx.cwd, &format!("landing-{attempt}"))?;
    if exhausted {
        println!(
            "no free slot. Gates run in a disposable worktree that builds cold at {}",
            path.display()
        );
    }
    Ok(GateCheckout::Scratch(
        super::super::gatekeeping::ScratchWorktree::create_for_landing(
            &ctx.cwd, path, commit, attempt,
        )?,
    ))
}

/// Run the gates every member requires, once per distinct obligation, at the
/// composed head, recorded on the top member.
pub(super) fn gate_composed(
    ctx: &Ctx,
    store: &Store,
    plan: &Plan,
    gates: &[(String, crate::gates::Gate)],
    top: &str,
    attempt: &str,
    collector: &mut crate::verification_timing::VerificationStageCollector,
) -> Result<(i32, super::super::gatekeeping::LandingEvidence)> {
    let commit = plan.after().to_string();
    let tree = plan.installed_tree().to_string();
    let confinement = crate::confinement::at(&ctx.cwd, &plan.target_before)?;
    let _confinement = crate::confinement::Scope::new(&confinement);
    let checkout_start = crate::verification_timing::monotonic_ns();
    let checkout = gate_checkout(ctx, store, attempt, &commit)?;
    let checkout_end = crate::verification_timing::monotonic_ns();
    let preparation_ms = match &checkout {
        GateCheckout::Scratch(scratch) => {
            if let Some((start, end)) = scratch.hook_interval {
                collector.record_hook(Some(start), Some(end));
            }
            if let Some((start, end)) = scratch.preparation_interval {
                collector.record_prepare(Some(start), Some(end));
            }
            scratch.preparation_ms
        }
        GateCheckout::Slot(_, _) => {
            collector.record_prepare(checkout_start, checkout_end);
            0
        }
    };
    super::super::gatekeeping::verify_landing_head(
        ctx,
        store,
        super::super::gatekeeping::LandingGateRun {
            change_id: top,
            gates,
            commit: &commit,
            tree: &tree,
            checkout: checkout.path(),
            attempt,
            preparation_ms,
        },
        collector,
    )
}
