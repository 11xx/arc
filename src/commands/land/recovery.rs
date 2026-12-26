use super::*;

/// Drop the pin on a composed attempt's head: the target holds it once the
/// attempt completed, and nothing should once it was abandoned.
pub(super) fn release_pin(cwd: &std::path::Path, attempt: &str) -> Result<()> {
    let pin = landing::pin_ref(attempt);
    if gitio::fresh_read(|| gitio::ref_value(cwd, &pin))?.is_some() {
        gitio::delete_ref(cwd, &pin)?;
    }
    Ok(())
}

/// Record that the attempt closes nothing. The caller holds no
/// repository-events lock.
pub(super) fn abandon(ctx: &Ctx, store: &Store, attempt: &str, reason: &str) -> Result<()> {
    let _repository_events = store.lock_repository_events()?;
    abandon_locked(ctx, store, attempt, reason)
}

/// `abandon`, for a caller holding the repository-events lock.
pub(super) fn abandon_locked(ctx: &Ctx, store: &Store, attempt: &str, reason: &str) -> Result<()> {
    let landings = Landings::from_events(store.repository_events()?.iter());
    if landings.completion(attempt).is_none() && landings.abandonment(attempt).is_none() {
        let mut event = ctx.event(
            store,
            Store::REPOSITORY_SCOPE,
            Payload::LandingAbandoned {
                attempt: attempt.to_string(),
                reason: reason.to_string(),
            },
        )?;
        store.append_local_repository_event(&mut event)?;
        println!("landing {attempt} abandoned: {reason}");
    }
    release_pin(&ctx.cwd, attempt)?;
    store.clear_landing_intent(attempt)
}

/// The attempt's target and members, from its intent or its prepared event.
pub(super) fn attempt_facts(
    store: &Store,
    attempt: &str,
) -> Result<(String, String, String, Vec<String>)> {
    if let Some(intent) = store.landing_intent(attempt)? {
        return Ok((
            intent.target_branch,
            intent.target_before,
            intent.target_after.unwrap_or_default(),
            intent
                .members
                .into_iter()
                .map(|member| member.change_id)
                .collect(),
        ));
    }
    let landings = Landings::from_events(store.repository_events()?.iter());
    match landings.prepared(attempt).map(|event| &event.payload) {
        Some(Payload::LandingPrepared {
            target_branch,
            target_before,
            members,
            ..
        }) => Ok((
            target_branch.clone(),
            target_before.clone(),
            members
                .last()
                .map(|member| member.head.clone())
                .unwrap_or_default(),
            members
                .iter()
                .map(|member| member.change_id.clone())
                .collect(),
        )),
        _ => bail!("no landing attempt {attempt} is recorded here"),
    }
}

/// Take the commit guards an attempt's recovery or abandonment needs.
pub(super) fn attempt_locks(
    store: &Store,
    target: &str,
    members: &[String],
) -> Result<Vec<crate::store::TransitionLock>> {
    let mut locks = vec![store.lock_target(target)?, store.lock_graph()?];
    let mut sorted: Vec<&String> = members.iter().collect();
    sorted.sort();
    for member in sorted {
        locks.push(store.lock_transition(member)?);
    }
    locks.push(store.lock_repository_events()?);
    Ok(locks)
}

fn release_checkout(ctx: &Ctx, attempt: &str) {
    super::super::slots::release_landing_slots(ctx, attempt);
    if let Err(error) = super::super::gatekeeping::remove_landing_scratch(&ctx.cwd, attempt) {
        eprintln!("warning: cannot clean up landing {attempt} scratch worktree ({error:#})");
    }
}

/// `arc land --recover <attempt>`: publish a saved, authorized completion
/// whose applied ref exists, abandon an attempt that never moved the target,
/// and report anything else without closing anything. A finished attempt
/// releases its gate checkout.
pub(super) fn recover(ctx: &Ctx, attempt: &str) -> Result<i32> {
    let code = finish_attempt(ctx, attempt)?;
    if code == 0 {
        release_checkout(ctx, attempt);
    }
    Ok(code)
}

pub(super) fn finish_attempt(ctx: &Ctx, attempt: &str) -> Result<i32> {
    let store = ctx.store()?;
    ctx.ensure_declared_actor(&store)?;
    let _authority = crate::replica::lock(&store)?;
    let (target, before, after, members) = attempt_facts(&store, attempt)?;
    let mut locks = attempt_locks(&store, &target, &members)?;
    let landings = Landings::from_events(store.repository_events()?.iter());
    if let Some(completion) = landings.completion(attempt) {
        println!(
            "landing {attempt} is complete: event {}",
            completion.event_id
        );
        let applied = landing::applied_ref(attempt);
        if gitio::fresh_read(|| gitio::ref_value(&ctx.cwd, &applied))?.is_some() {
            gitio::delete_ref(&ctx.cwd, &applied)?;
        }
        release_pin(&ctx.cwd, attempt)?;
        store.clear_landing_intent(attempt)?;
        return Ok(0);
    }
    if let Some(abandoned) = landings.abandonment(attempt) {
        if let Payload::LandingAbandoned { reason, .. } = &abandoned.payload {
            println!("landing {attempt} was abandoned: {reason}");
        }
        release_pin(&ctx.cwd, attempt)?;
        store.clear_landing_intent(attempt)?;
        return Ok(0);
    }
    let intent = store.landing_intent(attempt)?;
    let applied = gitio::fresh_read(|| gitio::ref_value(&ctx.cwd, &landing::applied_ref(attempt)))?;
    let target_now = gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, &target)).ok();
    let authorized = intent
        .as_ref()
        .filter(|intent| intent.phase >= landing::Phase::Authorized && intent.completion.is_some());
    match (authorized, applied.as_deref(), target_now.as_deref()) {
        (Some(intent), Some(applied), _) if Some(applied) == intent.target_after.as_deref() => {
            let mut intent = intent.clone();
            let checkout = gitio::worktree_for_branch(&ctx.cwd, &target)?;
            if let Err(error) =
                reconcile_checkout(&ctx.cwd, checkout.as_deref(), &target, &before, &after)
            {
                eprintln!(
                    "Cannot recover landing {attempt}: {error:#}; it stays pending until the \
                     checkout holds either side"
                );
                return Ok(1);
            }
            if intent.phase < landing::Phase::Applied {
                intent.phase = landing::Phase::Applied;
                store.write_landing_intent(&intent)?;
            }
            publish(&store, &mut intent)?;
            drop(locks.pop());
            record_baseline(ctx, &store, &intent)?;
            drop(locks);
            finish(ctx, &store, &intent)?;
            Ok(0)
        }
        (_, None, Some(now)) if now == before => {
            abandon_locked(ctx, &store, attempt, "recovered: the target never moved")?;
            Ok(0)
        }
        _ => {
            eprintln!(
                "Cannot recover landing {attempt}: {target} is at {}, the attempt started at {} \
                 and {}; arc did not authorize that movement, so nothing closes. Inspect the \
                 target, then `arc land --abandon {attempt} --reason <why>`",
                target_now
                    .as_deref()
                    .map(crate::render::short_sha)
                    .unwrap_or_else(|| "nothing".into()),
                crate::render::short_sha(&before),
                if applied.is_some() {
                    "its applied ref has no authorized completion".to_string()
                } else {
                    "its applied ref is absent".to_string()
                }
            );
            Ok(1)
        }
    }
}

/// `arc land --abandon <attempt> --reason <why>`.
pub(super) fn abandon_command(ctx: &Ctx, attempt: &str, reason: &str) -> Result<i32> {
    let store = ctx.store()?;
    ctx.ensure_declared_actor(&store)?;
    let _authority = crate::replica::lock(&store)?;
    let (target, _, _, members) = attempt_facts(&store, attempt)?;
    let locks = attempt_locks(&store, &target, &members)?;
    let landings = Landings::from_events(store.repository_events()?.iter());
    if landings.completion(attempt).is_some() {
        bail!("landing {attempt} completed; there is nothing to abandon");
    }
    if gitio::fresh_read(|| gitio::ref_value(&ctx.cwd, &landing::applied_ref(attempt)))?.is_some() {
        bail!("landing {attempt} moved its target; finish it with `arc land --recover {attempt}`");
    }
    abandon_locked(ctx, &store, attempt, reason)?;
    drop(locks);
    release_checkout(ctx, attempt);
    Ok(0)
}
