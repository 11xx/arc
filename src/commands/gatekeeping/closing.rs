use super::*;
use crate::operation_println as println;

pub fn hold(ctx: &Ctx, reference: &str, reason: String) -> Result<()> {
    let store = ctx.store()?;
    let (change_id, _transition, st) = locked_state(&store, reference)?;
    let payload = Payload::HoldSet { reason };
    ensure_append_allowed(&st, &payload)?;
    let mut ev = ctx.event(&store, &change_id, payload)?;
    store.append_local_event(&mut ev)?;
    // The event ID is how this hold is released, so printing it is what makes
    // an independent hold usable rather than merely recorded.
    println!("hold {} set on {change_id}", ev.event_id);
    Ok(())
}

/// Release one hold by the event that set it. Naming the hold is what lets two
/// collaborators hold the same change without either lifting the other's.
pub fn release_hold(
    ctx: &Ctx,
    reference: &str,
    hold_event_id: &str,
    reason: Option<String>,
) -> Result<()> {
    let store = ctx.store()?;
    let (change_id, _transition, st) = locked_state(&store, reference)?;
    if st.holds.is_empty() {
        bail!("no active hold on {change_id}");
    }
    let held = resolve_hold(&st, hold_event_id, &change_id)?;
    let mut ev = ctx.event(
        &store,
        &change_id,
        Payload::HoldReleased {
            hold_event_id: Some(held.clone()),
            reason,
        },
    )?;
    store.append_local_event(&mut ev)?;
    println!("hold {held} released on {change_id}");
    let left = st.holds.len() - 1;
    if left > 0 {
        println!("{left} other hold(s) still active");
    }
    Ok(())
}

/// Resolve a hold reference to an exact active hold event, accepting a unique
/// prefix the way every other event reference in the CLI does.
pub(super) fn resolve_hold(
    state: &ChangeState,
    reference: &str,
    change_id: &str,
) -> Result<String> {
    // An unset shell variable expands to the empty string, which every ID is
    // a prefix of. Releasing a hold by accident is exactly what the identity
    // exists to prevent.
    if reference.is_empty() {
        bail!("name the hold to release; an empty reference matches every hold");
    }
    let matches: Vec<&String> = state
        .holds
        .keys()
        .filter(|id| id.starts_with(reference))
        .collect();
    match matches.as_slice() {
        [one] => Ok((*one).clone()),
        [] => bail!(
            "{reference} is not an active hold on {change_id}; active: {}",
            state.holds.keys().cloned().collect::<Vec<_>>().join(", ")
        ),
        many => bail!(
            "{reference} matches {} active holds on {change_id}; name one exactly",
            many.len()
        ),
    }
}

/// How a change is being closed, as the CLI expresses it. One struct rather
/// than eight positional arguments, because the outcomes are mutually
/// exclusive and a call site should show which one it chose.
pub struct CloseArgs {
    pub assert_integrated: Option<String>,
    pub patchset: Option<String>,
    pub into: Option<String>,
    pub target_before: Option<String>,
    pub correspondence: Option<std::path::PathBuf>,
    pub derive_correspondence: bool,
    pub abandoned: bool,
    pub superseded_by: Option<String>,
    pub external_reference: Option<String>,
    pub cleanup: bool,
}

pub fn close(ctx: &Ctx, reference: &str, args: CloseArgs) -> Result<()> {
    let CloseArgs {
        assert_integrated,
        patchset,
        into,
        target_before,
        correspondence,
        derive_correspondence,
        abandoned,
        superseded_by,
        external_reference,
        cleanup,
    } = args;
    let store = ctx.store()?;
    let change_id = store.resolve_change(reference)?;
    // Graph before change, as every graph writer orders them: an asserted
    // integration reads the must-land-together frontier and must not race
    // a relation written beside it.
    let _graph = assert_integrated
        .is_some()
        .then(|| store.lock_graph())
        .transpose()?;
    let transition = store.lock_transition(&change_id)?;
    let st = store.state(&change_id)?;
    if st.is_closed() {
        bail!("change {change_id} is already closed");
    }
    super::super::land::refuse_pending(&st)?;
    if assert_integrated.is_some() {
        super::super::land::refuse_alone(&st, &store.readable_states()?)?;
    }
    if patchset.is_some() && assert_integrated.is_none() {
        bail!("--patchset describes an asserted integration; pass --assert-integrated <REV>");
    }
    if into.is_some() && assert_integrated.is_none() {
        bail!("--into describes an asserted integration; pass --assert-integrated <REV>");
    }
    if target_before.is_some() && assert_integrated.is_none() {
        bail!("--target-before describes an asserted integration; pass --assert-integrated <REV>");
    }
    if correspondence.is_some() && assert_integrated.is_none() {
        bail!("--correspondence describes an asserted integration; pass --assert-integrated <REV>");
    }
    if derive_correspondence && assert_integrated.is_none() {
        bail!("--derive-correspondence describes an asserted integration; pass --assert-integrated <REV>");
    }
    if correspondence.is_some() && derive_correspondence {
        bail!("--correspondence and --derive-correspondence cannot be combined");
    }
    if let Some(reference) = external_reference.as_deref() {
        if reference.trim().is_empty() || reference.contains('\n') || reference.contains('\r') {
            bail!("--external-reference must be one nonempty line");
        }
        if assert_integrated.is_none() {
            bail!("--external-reference requires --assert-integrated");
        }
    }
    let is_asserted = assert_integrated.is_some();
    let (payload, integrated_rev, derived_summary) =
        match (assert_integrated, abandoned, superseded_by) {
            (Some(rev), false, None) => {
                let rev = gitio::fresh_read(|| gitio::rev_parse(&ctx.cwd, &rev))?;
                let patchset = match patchset {
                    Some(id) => st
                        .patchsets
                        .iter()
                        .find(|patchset| patchset.id == id)
                        .with_context(|| format!("{id} is not a patchset of {change_id}"))?,
                    None => st.latest_patchset().with_context(|| {
                        format!(
                            "no patchset recorded on {change_id}, so nothing says what was \
                         integrated; record one with `arc snapshot {change_id}` first"
                        )
                    })?,
                };
                if let Some(reference) = external_reference.as_deref() {
                    let external = st
                        .latest_external_verdict_for_revision(&patchset.head)
                        .filter(|external| {
                            external.verdict == crate::model::ExternalVerdict::Approved
                                && external.reference == reference
                        })
                        .with_context(|| {
                            format!(
                                "no external approval at {} has reference {reference:?}",
                                patchset.head
                            )
                        })?;
                    let _ = external;
                }
                let target = into.unwrap_or_else(|| st.target_branch.clone());
                if !gitio::branch_exists(&ctx.cwd, &target) {
                    bail!(
                    "{target} is not a branch in this repository; an assertion names where the \
                     work actually landed"
                );
                }
                // An assertion arc did not guard still has to be about this
                // change. Without these two checks it could name any commit at
                // all, and the ledger would record an integration that never
                // happened — worse than recording nothing, because it reads as
                // authoritative. A correspondence stands in for the ancestry
                // proof, and is checked once `target_before` is known.
                if external_reference.is_none()
                    && correspondence.is_none()
                    && !derive_correspondence
                    && !gitio::is_ancestor(&ctx.cwd, &patchset.head, &rev)?
                {
                    let worker_return_hint =
                        if crate::replica::integration_refusal(&store)?.is_some() {
                            format!(
                            "; on a paired worker whose change was signed and integrated on the \
                             authority, export the closed change from the authority (`arc replica bundle export \
                             {change_id} --output <bundle> [--git-bundle <objects.bundle>]`) and \
                             import it here (`arc replica bundle import <bundle> --publisher <authority> \
                             --received-sha256 <sha256>`)"
                        )
                        } else {
                            String::new()
                        };
                    bail!(
                        "{rev} does not contain {} ({}), so it is not an integration of this \
                         change; if it landed by rebase, cherry-pick, or squash, pass \
                         --target-before <REV> with --derive-correspondence (or --correspondence \
                         <FILE>){worker_return_hint}",
                        patchset.id,
                        &patchset.head[..patchset.head.len().min(8)]
                    );
                }
                if !gitio::is_ancestor(
                    &ctx.cwd,
                    &rev,
                    &gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, &target))?,
                )? {
                    bail!("{rev} is not on {target}; nothing there integrated this change");
                }
                // A merge's first parent is the prior target when the merge itself
                // integrated the change. A fast-forward onto a merge head instead
                // makes that parent part of the change. An explicit ancestor is
                // recorded as asserted; only an absent flag permits inference.
                let parents = gitio::commit_parents(&ctx.cwd, &rev)?;
                let target_before = match (target_before, parents.len()) {
                    (Some(named), _) => {
                        let base = gitio::fresh_read(|| gitio::rev_parse(&ctx.cwd, &named))?;
                        if !gitio::is_ancestor(&ctx.cwd, &base, &rev)? {
                            bail!("--target-before {named} ({base}) is not an ancestor of {rev}");
                        }
                        Some(base)
                    }
                    (None, 2..) => parents.into_iter().next(),
                    (None, _) => None,
                };
                let (correspondence, derived_summary) =
                    match (&correspondence, derive_correspondence, &target_before) {
                        (Some(path), false, Some(before)) => (
                            crate::correspondence::check(
                                &ctx.cwd,
                                path,
                                &crate::correspondence::Subject {
                                    change_id: &change_id,
                                    patchset_id: &patchset.id,
                                    base: &patchset.base,
                                    head: &patchset.head,
                                    target_before: before,
                                    revision: &rev,
                                },
                            )?,
                            None,
                        ),
                        (None, true, Some(before)) => {
                            let derived = crate::correspondence::derive(
                                &ctx.cwd,
                                &crate::correspondence::Subject {
                                    change_id: &change_id,
                                    patchset_id: &patchset.id,
                                    base: &patchset.base,
                                    head: &patchset.head,
                                    target_before: before,
                                    revision: &rev,
                                },
                            )?;
                            let count = derived.pairs.len();
                            (derived.pairs, Some((derived.mode, count)))
                        }
                        (Some(_), _, None) => bail!("--correspondence needs --target-before"),
                        (None, true, None) => {
                            bail!("--derive-correspondence needs --target-before")
                        }
                        (Some(_), true, _) => unreachable!("checked above"),
                        (None, false, _) => (Vec::new(), None),
                    };
                (
                    Payload::IntegrationAsserted {
                        integrated_commit: rev.clone(),
                        source_patchset_id: patchset.id.clone(),
                        source_head: patchset.head.clone(),
                        target_branch: target,
                        target_before,
                        external_reference: external_reference.clone(),
                        correspondence,
                    },
                    Some(rev),
                    derived_summary,
                )
            }
            (None, true, None) => (
                Payload::ChangeClosed {
                    outcome: Closure::Abandoned,
                    integrated_commit: None,
                    superseded_by: None,
                },
                None,
                None,
            ),
            (None, _, Some(other)) => {
                let other_id = store.resolve_change(&other)?;
                (
                    Payload::ChangeClosed {
                        outcome: Closure::Superseded,
                        integrated_commit: None,
                        superseded_by: Some(other_id),
                    },
                    None,
                    None,
                )
            }
            _ => bail!(
            "provide --assert-integrated <rev>, --abandoned, or --superseded/--superseded-by <change>"
        ),
        };
    let mut ev = ctx.event(&store, &change_id, payload)?;
    store.append_local_event(&mut ev)?;
    drop(transition);
    println!("closed: {change_id}");
    if let Some((mode, count)) = derived_summary {
        println!(
            "correspondence: {} ({count} pair{})",
            mode.as_str(),
            if count == 1 { "" } else { "s" }
        );
    }
    println!("event: {}", ev.event_id);
    if let Err(error) = release_retention_refs(ctx, &change_id, integrated_rev.as_deref()) {
        eprintln!(
            "warning: closure recorded; retention cleanup failed: {error:#}. Remaining refs under {}, {} and {} stay pinned",
            gitio::retention_prefix(&change_id),
            gitio::tree_retention_prefix(&change_id),
            gitio::retained_prefix(&change_id),
        );
    }
    crate::journal::auto_log(ctx, &st.slug, &format!("closed change {change_id}"));
    advise_plan_promotions(&store, &st);
    crate::host::t3::emit_settle_cues(&[&st], false);
    super::super::slots::release_change_slot(ctx, &store, &st, None, None);
    if cleanup {
        let style = crate::style::resolved_style(
            &ctx.cwd,
            &st.target_branch,
            crate::style::StyleFlags::default(),
        )
        .map(|resolved| CleanupStyle::from(&resolved))
        .unwrap_or(CleanupStyle {
            enabled: true,
            discard: crate::style::Discard::Artifacts,
            disposable: Vec::new(),
        });
        match gitio::primary_worktree(&ctx.cwd) {
            Ok(target) => {
                let result = if is_asserted {
                    cleanup::cleanup_integrated_change(ctx, &st, &target, &ctx.cwd, &style)
                } else {
                    cleanup::cleanup_abandoned_change(ctx, &st, &target, &ctx.cwd, &style)
                };
                if let Err(error) = result {
                    eprintln!(
                        "warning: closure recorded; cleanup for branch {} failed: {error:#}",
                        st.branch
                    );
                    println!("kept branch {}: cleanup could not complete", st.branch);
                }
            }
            Err(error) => {
                eprintln!(
                    "warning: closure recorded; cleanup skipped (cannot locate primary worktree): {error:#}"
                );
            }
        }
    }
    Ok(())
}

/// Name the `journal conclusion` and `journal consume` commands when closing
/// a change left any linked plan (`journal_ref` or latest brief `plan_ref`)
/// with no open promotion. Best-effort: the closure it describes is already
/// recorded, so a join that cannot be read is a warning rather than a failed
/// close.
pub(in crate::commands) fn advise_plan_promotions(store: &Store, st: &crate::state::ChangeState) {
    advise_plan_promotions_for(store, std::slice::from_ref(st));
}

pub(in crate::commands) fn advise_plan_promotions_for(
    store: &Store,
    states: &[crate::state::ChangeState],
) {
    let mut plans = Vec::new();
    for st in states {
        for plan in [
            st.journal_ref.as_deref(),
            st.latest_brief()
                .and_then(|brief| brief.plan_ref.as_deref()),
        ]
        .into_iter()
        .flatten()
        {
            if !plans.contains(&plan) {
                plans.push(plan);
            }
        }
    }
    for plan in plans {
        match crate::journal::last_promotion_closed(store, plan) {
            Ok(true) => {
                let topic = crate::journal::parse_artifact_name(plan)
                    .map(|(_, topic, _)| topic)
                    .unwrap_or_else(|| "<topic>".to_string());
                eprintln!(
                    "advice: every promotion of {plan} has closed; record a conclusion with \
                     `arc journal conclusion {topic}` and consume it with \
                     `arc journal consume {plan} --outcome done`"
                );
            }
            Ok(false) => {}
            Err(error) => eprintln!("warning: could not check promotions of {plan}: {error:#}"),
        }
    }
}
