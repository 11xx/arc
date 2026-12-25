use super::*;
use crate::operation_println as println;

/// Options for [`rebase`].
#[derive(Debug, Default)]
pub struct RebaseOptions {
    /// Explicit open parent change to replay the child's own commit range onto,
    /// keeping the child's final integration target unchanged.
    pub parent: Option<String>,
    /// Finish an interrupted guarded stacked rebase after resolving conflicts.
    pub continue_rebase: bool,
    /// Abort an interrupted guarded stacked rebase and restore pre-rebase state.
    pub abort: bool,
    /// Run every required gate at the replayed head.
    pub verify: bool,
    /// Explicit contributor list for the recorded patchset.
    pub contributors: Option<Vec<String>>,
    /// Declare the invoking actor as sole contributor.
    pub solo: bool,
}

/// Replay a change's branch onto its target branch (or an explicit open parent
/// change with `--parent`) and record the result.
///
/// Where Git can, arc performs the replay itself with `git replay` in an
/// isolated repository and reads the new tip from the ref that replay
/// updated, so a replay is mechanical because arc produced it, not because
/// anything in the project afterwards says one happened. A `git rebase`
/// fallback that completes is ordinary work.
///
/// The replay runs in the worktree that holds the branch: its index and state
/// files are the only place a stopped rebase can be continued from. A conflict
/// stops the rebase and leaves it in progress, because the partial resolution
/// is a person's work and aborting would discard it.
pub fn rebase(ctx: &Ctx, reference: &str, options: RebaseOptions) -> Result<i32> {
    if options.abort {
        if options.parent.is_some()
            || options.continue_rebase
            || options.verify
            || options.contributors.is_some()
            || options.solo
        {
            bail!("--abort cannot be combined with --parent, --continue, --verify, --contributors, or --solo");
        }
        return rebase_abort_stacked(ctx, reference);
    }
    if options.continue_rebase {
        if options.parent.is_some() {
            bail!("--continue cannot be combined with --parent");
        }
        return rebase_continue_stacked(
            ctx,
            reference,
            options.verify,
            options.contributors,
            options.solo,
        );
    }
    if let Some(parent_ref) = options.parent {
        return rebase_onto_parent(
            ctx,
            reference,
            &parent_ref,
            options.verify,
            options.contributors,
            options.solo,
        );
    }

    let verify_requested = options.verify;
    let started_at = chrono::Utc::now();
    let requested_contributors =
        super::super::review::contributor_declaration(ctx, options.contributors, options.solo)?;
    let store = ctx.store()?;
    let change_id = store.resolve_change(reference)?;
    // Held from the claim check until the replayed head is recorded: a claim
    // taken while the replay runs would otherwise refuse the patchset after
    // the branch has moved.
    let transition = store.lock_transition(&change_id)?;
    let st = store.state(&change_id)?;
    if st.is_closed() {
        eprintln!("{change_id} is closed; its branch has nothing left to replay");
        return Ok(status::Blocker::Closed.exit_code());
    }
    if let Some(pending) = store.rebase_intent(&change_id)? {
        eprintln!(
            "{change_id} has a guarded stacked rebase onto {} in progress; finish it with \
             `arc rebase {change_id} --continue` or restore the pre-rebase branch with \
             `arc rebase {change_id} --abort`",
            pending.parent_change_id
        );
        return Ok(status::Blocker::NeedsRebase.exit_code());
    }
    let wt = replay_worktree(ctx, &st)?;
    // Both refusals describe the same worktree, and a stopped rebase is also
    // dirty, so the more specific state is named first or the advice is wrong.
    if gitio::rebase_in_progress(&wt)? {
        let worktree = wt.display();
        eprintln!(
            "{change_id} is already mid-rebase in {worktree}; finish it with \
             `git -C {worktree} rebase --continue` or abandon it with `--abort`"
        );
        return Ok(status::Blocker::NeedsRebase.exit_code());
    }
    if !gitio::is_clean(&wt)? {
        let dirt = gitio::dirt(&wt)?;
        eprintln!(
            "worktree {} carries {}; commit the work in progress or copy it aside before rebasing, or the replay has uncommitted work to reconcile",
            wt.display(),
            describe_dirt(dirt)
        );
        return Ok(status::Blocker::NeedsRebase.exit_code());
    }

    let target_head = gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, &st.target_branch))?;
    let head = gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, &st.branch))?;
    // Recorded authorship and run evidence are established at the original
    // head, before mechanical replay changes the commits' timestamps.
    let replay_of = st
        .latest_patchset()
        .filter(|patchset| patchset.head == head);
    if gitio::is_ancestor(&ctx.cwd, &target_head, &head)? {
        println!(
            "{} already carries {} at {target_head}; nothing to replay",
            st.branch, st.target_branch
        );
        if st
            .latest_patchset()
            .is_none_or(|patchset| patchset.head != head)
        {
            println!("head {head} is not recorded; record it with `arc snapshot {change_id}`");
        }
        return Ok(0);
    }
    // The replayed head is recorded as a patchset, so a claim that would
    // refuse that recording refuses the rebase while the branch is untouched.
    super::super::review::ensure_attribution_over_claim(
        ctx,
        &st,
        requested_contributors.is_some(),
        chrono::Utc::now(),
    )?;
    // Replayed commits take the repository's committer identity; refuse a
    // missing or reserved-domain committer before moving the branch or writing
    // retention refs so snapshot cannot fail after the branch has moved.
    gitio::replay_committer_identity(&wt)?;

    let carry_approval = replay_of.is_some()
        && requested_contributors.is_none()
        && ctx.on_behalf_of.is_none()
        && st.latest_verdict().is_some_and(|verdict| {
            verdict.verdict == crate::model::Verdict::Approved && verdict.provisional.is_none()
        })
        && ctx.report(&store, &st).is_ok_and(|report| {
            report.has_valid_approval
                && !report.approval_waived_by_debt
                && report
                    .verdict
                    .is_some_and(|verdict| verdict.valid_for_current_head)
        });

    let replay_attribution =
        if replay_of.is_none() && requested_contributors.is_none() && ctx.on_behalf_of.is_none() {
            let (base, _) = super::super::review::patchset_base(ctx, &st, &head)?;
            super::super::snapshot_attribution::from_runs(
                ctx,
                &store,
                &st,
                &store.load_events(&change_id)?,
                &base,
                &head,
            )
            .ok()
            .flatten()
        } else {
            None
        };

    let _slot_use = crate::slots::exclusive_in(&wt)?;
    let retained = crate::retention::replayed(&ctx.cwd, &store, &change_id, &target_head, &head)?;
    let (retentions, _) = crate::retention::creations(&ctx.cwd, &retained)?;
    gitio::update_refs(&ctx.cwd, &retentions)
        .context("cannot hold the cited commits the rebase replaces; nothing was replayed")?;
    for created in &retentions {
        println!("retained: {} {}", created.name, created.new);
    }
    match gitio::replay(&wt, &st.branch, &target_head, &head)? {
        gitio::ReplayOutcome::Stopped => {
            let conflicts = gitio::unmerged_paths(&wt)?;
            println!(
                "rebase of {} onto {} stopped on a conflict; it is left in progress",
                st.branch, st.target_branch
            );
            for path in &conflicts {
                println!("  - {path}");
            }
            let worktree = wt.display();
            println!("resolve each file, then:");
            println!("  git -C {worktree} add <path>");
            println!("  git -C {worktree} rebase --continue");
            println!("  arc snapshot {change_id}            # record the replayed head");
            println!("  arc snapshot {change_id} --verify   # and run every required gate");
            Ok(status::Blocker::NeedsRebase.exit_code())
        }
        outcome => {
            // A replay arc performed names its own tip; a fallback rebase is
            // read from the branch it moved like any other snapshot.
            let replayed = match &outcome {
                gitio::ReplayOutcome::Replayed { tip } => tip.clone(),
                _ => gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, &st.branch))?,
            };
            println!(
                "rebased {} onto {} at {replayed}",
                st.branch, st.target_branch
            );
            crate::journal::auto_log(
                ctx,
                &st.slug,
                &format!(
                    "rebased {change_id} onto {} at {replayed}",
                    st.target_branch
                ),
            );
            let request = match (&outcome, replay_of, replay_attribution) {
                (gitio::ReplayOutcome::Replayed { tip }, Some(patchset), _) => {
                    super::super::review::SnapshotRequest::replayed(
                        patchset.id.clone(),
                        tip.clone(),
                        requested_contributors,
                        carry_approval,
                    )
                }
                (gitio::ReplayOutcome::Replayed { tip }, None, Some(attribution)) => {
                    super::super::review::SnapshotRequest::replayed_runs(attribution, tip.clone())
                }
                (_, Some(patchset), _)
                    if carry_approval
                        && gitio::identical_fallback_replay(
                            &ctx.cwd,
                            &patchset.base,
                            &patchset.head,
                            &target_head,
                            &replayed,
                        )
                        .unwrap_or(false) =>
                {
                    super::super::review::SnapshotRequest::replayed(
                        patchset.id.clone(),
                        replayed.clone(),
                        None,
                        true,
                    )
                }
                _ => super::super::review::SnapshotRequest::attributed(requested_contributors),
            }
            .rebased_at(started_at);
            let patchset_id = super::super::review::snapshot_holding(
                ctx,
                &store,
                &change_id,
                &transition,
                None,
                None,
                request,
            )?;
            // Verification takes the lock for each run it records.
            drop(transition);
            let code = verify_recorded(ctx, reference, verify_requested, Vec::new(), false, false)?;
            // The gates the replayed head owes are advice about a rebase that
            // already stands, so a failure to evaluate them is a warning and
            // never the rebase's result.
            match ctx
                .load_state(&store, reference)
                .and_then(|(_, replayed_state)| ctx.report(&store, &replayed_state))
            {
                Ok(report) => print!("{}", render::gates_owed(&report)),
                Err(error) => eprintln!(
                    "warning: {patchset_id} is recorded at {replayed}; the gates it owes could not be evaluated: {error:#}"
                ),
            }
            Ok(code)
        }
    }
}

pub(super) fn short_rev(rev: &str) -> &str {
    &rev[..rev.len().min(8)]
}

/// Acquire transition locks for two distinct changes in canonical lexicographical
/// order to prevent lock-inversion deadlocks across concurrent rebases.
pub(super) fn lock_two_transitions(
    store: &Store,
    first_id: &str,
    second_id: &str,
) -> Result<(crate::store::TransitionLock, crate::store::TransitionLock)> {
    if first_id == second_id {
        bail!("cannot lock the same change {first_id} twice");
    }
    if first_id < second_id {
        let first = store.lock_transition(first_id)?;
        let second = store.lock_transition(second_id)?;
        Ok((first, second))
    } else {
        let second = store.lock_transition(second_id)?;
        let first = store.lock_transition(first_id)?;
        Ok((first, second))
    }
}

pub(super) fn validate_parent_open(parent_id: &str, parent_st: &ChangeState) -> Result<()> {
    let Some(closure) = &parent_st.closure else {
        return Ok(());
    };
    match closure.outcome {
        Closure::Integrated => bail!(
            "parent change {parent_id} is already integrated into {}; replay onto {} with `arc rebase` instead",
            parent_st.target_branch,
            parent_st.target_branch
        ),
        Closure::Abandoned => bail!(
            "parent change {parent_id} is abandoned; cannot replay onto a closed or retired parent"
        ),
        Closure::Superseded => {
            let suffix = closure
                .superseded_by
                .as_deref()
                .map(|by| format!(" by {by}"))
                .unwrap_or_default();
            bail!(
                "parent change {parent_id} is superseded{suffix}; replay onto the active change instead"
            )
        }
    }
}

/// Resolve the child's upstream replay boundary (`previous_base`) in Git history.
///
/// Prefers the projected base of the latest patchset (or opening base when no
/// patchset exists) if it is an ancestor of `child_head`; falls back to the raw
/// recorded base when a rewrite on the parent advanced the projected base while
/// the child branch still sits on the pre-rewrite parent commit.
pub(super) fn resolve_previous_base(
    cwd: &Path,
    store: &Store,
    change_id: &str,
    st: &ChangeState,
    child_head: &str,
) -> Result<String> {
    let projected = st
        .latest_patchset()
        .map(|ps| ps.base.as_str())
        .unwrap_or(st.base.as_str());
    if gitio::commit_exists(cwd, projected)? && gitio::is_ancestor(cwd, projected, child_head)? {
        return Ok(projected.to_string());
    }
    let events = store.load_events(change_id)?;
    let raw = events
        .iter()
        .rev()
        .find_map(|event| match &event.payload {
            Payload::PatchsetAdded { base, .. } => Some(base.clone()),
            _ => None,
        })
        .or_else(|| {
            events.iter().find_map(|event| match &event.payload {
                Payload::ChangeOpened { base, .. } => Some(base.clone()),
                _ => None,
            })
        });
    if let Some(raw) = raw {
        if gitio::commit_exists(cwd, &raw)? && gitio::is_ancestor(cwd, &raw, child_head)? {
            return Ok(raw);
        }
    }
    bail!(
        "cannot determine replay boundary for {change_id}: recorded base {} is not an ancestor of {} at {}",
        short_rev(projected),
        st.branch,
        short_rev(child_head)
    )
}

/// Refuse direct self-parenting and transitive cycles across `blocked_by`,
/// open stack bases, persisted stacked rebase intents, and Git ancestry.
pub(super) fn ensure_no_parent_cycle(
    cwd: &Path,
    store: &Store,
    child_id: &str,
    parent_id: &str,
    previous_base: &str,
    child_head: &str,
    parent_head: &str,
) -> Result<()> {
    if child_id == parent_id {
        bail!("cannot rebase {child_id} onto itself");
    }
    let states = store.readable_states()?;
    // 1. Dependency cycle via blocked_by.
    let mut pending = vec![parent_id];
    let mut visited = BTreeSet::new();
    while let Some(id) = pending.pop() {
        if id == child_id {
            bail!(
                "cyclic parent chain: {parent_id} depends on {child_id} via blocked-by; refusing to rebase {child_id} onto {parent_id}"
            );
        }
        if !visited.insert(id) {
            continue;
        }
        if let Some(state) = states.get(id) {
            pending.extend(state.blocked_by.iter().map(String::as_str));
        }
    }
    // 2. Active stacked-rebase cycle via persisted rebase intents.
    let intents = store.rebase_intents()?;
    let intent_parent: BTreeMap<&str, &str> = intents
        .iter()
        .map(|intent| (intent.change_id.as_str(), intent.parent_change_id.as_str()))
        .collect();
    let mut cursor = parent_id;
    let mut seen_intents = BTreeSet::new();
    while seen_intents.insert(cursor) {
        let Some(&next) = intent_parent.get(cursor) else {
            break;
        };
        if next == child_id {
            bail!(
                "cyclic parent chain: {parent_id} has an in-progress stacked rebase pointing back to {child_id}"
            );
        }
        cursor = next;
    }
    // 3. Open stack base -> head cycle across open changes.
    let mut head_to_changes: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for (id, state) in &states {
        if state.closure.is_some() {
            continue;
        }
        if let Ok(branch_head) = gitio::branch_head(cwd, &state.branch) {
            head_to_changes
                .entry(branch_head)
                .or_default()
                .push(id.as_str());
        }
        if let Some(ps) = state.latest_patchset() {
            head_to_changes
                .entry(ps.head.clone())
                .or_default()
                .push(id.as_str());
        }
    }
    let mut stack_pending = vec![parent_id];
    let mut stack_visited = BTreeSet::new();
    while let Some(id) = stack_pending.pop() {
        if !stack_visited.insert(id) {
            continue;
        }
        let Some(state) = states.get(id) else {
            continue;
        };
        let base_rev = state
            .latest_patchset()
            .map(|ps| ps.base.as_str())
            .unwrap_or(state.base.as_str());
        if let Some(below) = head_to_changes.get(base_rev) {
            for &below_id in below {
                if below_id == id {
                    continue;
                }
                if below_id == child_id {
                    bail!(
                        "cyclic parent chain: {parent_id}'s base stack already rests on {child_id}; refusing to rebase {child_id} onto {parent_id}"
                    );
                }
                stack_pending.push(below_id);
            }
        }
    }
    // 4. Git ancestry cycle: parent already descends from child's own commits.
    if previous_base != child_head && gitio::is_ancestor(cwd, child_head, parent_head)? {
        bail!(
            "cyclic parent chain: parent change {parent_id} at {} already descends from {child_id} at {}",
            short_rev(parent_head),
            short_rev(child_head)
        );
    }
    Ok(())
}

/// Extract a strictly linear single-parent commit sequence from `base` (exclusive)
/// to `head` (inclusive), oldest first.
pub(super) fn extract_linear_range(cwd: &Path, base: &str, head: &str) -> Result<Vec<String>> {
    let commits = gitio::range_commits_with_parents(cwd, base, head)?;
    if commits.is_empty() {
        bail!(
            "no commits in {}..{} to replay",
            short_rev(base),
            short_rev(head)
        );
    }
    let mut expected_parent = base;
    let mut oids = Vec::with_capacity(commits.len());
    for (oid, parents) in &commits {
        if parents.len() != 1 {
            bail!(
                "cannot replay non-linear history containing commit {} ({} parents) in {}..{}; linearize the range first",
                short_rev(oid),
                parents.len(),
                short_rev(base),
                short_rev(head)
            );
        }
        if parents[0] != expected_parent {
            bail!(
                "commit range {}..{} is not a single linear chain at {}",
                short_rev(base),
                short_rev(head),
                short_rev(oid)
            );
        }
        expected_parent = oid;
        oids.push(oid.clone());
    }
    if expected_parent != head {
        bail!(
            "commit range {}..{} did not end at {}",
            short_rev(base),
            short_rev(head),
            short_rev(head)
        );
    }
    Ok(oids)
}

pub(super) fn ensure_no_conflicting_rewrites(store: &Store, old_commits: &[String]) -> Result<()> {
    let rewrites = store.rewrites()?;
    for oid in old_commits {
        let current = rewrites.current(oid)?;
        if current != *oid {
            bail!(
                "commit {} in the range to replay is already mapped to {} by an active history rewrite; resolve or withdraw that rewrite first",
                short_rev(oid),
                short_rev(&current)
            );
        }
    }
    Ok(())
}

pub(super) fn ensure_target_declared_actor_if_readable(
    ctx: &Ctx,
    store: &Store,
    st: &ChangeState,
) -> Result<()> {
    ctx.ensure_declared_actor(store)?;
    if !ctx.actor_source.declared() && ctx.on_behalf_of.is_none() {
        if let Ok(declarations) = crate::declarations::for_change(&ctx.cwd, st) {
            if !declarations.target_unreadable && declarations.policy.policy.require_declared_actor
            {
                ctx.ensure_target_declares_actor(st)?;
            }
        }
    }
    Ok(())
}

pub(super) fn commit_metadata_matches(old: &gitio::RawCommit, new: &gitio::RawCommit) -> bool {
    old.author.name == new.author.name
        && old.author.email == new.author.email
        && old.author.date == new.author.date
        && old.message == new.message
}

/// Build an exact, verified old-to-new commit mapping for `old_commits`
/// replayed onto `parent_rev` ending at `new_head`.
pub(super) fn build_rebase_mapping(
    cwd: &Path,
    old_commits: &[String],
    parent_rev: &str,
    new_head: &str,
    captured: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, Option<String>>> {
    if !gitio::is_ancestor(cwd, parent_rev, new_head)? {
        bail!(
            "replayed head {} does not descend from pinned parent revision {}",
            short_rev(new_head),
            short_rev(parent_rev)
        );
    }
    let new_with_parents = gitio::range_commits_with_parents(cwd, parent_rev, new_head)?;
    if new_with_parents.is_empty() {
        if new_head != parent_rev {
            bail!(
                "replayed range {}..{} is empty but head {} differs from parent {}",
                short_rev(parent_rev),
                short_rev(new_head),
                short_rev(new_head),
                short_rev(parent_rev)
            );
        }
        return Ok(old_commits.iter().map(|old| (old.clone(), None)).collect());
    }
    let mut expected_parent = parent_rev;
    let mut new_commits = Vec::with_capacity(new_with_parents.len());
    for (oid, parents) in &new_with_parents {
        if parents.len() != 1 || parents[0] != expected_parent {
            bail!(
                "replayed range {}..{} is not a single linear chain at {}",
                short_rev(parent_rev),
                short_rev(new_head),
                short_rev(oid)
            );
        }
        expected_parent = oid;
        new_commits.push(oid.clone());
    }
    if expected_parent != new_head {
        bail!(
            "replayed range {}..{} did not end at {}",
            short_rev(parent_rev),
            short_rev(new_head),
            short_rev(new_head)
        );
    }

    if new_commits.len() > old_commits.len() {
        bail!(
            "replayed range has {} commit(s) while the original range had {}; record the mapping explicitly with `arc history rewrite --map` and `arc snapshot --base {}`",
            new_commits.len(),
            old_commits.len(),
            parent_rev
        );
    }

    // Validate captured pairs against old_commits and new_commits ordering.
    let old_index: BTreeMap<&str, usize> = old_commits
        .iter()
        .enumerate()
        .map(|(idx, oid)| (oid.as_str(), idx))
        .collect();
    let new_index: BTreeMap<&str, usize> = new_commits
        .iter()
        .enumerate()
        .map(|(idx, oid)| (oid.as_str(), idx))
        .collect();

    let mut anchors: Vec<(usize, usize)> = Vec::new();
    for (old, new) in captured {
        let Some(&oi) = old_index.get(old.as_str()) else {
            bail!(
                "captured rebase pair names commit {} outside the original range",
                short_rev(old)
            );
        };
        let Some(&ni) = new_index.get(new.as_str()) else {
            bail!(
                "captured rebase pair for {} names {} outside the replayed range; record the mapping explicitly with `arc history rewrite --map` and `arc snapshot --base {}`",
                short_rev(old),
                short_rev(new),
                parent_rev
            );
        };
        anchors.push((oi, ni));
    }
    anchors.sort_by_key(|&(oi, _)| oi);
    for window in anchors.windows(2) {
        if window[0].0 >= window[1].0 || window[0].1 >= window[1].1 {
            bail!("captured rebase commit pairs are not strictly ordered");
        }
    }

    // Verify every unanchored segment by metadata and (when metadata is not
    // unique within the segment) stable Git patch-id, requiring a single
    // strictly increasing assignment across both equal-count and dropped-commit
    // outcomes.
    let old_refs: Vec<&str> = old_commits.iter().map(String::as_str).collect();
    let new_refs: Vec<&str> = new_commits.iter().map(String::as_str).collect();
    let old_raw = gitio::read_commits(cwd, &old_refs)?;
    let new_raw = gitio::read_commits(cwd, &new_refs)?;

    let mut matched: BTreeMap<usize, usize> = BTreeMap::new();
    let mut prev_old = 0usize;
    let mut prev_new = 0usize;
    let mut segments = anchors;
    segments.push((old_commits.len(), new_commits.len()));

    for (seg_old_end, seg_new_end) in segments {
        let old_len = seg_old_end - prev_old;
        let new_len = seg_new_end - prev_new;
        if new_len > old_len {
            bail!(
                "replayed segment has {} commit(s) while the original segment had {}; record the mapping explicitly with `arc history rewrite --map` and `arc snapshot --base {}`",
                new_len,
                old_len,
                parent_rev
            );
        }
        if new_len > 0 {
            let meta: Vec<Vec<bool>> = (0..new_len)
                .map(|j| {
                    (0..old_len)
                        .map(|i| {
                            commit_metadata_matches(&old_raw[prev_old + i], &new_raw[prev_new + j])
                        })
                        .collect()
                })
                .collect();
            let needs_patch_id = meta
                .iter()
                .any(|row| row.iter().filter(|&&m| m).count() > 1)
                || (0..old_len).any(|a| {
                    ((a + 1)..old_len).any(|b| {
                        commit_metadata_matches(&old_raw[prev_old + a], &old_raw[prev_old + b])
                    })
                });
            let allowed: Vec<Vec<bool>> = if needs_patch_id {
                let old_pids: Vec<_> = old_commits[prev_old..seg_old_end]
                    .iter()
                    .map(|oid| gitio::patch_id(cwd, oid))
                    .collect::<Result<_>>()?;
                let new_pids: Vec<_> = new_commits[prev_new..seg_new_end]
                    .iter()
                    .map(|oid| gitio::patch_id(cwd, oid))
                    .collect::<Result<_>>()?;
                (0..new_len)
                    .map(|j| {
                        let strong: Vec<bool> = (0..old_len)
                            .map(|i| {
                                meta[j][i] && old_pids[i].is_some() && old_pids[i] == new_pids[j]
                            })
                            .collect();
                        if strong.iter().any(|&s| s) {
                            strong
                        } else {
                            meta[j].clone()
                        }
                    })
                    .collect()
            } else {
                meta
            };

            let mut dp = vec![vec![0u8; old_len + 1]; new_len + 1];
            dp[new_len].fill(1);
            for j in (0..new_len).rev() {
                for i in (0..old_len).rev() {
                    let take = if allowed[j][i] { dp[j + 1][i + 1] } else { 0 };
                    dp[j][i] = dp[j][i + 1].saturating_add(take).min(2);
                }
            }
            if dp[0][0] != 1 {
                let detail = if dp[0][0] == 0 {
                    "no matching commit sequence"
                } else {
                    "multiple candidate commits match"
                };
                bail!(
                    "cannot unambiguously map replayed commits back to original range ({} -> {} commits: {detail}); record the mapping explicitly with `arc history rewrite --map` and `arc snapshot --base {parent_rev}`",
                    old_commits.len(),
                    new_commits.len()
                );
            }
            let mut i = 0usize;
            for (j, row) in allowed.iter().enumerate() {
                while !(row[i] && dp[j + 1][i + 1] == 1) {
                    i += 1;
                }
                matched.insert(prev_old + i, prev_new + j);
                i += 1;
            }
        }
        if seg_old_end < old_commits.len() && seg_new_end < new_commits.len() {
            matched.insert(seg_old_end, seg_new_end);
            prev_old = seg_old_end + 1;
            prev_new = seg_new_end + 1;
        }
    }

    let mut mapping = BTreeMap::new();
    for (oi, old) in old_commits.iter().enumerate() {
        let successor = matched.get(&oi).map(|&ni| new_commits[ni].clone());
        mapping.insert(old.clone(), successor);
    }
    Ok(mapping)
}

pub(super) fn rewrite_mapping_already_published(
    store: &Store,
    mapping: &BTreeMap<String, Option<String>>,
) -> Result<Option<String>> {
    let read = store.read()?;
    let events = read.repository_events()?;
    let scope = read.scope()?;
    let active = crate::rewrite::active_assertions(events, scope)?;
    Ok(active
        .into_iter()
        .rev()
        .find_map(|event| match &event.payload {
            Payload::HistoryRewritten {
                mapping: recorded, ..
            } if recorded == mapping => Some(event.event_id.clone()),
            _ => None,
        }))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn complete_stacked_rebase(
    ctx: &Ctx,
    store: &Store,
    reference: &str,
    child_id: &str,
    child_st: &ChangeState,
    parent_id: &str,
    parent_rev: &str,
    old_head: &str,
    replayed_tip: &str,
    mapping: BTreeMap<String, Option<String>>,
    request: super::super::review::SnapshotRequest,
    child_transition: crate::store::TransitionLock,
    parent_transition: crate::store::TransitionLock,
    mut persisted_state: Option<crate::store::StackedRebaseState>,
    verify_requested: bool,
) -> Result<i32> {
    let mut refs = BTreeMap::new();
    refs.insert(
        format!("refs/heads/{}", child_st.branch),
        crate::rewrite::RefMove {
            old: old_head.to_string(),
            new: replayed_tip.to_string(),
        },
    );
    let reason = format!(
        "rebased {child_id} onto parent {parent_id} at {}",
        short_rev(parent_rev)
    );
    let count = mapping.len();

    // Acquire repository-events lock AFTER per-change transition locks to uphold
    // the global lock hierarchy. Validate the rewrite map before appending the
    // patchset so a contradicting map never leaves partial state.
    let repository_events = store.lock_repository_events()?;
    let existing_rewrite = rewrite_mapping_already_published(store, &mapping)?;
    let (prepared_rewrite, retention_plan) = if existing_rewrite.is_none() {
        let retention = crate::retention::plan(&ctx.cwd, store, &mapping, &refs)?;
        let event = super::super::history::prepare_mapping(
            ctx,
            store,
            mapping.clone(),
            reason,
            Some("arc rebase".into()),
            refs,
            retention.retain.clone(),
        )?;
        store.ensure_repository_event_allowed(&event)?;
        (Some(event), Some(retention))
    } else {
        (None, None)
    };

    if let Some(retention) = &retention_plan {
        let (held, _) = crate::retention::creations(&ctx.cwd, &retention.retain)?;
        gitio::update_refs(&ctx.cwd, &held)?;
        for created in &held {
            println!("retained: {} {}", created.name, created.new);
        }
        super::super::rewrite::report_unretained(&retention.gone);
    }

    let patchset_id = if let Some(already) = persisted_state
        .as_ref()
        .and_then(|s| s.recorded_patchset_id.clone())
    {
        already
    } else {
        let patchset_id = super::super::review::snapshot_holding(
            ctx,
            store,
            child_id,
            &child_transition,
            Some(parent_rev.to_string()),
            None,
            request,
        )?;
        if let Some(state) = persisted_state.as_mut() {
            state.recorded_patchset_id = Some(patchset_id.clone());
            state.completed_head = Some(replayed_tip.to_string());
            store.write_rebase_intent(state)?;
        }
        patchset_id
    };

    let rewrite_event_id = match (existing_rewrite, prepared_rewrite) {
        (Some(id), _) => id,
        (None, Some(mut event)) => {
            store
                .append_local_repository_event(&mut event)
                .with_context(|| {
                    format!(
                        "{patchset_id} is recorded at {replayed_tip}, but the {count}-commit \
                         history-rewritten map failed to publish; finish publishing with \
                         `arc rebase {child_id} --continue`"
                    )
                })?;
            println!("history rewrite recorded: {count} revisions");
            println!("rewrite: {}", event.event_id);
            event.event_id.clone()
        }
        (None, None) => unreachable!("either an existing rewrite or a prepared event exists"),
    };

    if persisted_state.is_some() {
        store.clear_rebase_intent(child_id)?;
    }

    println!(
        "rebased {} onto parent {parent_id} ({}) at {replayed_tip}",
        child_st.branch,
        short_rev(parent_rev)
    );
    crate::journal::auto_log(
        ctx,
        &child_st.slug,
        &format!(
            "rebased {child_id} onto parent {parent_id} ({}) at {replayed_tip} (rewrite {rewrite_event_id})",
            short_rev(parent_rev)
        ),
    );

    // Verification takes its own locks for each run it records.
    drop(repository_events);
    drop(parent_transition);
    drop(child_transition);

    let code = verify_recorded(ctx, reference, verify_requested, Vec::new(), false, false)?;
    match ctx
        .load_state(store, reference)
        .and_then(|(_, replayed_state)| ctx.report(store, &replayed_state))
    {
        Ok(report) => print!("{}", render::gates_owed(&report)),
        Err(error) => eprintln!(
            "warning: {patchset_id} is recorded at {replayed_tip}; the gates it owes could not be evaluated: {error:#}"
        ),
    }
    Ok(code)
}

pub(super) fn rebase_onto_parent(
    ctx: &Ctx,
    reference: &str,
    parent_ref: &str,
    verify_requested: bool,
    contributors: Option<Vec<String>>,
    solo: bool,
) -> Result<i32> {
    let started_at = chrono::Utc::now();
    let requested_contributors =
        super::super::review::contributor_declaration(ctx, contributors, solo)?;
    let store = ctx.store()?;
    let child_id = store.resolve_change(reference)?;
    let parent_id = store.resolve_change(parent_ref)?;
    if child_id == parent_id {
        bail!("cannot rebase {child_id} onto itself");
    }

    // Phase 1: Initial pinning outside locks.
    let initial_child = store.state(&child_id)?;
    if initial_child.closure.is_some() {
        eprintln!("{child_id} is closed; its branch has nothing left to replay");
        return Ok(status::Blocker::Closed.exit_code());
    }
    let initial_parent = store.state(&parent_id)?;
    validate_parent_open(&parent_id, &initial_parent)?;
    if initial_parent.target_branch != initial_child.target_branch {
        bail!(
            "parent change {parent_id} targets {} while {child_id} targets {}; stacked rebase requires the same integration target",
            initial_parent.target_branch,
            initial_child.target_branch
        );
    }
    if initial_parent.branch == initial_child.branch {
        bail!(
            "parent change {parent_id} and {child_id} share branch {:?}; stacked rebase requires distinct branches",
            initial_child.branch
        );
    }
    if let Some(pending) = store.rebase_intent(&child_id)? {
        eprintln!(
            "{child_id} already has a guarded stacked rebase onto {} in progress; finish it with \
             `arc rebase {child_id} --continue` or restore the pre-rebase branch with \
             `arc rebase {child_id} --abort`",
            pending.parent_change_id
        );
        return Ok(status::Blocker::NeedsRebase.exit_code());
    }
    if store.rebase_intent(&parent_id)?.is_some() {
        bail!(
            "parent change {parent_id} has a stacked rebase in progress; finish or abort it before replaying {child_id} onto it"
        );
    }

    let pinned_child_head =
        gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, &initial_child.branch))?;
    let pinned_parent_head =
        gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, &initial_parent.branch))?;
    let pinned_previous_base = resolve_previous_base(
        &ctx.cwd,
        &store,
        &child_id,
        &initial_child,
        &pinned_child_head,
    )?;
    ensure_no_parent_cycle(
        &ctx.cwd,
        &store,
        &child_id,
        &parent_id,
        &pinned_previous_base,
        &pinned_child_head,
        &pinned_parent_head,
    )?;

    // Deterministic test hook for exercising intervening movement between pin and lock.
    if let Some(ready) = std::env::var_os("ARC_REBASE_PAUSE_READY") {
        let _ = std::fs::write(ready, "ready\n");
    }
    super::super::pause_until_released("ARC_REBASE_PAUSE")?;

    // Phase 2: Acquire canonical locks and re-verify every invariant under lock.
    let (child_transition, parent_transition) =
        lock_two_transitions(&store, &child_id, &parent_id)?;
    let child_st = store.state(&child_id)?;
    if child_st.closure.is_some() {
        eprintln!("{child_id} is closed; its branch has nothing left to replay");
        return Ok(status::Blocker::Closed.exit_code());
    }
    let parent_st = store.state(&parent_id)?;
    validate_parent_open(&parent_id, &parent_st)?;
    if parent_st.target_branch != child_st.target_branch {
        bail!(
            "parent change {parent_id} targets {} while {child_id} targets {}; stacked rebase requires the same integration target",
            parent_st.target_branch,
            child_st.target_branch
        );
    }
    if parent_st.branch == child_st.branch {
        bail!(
            "parent change {parent_id} and {child_id} share branch {:?}; stacked rebase requires distinct branches",
            child_st.branch
        );
    }
    if let Some(pending) = store.rebase_intent(&child_id)? {
        eprintln!(
            "{child_id} already has a guarded stacked rebase onto {} in progress; finish it with \
             `arc rebase {child_id} --continue` or restore the pre-rebase branch with \
             `arc rebase {child_id} --abort`",
            pending.parent_change_id
        );
        return Ok(status::Blocker::NeedsRebase.exit_code());
    }
    if store.rebase_intent(&parent_id)?.is_some() {
        bail!(
            "parent change {parent_id} has a stacked rebase in progress; finish or abort it before replaying {child_id} onto it"
        );
    }

    let wt = replay_worktree(ctx, &child_st)?;
    if gitio::rebase_in_progress(&wt)? {
        let worktree = wt.display();
        eprintln!(
            "{change_id} is already mid-rebase in {worktree}; finish it with \
             `git -C {worktree} rebase --continue` or abandon it with `--abort`",
            change_id = child_id
        );
        return Ok(status::Blocker::NeedsRebase.exit_code());
    }
    if gitio::current_branch(&wt)?.as_deref() != Some(child_st.branch.as_str()) {
        bail!(
            "worktree {} is not on branch {:?}; check out {:?} before rebasing",
            wt.display(),
            child_st.branch,
            child_st.branch
        );
    }
    if !gitio::is_clean(&wt)? {
        let dirt = gitio::dirt(&wt)?;
        eprintln!(
            "worktree {} carries {}; commit the work in progress or copy it aside before rebasing, or the replay has uncommitted work to reconcile",
            wt.display(),
            describe_dirt(dirt)
        );
        return Ok(status::Blocker::NeedsRebase.exit_code());
    }
    if let Some(parent_wt) = gitio::worktree_for_branch(&ctx.cwd, &parent_st.branch)? {
        if gitio::rebase_in_progress(&parent_wt)? {
            bail!(
                "parent change {parent_id} is mid-rebase in {}; finish or abort it before replaying {child_id} onto it",
                parent_wt.display()
            );
        }
    }

    let child_head = gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, &child_st.branch))?;
    let parent_head = gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, &parent_st.branch))?;
    if parent_head != pinned_parent_head {
        bail!(
            "parent change {parent_id} moved from {} to {} before locks were acquired; nothing was replayed — re-run `arc rebase {child_id} --parent {parent_id}`",
            short_rev(&pinned_parent_head),
            short_rev(&parent_head)
        );
    }
    if child_head != pinned_child_head {
        bail!(
            "change {child_id} moved from {} to {} before locks were acquired; nothing was replayed — re-run `arc rebase {child_id} --parent {parent_id}`",
            short_rev(&pinned_child_head),
            short_rev(&child_head)
        );
    }
    let previous_base = resolve_previous_base(&ctx.cwd, &store, &child_id, &child_st, &child_head)?;
    if previous_base != pinned_previous_base {
        bail!(
            "change {child_id}'s replay boundary changed from {} to {} before locks were acquired; nothing was replayed",
            short_rev(&pinned_previous_base),
            short_rev(&previous_base)
        );
    }
    ensure_no_parent_cycle(
        &ctx.cwd,
        &store,
        &child_id,
        &parent_id,
        &previous_base,
        &child_head,
        &parent_head,
    )?;

    if previous_base == parent_head && gitio::is_ancestor(&ctx.cwd, &parent_head, &child_head)? {
        println!(
            "{} already sits on parent {parent_id} at {parent_head}; nothing to replay",
            child_st.branch
        );
        if child_st
            .latest_patchset()
            .is_none_or(|patchset| patchset.head != child_head || patchset.base != parent_head)
        {
            println!(
                "head {child_head} is not recorded on {parent_head}; record it with `arc snapshot {child_id} --base {parent_head}`"
            );
        }
        return Ok(0);
    }

    let old_commits = extract_linear_range(&ctx.cwd, &previous_base, &child_head)?;
    ensure_no_conflicting_rewrites(&store, &old_commits)?;

    // Authority, claim, and commit-health checks before branch mutation.
    // Validate the committer identity that replay will stamp before moving the
    // branch, alongside both parent commits on the integration target and the
    // child's replayed range so post-move snapshot_holding cannot fail on
    // reserved addresses.
    gitio::replay_committer_identity(&wt)?;
    // identities carried by either range.
    ensure_target_declared_actor_if_readable(ctx, &store, &child_st)?;
    super::super::review::ensure_attribution_over_claim(
        ctx,
        &child_st,
        requested_contributors.is_some(),
        chrono::Utc::now(),
    )?;
    crate::git_health::guard_patchset(&ctx.cwd, &child_st.target_branch, &parent_head)?;
    crate::git_health::guard_patchset(&ctx.cwd, &previous_base, &child_head)?;

    let replay_of = child_st
        .latest_patchset()
        .filter(|patchset| patchset.head == child_head);
    let replay_attribution =
        if replay_of.is_none() && requested_contributors.is_none() && ctx.on_behalf_of.is_none() {
            super::super::snapshot_attribution::from_runs(
                ctx,
                &store,
                &child_st,
                &store.load_events(&child_id)?,
                &previous_base,
                &child_head,
            )
            .ok()
            .flatten()
        } else {
            None
        };

    let _slot_use = crate::slots::exclusive_in(&wt)?;
    let retained =
        crate::retention::replayed(&ctx.cwd, &store, &child_id, &previous_base, &child_head)?;
    let (retentions, _) = crate::retention::creations(&ctx.cwd, &retained)?;
    gitio::update_refs(&ctx.cwd, &retentions)
        .context("cannot hold the cited commits the rebase replaces; nothing was replayed")?;
    for created in &retentions {
        println!("retained: {} {}", created.name, created.new);
    }

    // Persist intent before mutating the branch so any post-move failure
    // (conflict, snapshot error, or rewrite publication error) remains
    // recoverable via `--continue` or `--abort`.
    let mut persisted = crate::store::StackedRebaseState {
        version: crate::store::StackedRebaseState::VERSION,
        change_id: child_id.clone(),
        branch: child_st.branch.clone(),
        worktree: wt.to_string_lossy().into_owned(),
        target_branch: child_st.target_branch.clone(),
        parent_change_id: parent_id.clone(),
        parent_branch: parent_st.branch.clone(),
        parent_rev: parent_head.clone(),
        previous_base: previous_base.clone(),
        old_head: child_head.clone(),
        old_commits: old_commits.clone(),
        replay_of_patchset: replay_of.map(|ps| ps.id.clone()),
        requested_contributors: requested_contributors.clone(),
        started_at,
        captured_mapping: BTreeMap::new(),
        recorded_patchset_id: None,
        completed_head: None,
    };
    store.write_rebase_intent(&persisted)?;

    let outcome = match gitio::replay_onto(
        &wt,
        &child_st.branch,
        &previous_base,
        &parent_head,
        &child_head,
    ) {
        Ok(outcome) => outcome,
        Err(error) => {
            let unmoved = !gitio::rebase_in_progress(&wt).unwrap_or(true)
                && gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, &child_st.branch))
                    .ok()
                    .as_deref()
                    == Some(child_head.as_str());
            if unmoved {
                let _ = store.clear_rebase_intent(&child_id);
            }
            return Err(error);
        }
    };

    match outcome {
        gitio::ReplayOutcome::Stopped => {
            persisted.captured_mapping = gitio::rebase_rewritten_list(&wt)?;
            store.write_rebase_intent(&persisted)?;
            let conflicts = gitio::unmerged_paths(&wt)?;
            println!(
                "rebase of {} onto parent {parent_id} ({}) stopped on a conflict; it is left in progress",
                child_st.branch,
                short_rev(&parent_head)
            );
            for path in &conflicts {
                println!("  - {path}");
            }
            let worktree = wt.display();
            println!("resolve each file, then:");
            println!("  git -C {worktree} add <path>");
            println!("  arc rebase {child_id} --continue            # finish and record mapping + patchset");
            println!("  arc rebase {child_id} --continue --verify   # and run every required gate");
            println!("or restore the pre-rebase branch:");
            println!("  arc rebase {child_id} --abort");
            Ok(status::Blocker::NeedsRebase.exit_code())
        }
        outcome => {
            let replayed = match &outcome {
                gitio::ReplayOutcome::Replayed { tip } => tip.clone(),
                _ => gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, &child_st.branch))?,
            };
            persisted.completed_head = Some(replayed.clone());
            store.write_rebase_intent(&persisted)?;
            let mapping = build_rebase_mapping(
                &ctx.cwd,
                &old_commits,
                &parent_head,
                &replayed,
                &BTreeMap::new(),
            )?;
            // Never auto-grant or weaken approval across a parent change:
            // carry_approval is false, while clean mechanical replay or verified
            // identical fallback preserves inherited author coordinates.
            let request = match (&outcome, replay_of, replay_attribution) {
                (gitio::ReplayOutcome::Replayed { tip }, Some(patchset), _) => {
                    super::super::review::SnapshotRequest::replayed(
                        patchset.id.clone(),
                        tip.clone(),
                        requested_contributors,
                        false,
                    )
                }
                (gitio::ReplayOutcome::Replayed { tip }, None, Some(attribution)) => {
                    super::super::review::SnapshotRequest::replayed_runs(attribution, tip.clone())
                }
                (_, Some(patchset), _)
                    if gitio::identical_fallback_replay(
                        &ctx.cwd,
                        &previous_base,
                        &child_head,
                        &parent_head,
                        &replayed,
                    )
                    .unwrap_or(false) =>
                {
                    super::super::review::SnapshotRequest::replayed(
                        patchset.id.clone(),
                        replayed.clone(),
                        requested_contributors,
                        false,
                    )
                }
                _ => super::super::review::SnapshotRequest::attributed(requested_contributors),
            }
            .rebased_at(started_at);

            complete_stacked_rebase(
                ctx,
                &store,
                reference,
                &child_id,
                &child_st,
                &parent_id,
                &parent_head,
                &child_head,
                &replayed,
                mapping,
                request,
                child_transition,
                parent_transition,
                Some(persisted),
                verify_requested,
            )
        }
    }
}

pub(super) fn rebase_continue_stacked(
    ctx: &Ctx,
    reference: &str,
    verify_requested: bool,
    contributors: Option<Vec<String>>,
    solo: bool,
) -> Result<i32> {
    let cli_contributors = super::super::review::contributor_declaration(ctx, contributors, solo)?;
    let store = ctx.store()?;
    let child_id = store.resolve_change(reference)?;
    let Some(initial_state) = store.rebase_intent(&child_id)? else {
        let st = store.state(&child_id)?;
        if let Ok(wt) = replay_worktree(ctx, &st) {
            if gitio::rebase_in_progress(&wt)? {
                bail!(
                    "no guarded stacked rebase state exists for {child_id}; finish the Git rebase with \
                     `git -C {} rebase --continue` and record with `arc snapshot {child_id}`",
                    wt.display()
                );
            }
        }
        bail!("no guarded stacked rebase is in progress for {child_id}");
    };

    let (child_transition, parent_transition) =
        lock_two_transitions(&store, &child_id, &initial_state.parent_change_id)?;
    let Some(mut state) = store.rebase_intent(&child_id)? else {
        bail!("no guarded stacked rebase is in progress for {child_id}");
    };
    let child_st = store.state(&child_id)?;
    if child_st.closure.is_some() {
        eprintln!(
            "{child_id} is closed; clear the interrupted stacked rebase with `arc rebase {child_id} --abort`"
        );
        return Ok(status::Blocker::Closed.exit_code());
    }
    let parent_st = store.state(&state.parent_change_id)?;
    validate_parent_open(&state.parent_change_id, &parent_st).with_context(|| {
        format!(
            "cannot continue stacked rebase of {child_id}; abort with `arc rebase {child_id} --abort`"
        )
    })?;
    if child_st.target_branch != state.target_branch
        || parent_st.target_branch != state.target_branch
    {
        bail!(
            "integration target changed while stacked rebase of {child_id} was in progress; abort with `arc rebase {child_id} --abort`"
        );
    }
    if child_st.branch != state.branch || parent_st.branch != state.parent_branch {
        bail!(
            "branch identity changed while stacked rebase of {child_id} was in progress; abort with `arc rebase {child_id} --abort`"
        );
    }

    let current_parent_head =
        gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, &parent_st.branch))?;
    if current_parent_head != state.parent_rev {
        bail!(
            "parent change {} moved from pinned revision {} to {} while the rebase of {child_id} was in progress; abort with `arc rebase {child_id} --abort` and replay onto the new parent head",
            state.parent_change_id,
            short_rev(&state.parent_rev),
            short_rev(&current_parent_head)
        );
    }

    let wt = PathBuf::from(&state.worktree);
    if !wt.is_dir() {
        bail!("recorded rebase worktree {} no longer exists", wt.display());
    }
    if let Some(prefix) = ctx.excluded_by_sandbox(&wt)? {
        bail!(
            "recorded rebase worktree {} lies outside the sandbox at {}",
            wt.display(),
            prefix.display()
        );
    }

    let effective_contributors = cli_contributors.or_else(|| state.requested_contributors.clone());
    ensure_target_declared_actor_if_readable(ctx, &store, &child_st)?;
    super::super::review::ensure_attribution_over_claim(
        ctx,
        &child_st,
        effective_contributors.is_some(),
        chrono::Utc::now(),
    )?;

    let _slot_use = crate::slots::exclusive_in(&wt)?;

    let replayed_tip = if gitio::rebase_in_progress(&wt)? {
        verify_rebase_head_name(&wt, &state.branch, &child_id, "continue")?;
        let conflicts = gitio::unmerged_paths(&wt)?;
        if !conflicts.is_empty() {
            println!(
                "rebase of {} onto parent {} ({}) still has unresolved conflicts",
                state.branch,
                state.parent_change_id,
                short_rev(&state.parent_rev)
            );
            for path in &conflicts {
                println!("  - {path}");
            }
            println!(
                "resolve each file, stage with `git -C {} add <path>`, then run `arc rebase {child_id} --continue`",
                wt.display()
            );
            return Ok(status::Blocker::NeedsRebase.exit_code());
        }
        // Capture any already-replayed commits before Git deletes rebase-merge on finish.
        for (old, new) in gitio::rebase_rewritten_list(&wt)? {
            state.captured_mapping.insert(old, new);
        }
        store.write_rebase_intent(&state)?;

        match gitio::rebase_continue(&wt)? {
            gitio::ReplayOutcome::Stopped => {
                for (old, new) in gitio::rebase_rewritten_list(&wt)? {
                    state.captured_mapping.insert(old, new);
                }
                store.write_rebase_intent(&state)?;
                let conflicts = gitio::unmerged_paths(&wt)?;
                println!(
                    "rebase of {} onto parent {} ({}) stopped on another conflict; it is left in progress",
                    state.branch,
                    state.parent_change_id,
                    short_rev(&state.parent_rev)
                );
                for path in &conflicts {
                    println!("  - {path}");
                }
                let worktree = wt.display();
                println!("resolve each file, then:");
                println!("  git -C {worktree} add <path>");
                println!("  arc rebase {child_id} --continue");
                println!("or restore the pre-rebase branch:");
                println!("  arc rebase {child_id} --abort");
                return Ok(status::Blocker::NeedsRebase.exit_code());
            }
            gitio::ReplayOutcome::Rebased | gitio::ReplayOutcome::Replayed { .. } => {
                let tip = gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, &state.branch))?;
                state.completed_head = Some(tip.clone());
                store.write_rebase_intent(&state)?;
                tip
            }
        }
    } else {
        if gitio::current_branch(&wt)?.as_deref() != Some(state.branch.as_str()) {
            bail!(
                "worktree {} is not on branch {:?}; restore it or run `arc rebase {child_id} --abort`",
                wt.display(),
                state.branch
            );
        }
        if !gitio::is_clean(&wt)? {
            let dirt = gitio::dirt(&wt)?;
            eprintln!(
                "worktree {} carries {}; commit or clean it before finishing `arc rebase {child_id} --continue`",
                wt.display(),
                describe_dirt(dirt)
            );
            return Ok(status::Blocker::NeedsRebase.exit_code());
        }
        let live_head = gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, &state.branch))?;
        if let Some(completed) = state.completed_head.clone() {
            if live_head != completed {
                bail!(
                    "{} moved from completed replay head {} to {}; refusing to finish stacked rebase of {child_id} automatically",
                    state.branch,
                    short_rev(&completed),
                    short_rev(&live_head)
                );
            }
            completed
        } else {
            if live_head == state.old_head {
                bail!(
                    "no Git rebase is in progress and {} is still at pre-rebase head {}; no replay occurred — clear saved rebase state with `arc rebase {child_id} --abort`",
                    state.branch,
                    short_rev(&state.old_head)
                );
            }
            state.completed_head = Some(live_head.clone());
            store.write_rebase_intent(&state)?;
            live_head
        }
    };

    let mapping = build_rebase_mapping(
        &ctx.cwd,
        &state.old_commits,
        &state.parent_rev,
        &replayed_tip,
        &state.captured_mapping,
    )?;

    // Conflict continuation is manual resolution, never mechanical replay or approval carry.
    let request = super::super::review::SnapshotRequest::attributed(effective_contributors)
        .rebased_at(state.started_at);

    let parent_id = state.parent_change_id.clone();
    let parent_rev = state.parent_rev.clone();
    let old_head = state.old_head.clone();
    complete_stacked_rebase(
        ctx,
        &store,
        reference,
        &child_id,
        &child_st,
        &parent_id,
        &parent_rev,
        &old_head,
        &replayed_tip,
        mapping,
        request,
        child_transition,
        parent_transition,
        Some(state),
        verify_requested,
    )
}

pub(super) fn verify_rebase_head_name(
    wt: &Path,
    branch: &str,
    child_id: &str,
    action: &str,
) -> Result<()> {
    let expected = format!("refs/heads/{branch}");
    let active = gitio::rebase_head_name(wt)?;
    if active.as_deref() != Some(expected.as_str()) {
        bail!(
            "Git rebase in {} targets {} instead of {expected}; refusing to {action} stacked rebase of {child_id}",
            wt.display(),
            active.as_deref().unwrap_or("an unknown ref")
        );
    }
    Ok(())
}

/// Restore a branch whose unrecorded replay moved it to `expected_current`
/// back to `old_head` via compare-and-swap, keeping any live checkout in sync.
pub(super) fn restore_replayed_branch(
    cwd: &Path,
    branch: &str,
    expected_current: &str,
    old_head: &str,
    checkout: Option<&Path>,
) -> Result<()> {
    gitio::rev_parse(cwd, &format!("{old_head}^{{commit}}")).with_context(|| {
        format!(
            "pre-rebase head {} is no longer reachable",
            short_rev(old_head)
        )
    })?;
    let refname = format!("refs/heads/{branch}");
    if let Some(wt) = checkout {
        if gitio::current_branch(wt)?.as_deref() != Some(branch) {
            bail!("worktree {} is not on branch {:?}", wt.display(), branch);
        }
        if !gitio::is_clean(wt)? {
            bail!(
                "worktree {} has uncommitted changes; clean it before restoring {branch}",
                wt.display()
            );
        }
        gitio::git(
            wt,
            &["read-tree", "-n", "-m", "-u", expected_current, old_head],
        )?;
        gitio::git(cwd, &["update-ref", &refname, old_head, expected_current])?;
        gitio::git(wt, &["read-tree", "-m", "-u", expected_current, old_head])?;
    } else {
        gitio::git(cwd, &["update-ref", &refname, old_head, expected_current])?;
    }
    Ok(())
}

pub(super) fn rebase_abort_stacked(ctx: &Ctx, reference: &str) -> Result<i32> {
    let store = ctx.store()?;
    let child_id = store.resolve_change(reference)?;
    let Some(initial_state) = store.rebase_intent(&child_id)? else {
        let st = store.state(&child_id)?;
        if let Ok(wt) = replay_worktree(ctx, &st) {
            if gitio::rebase_in_progress(&wt)? {
                bail!(
                    "no guarded stacked rebase state exists for {child_id}; abort the Git rebase with \
                     `git -C {} rebase --abort`",
                    wt.display()
                );
            }
        }
        bail!("no guarded stacked rebase is in progress for {child_id}");
    };

    let (_child_transition, _parent_transition) =
        lock_two_transitions(&store, &child_id, &initial_state.parent_change_id)?;
    let Some(state) = store.rebase_intent(&child_id)? else {
        bail!("no guarded stacked rebase is in progress for {child_id}");
    };
    if let Some(patchset_id) = &state.recorded_patchset_id {
        bail!(
            "stacked rebase of {child_id} already recorded {patchset_id}; finish with `arc rebase {child_id} --continue` instead of aborting"
        );
    }

    let wt = PathBuf::from(&state.worktree);
    let recorded_exists = wt.is_dir();
    let checkout = if recorded_exists {
        Some(wt.clone())
    } else {
        gitio::worktree_for_branch(&ctx.cwd, &state.branch)?.filter(|path| path.is_dir())
    };
    let _slot_use = if let Some(dir) = &checkout {
        if let Some(prefix) = ctx.excluded_by_sandbox(dir)? {
            bail!(
                "rebase worktree {} lies outside the sandbox at {}",
                dir.display(),
                prefix.display()
            );
        }
        let slot_use = crate::slots::exclusive_in(dir)?;
        if gitio::rebase_in_progress(dir)? {
            if !recorded_exists {
                bail!(
                    "branch {} has a live Git rebase in {}; abort or finish it there first",
                    state.branch,
                    dir.display()
                );
            }
            verify_rebase_head_name(dir, &state.branch, &child_id, "abort")?;
            gitio::rebase_abort(dir)?;
            if gitio::rebase_in_progress(dir)? {
                bail!(
                    "Git rebase is still in progress in {} after `git rebase --abort`",
                    dir.display()
                );
            }
        }
        Some(slot_use)
    } else {
        None
    };

    if !recorded_exists && !gitio::branch_exists(&ctx.cwd, &state.branch) {
        store.clear_rebase_intent(&child_id)?;
        println!(
            "cleared stale stacked rebase state for {child_id} (recorded worktree {} and branch {} no longer exist)",
            wt.display(),
            state.branch
        );
        return Ok(0);
    }

    let current_head = gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, &state.branch))?;
    if current_head != state.old_head {
        if state.completed_head.as_deref() == Some(current_head.as_str()) {
            restore_replayed_branch(
                &ctx.cwd,
                &state.branch,
                &current_head,
                &state.old_head,
                checkout.as_deref(),
            )?;
        } else {
            bail!(
                "{} is at {} rather than pre-rebase head {}; refusing to discard an already-moved branch",
                state.branch,
                short_rev(&current_head),
                short_rev(&state.old_head)
            );
        }
    }
    store.clear_rebase_intent(&child_id)?;
    println!(
        "aborted stacked rebase of {child_id} onto {}; {} restored at {}",
        state.parent_change_id, state.branch, state.old_head
    );
    Ok(0)
}

/// The worktree a change's branch is replayed in.
///
/// A checked-out branch names its worktree, and that lookup is authoritative
/// because it reads Git rather than the ledger. It answers nothing while a
/// rebase is stopped part-way, though: Git detaches HEAD for the replay, so
/// the branch belongs to no worktree until the rebase ends, and only the
/// recorded path still says where the state a person continues from lives.
///
/// A sandbox bounds the recorded fallback. Git's own answer is about this
/// repository and needs no bound; a recorded path is a statement about where
/// a checkout was, and one outside the prefix names a tree a sandboxed replay
/// must not rewrite.
pub(super) fn replay_worktree(ctx: &Ctx, st: &ChangeState) -> Result<PathBuf> {
    if let Some(checked_out) = gitio::worktree_for_branch(&ctx.cwd, &st.branch)? {
        return Ok(checked_out);
    }
    let recorded = st.worktree.as_deref().map(PathBuf::from);
    let Some(recorded) = recorded.filter(|path| path.is_dir()) else {
        bail!(
            "no worktree has {:?} checked out; check it out before rebasing",
            st.branch
        );
    };
    if let Some(prefix) = ctx.excluded_by_sandbox(&recorded)? {
        bail!(
            "{}'s recorded checkout {} lies outside the sandbox at {}, so there is nowhere to \
             replay {:?}\n\
             tip: give it a checkout inside the sandbox with `git worktree add {}/<name> {}`",
            st.change_id,
            recorded.display(),
            prefix.display(),
            st.branch,
            prefix.display(),
            st.branch
        );
    }
    Ok(recorded)
}

/// What a worktree carries, in the terms the refusal needs.
pub(super) fn describe_dirt(dirt: gitio::Dirt) -> &'static str {
    match (dirt.tracked, dirt.untracked) {
        (true, true) => "uncommitted changes and untracked files",
        (true, false) => "uncommitted changes",
        (false, true) => "untracked files",
        (false, false) => "changes Git reports but does not classify",
    }
}
