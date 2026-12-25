//! Rewriting this repository's history, and carrying every recorded revision
//! forward across it.
//!
//! A rewrite performed with an external tool leaves arc with a commit map and
//! a ledger full of revisions that no longer resolve. Performing it here
//! closes that gap in one act: the map is arc's own output, the refs arc keeps
//! move with the commits they point at, and the rewrite is recorded where
//! every reader already follows revisions forward.
//!
//! Only the loop belongs here. Recreating a commit is `gitio`, following a
//! revision forward is `rewrite`, and recording the map is `history`.

use super::*;
use crate::operation_println as println;
use crate::rewrite::{RefMove, RewriteIntent};
use std::collections::BTreeMap;

pub struct SignArgs {
    /// The key to sign with. Absent signs with the key Git is configured to
    /// use.
    pub key: Option<String>,
    /// The oldest commit to recreate, inclusive. Absent searches target..head
    /// on a tracked branch, or the whole history outside a change.
    pub from: Option<String>,
    /// Permit recreating commits reachable from another branch without
    /// changing the selected range.
    pub include_shared: bool,
    /// Compute and print the map, then stop.
    pub dry_run: bool,
    /// Recreate the commits without signing them.
    ///
    /// Every commit still gets a new identity, because its parents do, so this
    /// exercises the whole rewrite — the walk, the map, the ref moves and the
    /// record — where no signing key is available.
    pub no_sign: bool,
    /// Recreate each annotated tag whose target the rewrite moved, on the
    /// commit that replaced it, signed by the key the commits are signed with.
    pub retag: bool,
}

/// Re-sign this branch's history, or recreate it unsigned, carrying every
/// recorded revision forward.
pub fn sign(ctx: &Ctx, args: SignArgs) -> Result<i32> {
    let cwd = ctx.cwd.clone();
    let store = ctx.store()?;
    let _slot_use = crate::slots::exclusive_in(&ctx.cwd)?;
    let branch = match open(ctx, &store)? {
        Opened::Finished(code) => return Ok(code),
        Opened::Branch(branch) => branch,
    };
    let head = gitio::branch_head(&cwd, &branch)?;
    let states = ctx.load_all_states(&store)?;
    let targets: BTreeSet<String> = states
        .values()
        .filter(|state| state.branch == branch)
        .map(|state| state.target_branch.clone())
        .collect();
    let mut survey = gitio::signature_survey(&cwd, &head)?;
    let mut own = BTreeSet::new();
    if !targets.is_empty() {
        let mut revisions = vec![head.clone()];
        for target in &targets {
            revisions.push(format!("^{}", gitio::branch_head(&cwd, target)?));
        }
        let mut command = vec!["rev-list", "--topo-order", "--reverse"];
        command.extend(revisions.iter().map(String::as_str));
        own.extend(gitio::git(&cwd, &command)?.lines().map(str::to_string));
        survey.retain(|(commit, _, _)| own.contains(commit));
    }
    let from = match &args.from {
        Some(from) => gitio::rev_parse(&cwd, from)?,
        None => match oldest_unsigned(&survey, args.key.as_deref()) {
            Some(from) => from,
            None => {
                println!("every commit in the selected range on {branch} is signed by the requested key; nothing to do");
                return Ok(0);
            }
        },
    };
    if !gitio::is_ancestor(&cwd, &from, &head)? {
        bail!("{from} is not an ancestor of {branch}");
    }
    let mut range = gitio::commits_from(&cwd, &from, &head)?;
    if args.from.is_none() && !targets.is_empty() {
        range.retain(|commit| own.contains(commit));
    }
    if range.is_empty() {
        bail!("{from} is not an ancestor of {branch}");
    }
    let sign = (!args.no_sign).then_some(args.key.as_deref());
    let mut walked = Walked::over(
        &range,
        branch,
        from,
        head,
        "arc rewrite sign",
        args.from.is_some(),
    );
    walked.reason = format!("re-signed {} from {}", walked.branch, short(&walked.from));
    let revisions: Vec<_> = range.iter().map(String::as_str).collect();
    for (old, mut commit) in range.iter().zip(gitio::read_commits(&cwd, &revisions)?) {
        commit.parents = map_parents(&cwd, old, &commit.parents, &walked.mapping)?;
        walked.recreated(&cwd, old, &commit, sign)?;
    }
    if !args.include_shared {
        let alias_protected = alias_protected_branches(&cwd, &walked.branch, &targets, &states);
        protect_shared(
            &cwd,
            &targets,
            &alias_protected,
            &walked,
            range.iter(),
            args.retag,
        )?;
    }
    Ok(complete(ctx, &store, walked, sign, args.dry_run, args.retag)?.exit_code)
}

pub struct TrailerArgs {
    /// The key to sign a recreated commit with. Absent signs with the key Git
    /// is configured to use.
    pub key: Option<String>,
    /// The oldest commit, itself included, whose trailers are edited. Required
    /// unless `sync` is set, in which case absence defaults to the first
    /// commit in `target..head` on the tracked change branch.
    pub from: Option<String>,
    /// Permit recreating commits reachable from the target or another branch.
    pub include_shared: bool,
    /// Files of per-commit trailer edits, in `arc-trailer-edits/1`: each
    /// replaces or drops one exact trailer line of one named commit.
    pub edits: Vec<PathBuf>,
    /// Trailer keys to remove, matched without case.
    pub drop: Vec<String>,
    /// Whole trailer lines to add where the block does not carry them.
    pub append: Vec<String>,
    /// Compute the open change's projected role trailers and append any
    /// missing lines across `target..head`.
    pub sync: bool,
    /// Compute and print the map, then stop.
    pub dry_run: bool,
    /// Recreate the edited commits without signing them.
    pub no_sign: bool,
    /// Recreate each annotated tag whose target the rewrite moved, on the
    /// commit that replaced it, signed by the key the commits are signed with.
    pub retag: bool,
}

/// Options for syncing a change's projected contribution trailers onto its
/// branch via the `role_additions` rewrite pipeline.
pub(crate) struct SyncTrailersOptions<'a> {
    pub from: Option<&'a str>,
    pub extra_append: &'a [String],
    pub include_shared: bool,
    pub key: Option<&'a str>,
    pub dry_run: bool,
    pub no_sign: bool,
    pub retag: bool,
}

/// Result of syncing projected contribution trailers on a change branch.
#[allow(dead_code)]
pub(crate) struct SyncTrailersResult {
    pub exit_code: i32,
    pub projected: crate::trailers::ChangeTrailers,
    pub rewritten_commits: usize,
    pub new_head: Option<String>,
    pub rewrite_event_id: Option<String>,
}

/// Preview of what auto-stamping projected trailers across `base..head` would
/// change, computed without writing Git objects, refs, or ledger events.
pub(crate) struct AutoTrailerPlan {
    pub projected: crate::trailers::ChangeTrailers,
    /// Distinct trailer lines that would be appended to at least one commit,
    /// in canonical order.
    pub trailers: Vec<String>,
    /// Commits in `base..head` (topo-reverse order) that would be recreated
    /// (directly gaining trailers or reparented on top of one).
    pub commits: Vec<String>,
    /// Per-commit scoped trailer lines to append, keyed by original commit SHA,
    /// containing only commits whose message actually gains at least one line.
    pub per_commit: BTreeMap<String, Vec<String>>,
}

/// Compute which projected contribution trailers would be auto-stamped over
/// `base_rev..head_rev` without mutating Git objects, refs, or ledger events.
pub(crate) fn preview_range_trailers(
    cwd: &Path,
    state: &ChangeState,
    policy: &crate::policy::PolicyFile,
    danger: &crate::status::DangerScope,
    base_rev: &str,
    head_rev: &str,
) -> Result<AutoTrailerPlan> {
    preview_range_trailers_for_landing(cwd, state, policy, danger, base_rev, head_rev, true)
}

/// Compute per-commit scoped trailers over `base_rev..head_rev`, optionally
/// withholding `Reviewed-by:` lines (used for replayed members in composed
/// landings whose review did not read the replayed base).
pub(crate) fn preview_range_trailers_for_landing(
    cwd: &Path,
    state: &ChangeState,
    policy: &crate::policy::PolicyFile,
    danger: &crate::status::DangerScope,
    base_rev: &str,
    head_rev: &str,
    include_reviewed_by: bool,
) -> Result<AutoTrailerPlan> {
    let mut projected = crate::trailers::for_change(
        state,
        &crate::trailers::ReviewProjection {
            current_head: Some(head_rev),
            policy,
            danger,
        },
    );
    if !include_reviewed_by {
        projected
            .trailers
            .retain(|line| !line.starts_with("Reviewed-by:"));
    }
    if projected.trailers.is_empty() {
        return Ok(AutoTrailerPlan {
            projected,
            trailers: Vec::new(),
            commits: Vec::new(),
            per_commit: BTreeMap::new(),
        });
    }
    let own: Vec<String> = gitio::git(
        cwd,
        &[
            "rev-list",
            "--topo-order",
            "--reverse",
            head_rev,
            &format!("^{base_rev}"),
        ],
    )?
    .lines()
    .map(str::to_string)
    .collect();
    if own.is_empty() {
        return Ok(AutoTrailerPlan {
            projected,
            trailers: Vec::new(),
            commits: Vec::new(),
            per_commit: BTreeMap::new(),
        });
    }
    let revisions: Vec<&str> = own.iter().map(String::as_str).collect();
    let raw_commits = gitio::read_commits(cwd, &revisions)?;
    let range_commits: Vec<crate::trailers::RangeCommit<'_>> = own
        .iter()
        .zip(&raw_commits)
        .map(|(sha, commit)| crate::trailers::RangeCommit {
            sha: sha.as_str(),
            message: commit.message.as_slice(),
            parents: Some(commit.parents.as_slice()),
        })
        .collect();
    let review = crate::trailers::ReviewProjection {
        current_head: Some(head_rev),
        policy,
        danger,
    };
    let mut scoped = crate::trailers::scoped_for_commits(state, &review, &range_commits, &[]);
    if !include_reviewed_by {
        scoped
            .projected
            .trailers
            .retain(|line| !line.starts_with("Reviewed-by:"));
    }
    let mut will_rewrite = BTreeSet::new();
    let mut commits = Vec::new();
    let mut added_lines = BTreeSet::new();
    let mut per_commit_map = BTreeMap::new();
    for ((old, commit), raw_per_commit) in own.iter().zip(&raw_commits).zip(scoped.per_commit) {
        let per_commit = if include_reviewed_by {
            raw_per_commit
        } else {
            let filtered: Vec<String> = raw_per_commit
                .into_iter()
                .filter(|line| !line.starts_with("Reviewed-by:"))
                .collect();
            crate::trailers::applicable_for_commit(&commit.message, &filtered, &[])
        };
        let message = crate::trailers::edit(&commit.message, &[], &per_commit);
        let message_changed = message != commit.message;
        let parent_changed = commit
            .parents
            .iter()
            .any(|parent| will_rewrite.contains(parent));
        if message_changed || parent_changed {
            will_rewrite.insert(old.clone());
            commits.push(old.clone());
        }
        if message_changed {
            for line in &per_commit {
                if !crate::trailers::contains(&commit.message, line) {
                    added_lines.insert(line.clone());
                }
            }
            per_commit_map.insert(old.clone(), per_commit);
        }
    }
    let trailers = scoped
        .projected
        .trailers
        .iter()
        .filter(|line| added_lines.contains(*line))
        .cloned()
        .collect();
    Ok(AutoTrailerPlan {
        projected: scoped.projected,
        trailers,
        commits,
        per_commit: per_commit_map,
    })
}

/// Verify that rewriting `candidates` on `state.branch` during `arc integrate`
/// will not rewrite commits shared by another branch, remote-tracking ref, or
/// open change (such as a stacked branch). Refuses with actionable guidance.
pub(crate) fn check_integrate_shared_safety(
    cwd: &Path,
    store: &Store,
    state: &ChangeState,
    targets: &BTreeSet<String>,
    candidates: &[String],
) -> Result<()> {
    if candidates.is_empty() {
        return Ok(());
    }
    let branch = &state.branch;
    let states = store.readable_states()?;
    let open_others: Vec<&ChangeState> = states
        .values()
        .filter(|other| !other.is_closed() && other.change_id != state.change_id)
        .collect();
    let mut open_by_branch_ref: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut same_branch_changes = Vec::new();
    for other in &open_others {
        if other.branch == *branch {
            same_branch_changes.push(other.change_id.clone());
        } else {
            open_by_branch_ref
                .entry(format!("refs/heads/{}", other.branch))
                .or_default()
                .push(other.change_id.clone());
        }
    }
    if !same_branch_changes.is_empty() {
        same_branch_changes.sort();
        let mut land_ids = vec![state.change_id.clone()];
        land_ids.extend(same_branch_changes.iter().cloned());
        bail!(
            "refusing to auto-stamp contribution trailers on {}: branch {branch} is shared with \
             open change(s) {}; land stacked changes together with `arc land --together {}`, or pass \
             `--no-trailers` (or set `[trailers] auto = false`) to integrate without rewriting \
             commits",
            short(&candidates[0]),
            same_branch_changes.join(", "),
            land_ids.join(" "),
        );
    }

    let mut protected: BTreeMap<String, String> = gitio::local_refs(cwd)?
        .into_iter()
        .filter(|reference| {
            (reference.name.starts_with("refs/heads/")
                && reference.name != format!("refs/heads/{branch}"))
                || (reference.name.starts_with("refs/tags/")
                    && gitio::commit_exists(cwd, &reference.commit).unwrap_or(false))
        })
        .map(|reference| (reference.name, reference.commit))
        .collect();
    let mut target_upstreams = BTreeSet::new();
    for target in targets {
        if let Some((_, reference)) = gitio::branch_upstream(cwd, target)? {
            target_upstreams.insert(reference);
        }
        let reference = format!("refs/heads/{target}");
        if let Ok(tip) = gitio::branch_head(cwd, target) {
            protected.insert(reference, tip);
        }
    }
    let alias_protected = alias_protected_branches(cwd, branch, targets, &states);
    collect_protected_remote_refs(
        cwd,
        branch,
        targets,
        &alias_protected,
        &target_upstreams,
        &mut protected,
        None,
    )?;

    let candidate_refs: Vec<&str> = candidates.iter().map(String::as_str).collect();
    if !protected.is_empty() {
        let tips: Vec<&str> = protected.values().map(String::as_str).collect();
        let exclusive = gitio::rev_list_excluding(cwd, &candidate_refs, &tips)?;
        if let Some(commit) = candidate_refs
            .iter()
            .find(|commit| !exclusive.contains(**commit))
        {
            let containing = gitio::git(
                cwd,
                &[
                    "for-each-ref",
                    &format!("--contains={commit}"),
                    "--format=%(refname)",
                    "refs/heads/",
                    "refs/remotes/",
                    "refs/tags/",
                ],
            )?;
            let refs: Vec<&str> = containing
                .lines()
                .filter(|name| protected.contains_key(*name))
                .collect();
            if refs.is_empty() {
                bail!(
                    "protected refs changed during shared-history checking; retry the integration"
                );
            }
            let mut open_changes: BTreeSet<String> = BTreeSet::new();
            for reference in &refs {
                if let Some(ids) = open_by_branch_ref.get(*reference) {
                    open_changes.extend(ids.iter().cloned());
                }
            }
            if !open_changes.is_empty() {
                let mut land_ids = vec![state.change_id.clone()];
                land_ids.extend(open_changes.iter().cloned());
                bail!(
                    "refusing to auto-stamp contribution trailers on {}: commits are shared with \
                     {} (open changes: {}); land stacked changes together with `arc land --together {}`, or \
                     pass `--no-trailers` (or set `[trailers] auto = false`) to integrate without \
                     rewriting commits",
                    short(commit),
                    refs.join(", "),
                    open_changes.into_iter().collect::<Vec<_>>().join(", "),
                    land_ids.join(" "),
                );
            }
            bail!(
                "refusing to auto-stamp contribution trailers on {}: commits are reachable from \
                 {}; pass `--no-trailers` (or set `[trailers] auto = false`) to integrate without \
                 rewriting commits",
                short(commit),
                refs.join(", "),
            );
        }
    }

    // Also guard open changes whose recorded patchset head sits on or above a
    // candidate commit even if their branch ref was moved or deleted.
    let mut stacked_open = Vec::new();
    for other in &open_others {
        let Some(patchset) = other.latest_patchset() else {
            continue;
        };
        if !gitio::commit_exists(cwd, &patchset.head).unwrap_or(false) {
            continue;
        }
        if candidates
            .iter()
            .any(|commit| gitio::is_ancestor(cwd, commit, &patchset.head).unwrap_or(false))
        {
            stacked_open.push(other.change_id.clone());
        }
    }
    if !stacked_open.is_empty() {
        stacked_open.sort();
        let mut land_ids = vec![state.change_id.clone()];
        land_ids.extend(stacked_open.iter().cloned());
        bail!(
            "refusing to auto-stamp contribution trailers on {}: open change(s) {} sit on top of \
             these commits; land stacked changes together with `arc land --together {}`, or pass \
             `--no-trailers` (or set `[trailers] auto = false`) to integrate without rewriting \
             commits",
            short(&candidates[0]),
            stacked_open.join(", "),
            land_ids.join(" "),
        );
    }
    Ok(())
}

/// Prepared atomic fast-forward trailer stamp: unreferenced commit objects are
/// already written to Git's ODB, while no ref or ledger event has been mutated.
///
/// The caller executes `ref_updates` in one atomic `git update-ref --stdin`
/// transaction (moving target, source branch, required `refs/arc/*` pins, and
/// retention pins together) and publishes `event` only after checkout and
/// post-update checks pass.
pub(crate) struct PreparedAutoStamp {
    pub new_head: String,
    pub rewritten_commits: usize,
    pub event: crate::store::LocalEvent,
    pub ref_updates: Vec<gitio::RefUpdate>,
    pub rollback_updates: Vec<gitio::RefUpdate>,
}

/// Prepare auto-stamped commits and the single atomic multi-ref transaction for
/// fast-forward `arc integrate`, without mutating any ref or ledger event.
///
/// Returns `Ok(None)` when nothing is missing or applicable (zero-cost no-op).
#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare_auto_stamp_for_integrate(
    ctx: &Ctx,
    store: &Store,
    state: &ChangeState,
    target_branch: &str,
    target_head: &str,
    approved_head: &str,
    evaluated_tree: Option<&str>,
    policy: &crate::policy::PolicyFile,
    danger: &crate::status::DangerScope,
    load_targets: impl FnOnce() -> Result<BTreeSet<String>>,
) -> Result<Option<PreparedAutoStamp>> {
    let cwd = ctx.cwd.clone();
    let branch = state.branch.clone();
    let preview = preview_range_trailers(&cwd, state, policy, danger, target_head, approved_head)?;
    if preview.commits.is_empty() {
        return Ok(None);
    }
    // Only a rewrite needs the ledger-wide set of protected destinations.
    let targets = load_targets()?;
    if store.rewrite_intent()?.is_some() {
        bail!(
            "an unfinished history rewrite is on record; finish it with `arc history rewrite trailers` \
             or `arc history rewrite sign` before integrating, or pass `--no-trailers`"
        );
    }
    if gitio::fresh_read(|| gitio::branch_head(&cwd, &branch))? != approved_head {
        bail!(
            "branch {branch} moved away from approved head {} before auto-stamping trailers; \
             target was not moved",
            short(approved_head)
        );
    }
    if let Some(issue) = crate::trailers::first_unrecordable_role(
        &preview.projected.trailers,
        ctx.session.as_deref(),
    ) {
        bail!(
            "cannot auto-stamp trailer \"{}: {}\": {}",
            issue.key,
            issue.value,
            issue.detail
        );
    }
    check_integrate_shared_safety(&cwd, store, state, &targets, &preview.commits)?;

    let own: Vec<String> = gitio::git(
        &cwd,
        &[
            "rev-list",
            "--topo-order",
            "--reverse",
            approved_head,
            &format!("^{target_head}"),
        ],
    )?
    .lines()
    .map(str::to_string)
    .collect();
    let from = own
        .first()
        .cloned()
        .context("non-empty auto-stamp preview has a first commit")?;
    let sign = gitio::commit_gpgsign(&cwd)?.then_some(None);
    let mut walked = Walked::over(
        &own,
        branch.clone(),
        from,
        approved_head.to_string(),
        "arc land",
        false,
    );
    let mut applied_lines = BTreeSet::new();
    let revisions: Vec<&str> = own.iter().map(String::as_str).collect();
    let raw_commits = gitio::read_commits(&cwd, &revisions)?;
    let scoped = {
        let range_commits: Vec<crate::trailers::RangeCommit<'_>> = own
            .iter()
            .zip(&raw_commits)
            .map(|(sha, commit)| crate::trailers::RangeCommit {
                sha: sha.as_str(),
                message: commit.message.as_slice(),
                parents: Some(commit.parents.as_slice()),
            })
            .collect();
        crate::trailers::scoped_for_commits(
            state,
            &crate::trailers::ReviewProjection {
                current_head: Some(approved_head),
                policy,
                danger,
            },
            &range_commits,
            &[],
        )
    };
    for ((old, mut commit), per_commit) in own.iter().zip(raw_commits).zip(scoped.per_commit) {
        let message = crate::trailers::edit(&commit.message, &[], &per_commit);
        let parents = map_parents(&cwd, old, &commit.parents, &walked.mapping)?;
        if message == commit.message && parents == commit.parents {
            continue;
        }
        for line in &per_commit {
            if !crate::trailers::contains(&commit.message, line) {
                applied_lines.insert(line.clone());
            }
        }
        commit.message = message;
        commit.parents = parents;
        walked.recreated(&cwd, old, &commit, sign)?;
    }
    if walked.mapping.is_empty() {
        return Ok(None);
    }
    let rewritten_keys: Vec<String> = walked.mapping.keys().cloned().collect();
    check_integrate_shared_safety(&cwd, store, state, &targets, &rewritten_keys)?;

    let new_head = walked
        .mapping
        .get(&walked.head)
        .and_then(|new| new.clone())
        .unwrap_or_else(|| walked.head.clone());
    if let Some(expected_tree) = evaluated_tree {
        let stamped_tree = gitio::commit_tree(&cwd, &new_head)?;
        if stamped_tree != expected_tree {
            bail!(
                "auto-stamped head {} carries tree {stamped_tree}, not the evaluated tree \
                 {expected_tree}; nothing was moved",
                short(&new_head)
            );
        }
    }

    // Automatic integration stamping moves ONLY the source branch and required
    // Arc bookkeeping refs (`refs/arc/*`, excluding `refs/arc/retained/*`);
    // never any other branch or tag ref.
    let mut rewrite_refs: BTreeMap<String, RefMove> = BTreeMap::new();
    for (name, value) in gitio::list_refs(&cwd, "refs/arc/")? {
        if name.starts_with(gitio::RETAINED_PREFIX) {
            continue;
        }
        if let Some(Some(new)) = walked.mapping.get(&value) {
            rewrite_refs.insert(
                name,
                RefMove {
                    old: value,
                    new: new.clone(),
                },
            );
        }
    }
    rewrite_refs.insert(
        format!("refs/heads/{}", walked.branch),
        RefMove {
            old: walked.head.clone(),
            new: new_head.clone(),
        },
    );
    let retention = crate::retention::plan(&cwd, store, &walked.mapping, &rewrite_refs)?;
    let (retentions, unheld) = crate::retention::creations(&cwd, &retention.retain)?;
    for name in &unheld {
        eprintln!("warning: {name} is not created: its commit is no longer in this repository");
    }

    walked.reason = format!(
        "auto-stamped {} during integration on {} from {}",
        plural(applied_lines.len(), "trailer line"),
        walked.branch,
        short(&walked.from)
    );
    let event = history::prepare_mapping(
        ctx,
        store,
        walked.mapping.clone(),
        walked.reason,
        Some(walked.tool.to_string()),
        rewrite_refs.clone(),
        retention.retain,
    )?;
    // Confirm the prepared rewrite preserves approval & gate carry on the head
    // before touching any ref.
    let head_carried = match &event.payload {
        Payload::HistoryRewritten {
            signature_only,
            role_additions,
            ..
        } => {
            signature_only.iter().any(|rev| rev == approved_head)
                || role_additions.iter().any(|rev| rev == approved_head)
        }
        _ => false,
    };
    if !head_carried {
        bail!(
            "auto-stamping trailers on {} did not classify as a role_additions rewrite; \
             nothing was moved",
            state.change_id
        );
    }
    store.ensure_repository_event_allowed(&event)?;

    let mut ref_updates = Vec::with_capacity(1 + rewrite_refs.len() + retentions.len());
    ref_updates.push(gitio::RefUpdate {
        name: format!("refs/heads/{target_branch}"),
        old: target_head.to_string(),
        new: new_head.clone(),
    });
    for (name, RefMove { old, new }) in &rewrite_refs {
        ref_updates.push(gitio::RefUpdate {
            name: name.clone(),
            old: old.clone(),
            new: new.clone(),
        });
    }
    ref_updates.extend(retentions);
    let rollback_updates: Vec<gitio::RefUpdate> = ref_updates
        .iter()
        .map(|moved| gitio::RefUpdate {
            name: moved.name.clone(),
            old: moved.new.clone(),
            new: moved.old.clone(),
        })
        .collect();

    Ok(Some(PreparedAutoStamp {
        new_head,
        rewritten_commits: walked.mapping.len(),
        event,
        ref_updates,
        rollback_updates,
    }))
}

/// Recreate commits in `range_base..range_head` onto `new_parent`, appending
/// each commit's scoped lines from `per_commit` without writing any refs or
/// ledger events. Returns `(new_tip, old_to_new_pairs)`.
pub(crate) fn stamp_commit_range(
    cwd: &Path,
    range_base: &str,
    range_head: &str,
    new_parent: &str,
    per_commit: &BTreeMap<String, Vec<String>>,
    sign: Option<Option<&str>>,
) -> Result<(String, Vec<(String, String)>)> {
    let own: Vec<String> = gitio::git(
        cwd,
        &[
            "rev-list",
            "--topo-order",
            "--reverse",
            range_head,
            &format!("^{range_base}"),
        ],
    )?
    .lines()
    .map(str::to_string)
    .collect();
    if own.is_empty() {
        return Ok((new_parent.to_string(), Vec::new()));
    }
    let mut mapping: BTreeMap<String, Option<String>> = BTreeMap::new();
    if new_parent != range_base {
        mapping.insert(range_base.to_string(), Some(new_parent.to_string()));
    }
    let revisions: Vec<&str> = own.iter().map(String::as_str).collect();
    let mut pairs = Vec::with_capacity(own.len());
    for (old, mut commit) in own.iter().zip(gitio::read_commits(cwd, &revisions)?) {
        let lines = per_commit.get(old).map(Vec::as_slice).unwrap_or(&[]);
        let message = if lines.is_empty() {
            commit.message.clone()
        } else {
            crate::trailers::edit(&commit.message, &[], lines)
        };
        let parents = map_parents(cwd, old, &commit.parents, &mapping)?;
        let landed = if message == commit.message && parents == commit.parents {
            old.clone()
        } else {
            commit.message = message;
            commit.parents = parents;
            let new = if commit.commit_tree_writes_it_back() {
                gitio::commit_tree_as(cwd, &commit, sign)?
            } else {
                gitio::write_commit_object(cwd, &commit, sign)?
            };
            if new != *old {
                mapping.insert(old.clone(), Some(new.clone()));
            }
            new
        };
        pairs.push((old.clone(), landed));
    }
    let tip = mapping
        .get(range_head)
        .and_then(|new| new.clone())
        .unwrap_or_else(|| range_head.to_string());
    Ok((tip, pairs))
}

/// The portable contribution-trailer specification, embedded at build time.
const CONTRIBUTION_SPEC: &str = include_str!("contribution-trailers.md");

/// Print the contribution-trailer specification, or check one message against
/// it. Reads no ledger, journal, configuration, identity, or network, and
/// works outside a repository; `-` reads the message from stdin. A message
/// with a malformed role value exits 1; unsupported keys are reported and
/// nothing is rewritten.
pub fn instructions_git(check: Option<&str>) -> Result<i32> {
    let Some(source) = check else {
        print!("{CONTRIBUTION_SPEC}");
        return Ok(0);
    };
    let message = if source == "-" {
        use std::io::Read;
        let mut bytes = Vec::new();
        std::io::stdin().read_to_end(&mut bytes)?;
        bytes
    } else {
        std::fs::read(source).with_context(|| format!("cannot read {source}"))?
    };
    let issues = crate::trailers::check_contribution(&message);
    let failed = issues
        .iter()
        .any(|issue| matches!(issue.kind, "malformed" | "placeholder"));
    for issue in &issues {
        println!("{}", issue.line());
    }
    Ok(if failed { 1 } else { 0 })
}

/// Compute the missing projected role trailers for `state` and append them
/// across `target..head` (or from `options.from`) via the `role_additions`
/// rewrite pipeline.
///
/// The caller owns any slot or transition locking and worktree cleanliness
/// checks appropriate for its command.
pub(crate) fn sync_change_trailers(
    ctx: &Ctx,
    store: &Store,
    state: &ChangeState,
    targets: &BTreeSet<String>,
    options: &SyncTrailersOptions<'_>,
) -> Result<SyncTrailersResult> {
    let cwd = ctx.cwd.clone();
    let branch = state.branch.clone();
    let head = gitio::branch_head(&cwd, &branch)?;
    let target_head = gitio::branch_head(&cwd, &state.target_branch)?;
    let declarations = crate::declarations::for_change(&cwd, state)?;
    let mut state = state.clone();
    state.set_review_context(declarations.review_context.clone());
    let merged_tree = gitio::merge_outcome(&cwd, &target_head, &head)
        .ok()
        .and_then(|merge| merge.tree);
    let open_prereq_heads = if state.blocked_by.is_empty() {
        Vec::new()
    } else {
        let states = store.readable_states_shared()?;
        crate::status::open_prerequisite_heads(&cwd, &state, &states)
    };
    let danger = crate::status::DangerScope::resolve(
        &state,
        &declarations.policy,
        &cwd,
        Some(&head),
        crate::status::DangerResolveContext {
            target_head: Some(&target_head),
            merged_tree: merged_tree.as_deref(),
            floor: crate::status::DangerFloor {
                open_prerequisite_heads: &open_prereq_heads,
                landing_earlier_heads: &[],
            },
        },
    );
    let projected = crate::trailers::for_change(
        &state,
        &crate::trailers::ReviewProjection {
            current_head: Some(&head),
            policy: &declarations.policy,
            danger: &danger,
        },
    );
    for note in &projected.notes {
        eprintln!("note: {note}");
    }
    let mut all_candidates = projected.trailers.clone();
    for line in options.extra_append {
        if !all_candidates.contains(line) {
            all_candidates.push(line.clone());
        }
    }
    if let Some(issue) =
        crate::trailers::first_unrecordable_role(&all_candidates, ctx.session.as_deref())
    {
        bail!(
            "--append \"{}: {}\": {}; write a fresh coordinate or omit the line",
            issue.key,
            issue.value,
            issue.detail
        );
    }
    if all_candidates.is_empty() {
        println!(
            "no projected contribution trailers to append for {}; nothing to do",
            state.change_id
        );
        return Ok(SyncTrailersResult {
            exit_code: 0,
            projected,
            rewritten_commits: 0,
            new_head: None,
            rewrite_event_id: None,
        });
    }
    let own: Vec<String> = gitio::git(
        &cwd,
        &[
            "rev-list",
            "--topo-order",
            "--reverse",
            &head,
            &format!("^{target_head}"),
        ],
    )?
    .lines()
    .map(str::to_string)
    .collect();
    let from = match options.from {
        Some(from) => gitio::rev_parse(&cwd, from)?,
        None => match own.first() {
            Some(first) => first.clone(),
            None => {
                println!(
                    "no commits in {}..{branch}; nothing to do",
                    state.target_branch
                );
                return Ok(SyncTrailersResult {
                    exit_code: 0,
                    projected,
                    rewritten_commits: 0,
                    new_head: None,
                    rewrite_event_id: None,
                });
            }
        },
    };
    let range = match options.from {
        Some(_) => gitio::commits_from(&cwd, &from, &head)?,
        None => own.clone(),
    };
    if range.is_empty() {
        bail!("{from} is not an ancestor of {branch}");
    }
    let sign = (!options.no_sign).then_some(options.key);
    let mut walked = Walked::over(
        &range,
        branch,
        from,
        head.clone(),
        "arc rewrite trailers",
        options.from.is_some(),
    );
    let mut applied_lines = BTreeSet::new();
    let own_revisions: Vec<&str> = own.iter().map(String::as_str).collect();
    let own_raw = if own.is_empty() {
        Vec::new()
    } else {
        gitio::read_commits(&cwd, &own_revisions)?
    };
    let scoped_by_sha: BTreeMap<String, Vec<String>> = {
        let range_commits: Vec<crate::trailers::RangeCommit<'_>> = own
            .iter()
            .zip(&own_raw)
            .map(|(sha, commit)| crate::trailers::RangeCommit {
                sha: sha.as_str(),
                message: commit.message.as_slice(),
                parents: Some(commit.parents.as_slice()),
            })
            .collect();
        let scoped = crate::trailers::scoped_for_commits(
            &state,
            &crate::trailers::ReviewProjection {
                current_head: Some(&head),
                policy: &declarations.policy,
                danger: &danger,
            },
            &range_commits,
            options.extra_append,
        );
        own.into_iter().zip(scoped.per_commit).collect()
    };
    let revisions: Vec<_> = range.iter().map(String::as_str).collect();
    for (old, mut commit) in range.iter().zip(gitio::read_commits(&cwd, &revisions)?) {
        let per_commit = scoped_by_sha.get(old).cloned().unwrap_or_else(|| {
            crate::trailers::applicable_for_commit(
                &commit.message,
                &projected.trailers,
                options.extra_append,
            )
        });
        let message = crate::trailers::edit(&commit.message, &[], &per_commit);
        let parents = map_parents(&cwd, old, &commit.parents, &walked.mapping)?;
        if message == commit.message && parents == commit.parents {
            continue;
        }
        for line in &per_commit {
            if !crate::trailers::contains(&commit.message, line) {
                applied_lines.insert(line.clone());
            }
        }
        commit.message = message;
        commit.parents = parents;
        walked.recreated(&cwd, old, &commit, sign)?;
    }
    walked.reason = format!(
        "synced {}, on {} from {}",
        plural(applied_lines.len(), "trailer line"),
        walked.branch,
        short(&walked.from)
    );
    if !options.include_shared {
        let states = store.readable_states()?;
        let alias_protected = alias_protected_branches(&cwd, &walked.branch, targets, &states);
        protect_shared(
            &cwd,
            targets,
            &alias_protected,
            &walked,
            walked.mapping.keys(),
            options.retag,
        )?;
    }
    let outcome = complete(ctx, store, walked, sign, options.dry_run, options.retag)?;
    Ok(SyncTrailersResult {
        exit_code: outcome.exit_code,
        projected,
        rewritten_commits: outcome.rewritten_commits,
        new_head: outcome.new_head,
        rewrite_event_id: outcome.rewrite_event_id,
    })
}

/// Edit the trailers of this branch's commit messages, carrying every
/// recorded revision forward.
///
/// A commit the edit did not reach, sitting under nothing the edit reached,
/// is left exactly as it is: no new object, and no entry in the map. That is
/// what separates this from re-signing, where every commit in range is
/// recreated because the one below it was.
///
/// The per-commit edits read each message as the commit carries it and apply
/// first; `--drop` then removes keys from the result, and `--append` adds
/// lines last. With `--sync`, projected contribution trailers for the open
/// change on this branch are computed and appended across `target..head`.
pub fn trailers(ctx: &Ctx, args: TrailerArgs) -> Result<i32> {
    if args.sync && (!args.edits.is_empty() || !args.drop.is_empty()) {
        bail!("--sync cannot be combined with --edits or --drop");
    }
    // An appended role line is a fresh write: a value that is no fresh
    // coordinate is refused before any commit is read, let alone recreated.
    if let Some(issue) =
        crate::trailers::first_unrecordable_role(&args.append, ctx.session.as_deref())
    {
        bail!(
            "--append \"{}: {}\": {}; write a fresh coordinate or omit the line",
            issue.key,
            issue.value,
            issue.detail
        );
    }
    // Everything an edit file says by itself is judged here for the same
    // reason: the format, and whether a replacement is a coordinate.
    let mut edits = Vec::new();
    for path in &args.edits {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read edits file {}", path.display()))?;
        edits.extend(crate::trailers::parse_edits(
            &text,
            &path.display().to_string(),
            ctx.session.as_deref(),
        )?);
    }
    let cwd = ctx.cwd.clone();
    let store = ctx.store()?;
    let _slot_use = crate::slots::exclusive_in(&ctx.cwd)?;
    let branch = match open(ctx, &store)? {
        Opened::Finished(code) => return Ok(code),
        Opened::Branch(branch) => branch,
    };
    let states = ctx.load_all_states(&store)?;
    let targets: BTreeSet<String> = states
        .values()
        .filter(|state| state.branch == branch)
        .map(|state| state.target_branch.clone())
        .collect();
    if args.sync {
        let open_changes: Vec<&ChangeState> = states
            .values()
            .filter(|state| !state.is_closed() && state.branch == branch)
            .collect();
        let state = match open_changes.as_slice() {
            [state] => *state,
            [] => bail!(
                "--sync requires checking out an open change's branch (no open change tracks {branch})"
            ),
            many => bail!(
                "multiple open changes track {branch} ({}); cannot infer which change to sync",
                many.iter()
                    .map(|state| state.change_id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        };
        let result = sync_change_trailers(
            ctx,
            &store,
            state,
            &targets,
            &SyncTrailersOptions {
                from: args.from.as_deref(),
                extra_append: &args.append,
                include_shared: args.include_shared,
                key: args.key.as_deref(),
                dry_run: args.dry_run,
                no_sign: args.no_sign,
                retag: args.retag,
            },
        )?;
        return Ok(result.exit_code);
    }
    let head = gitio::branch_head(&cwd, &branch)?;
    let from = gitio::rev_parse(
        &cwd,
        args.from
            .as_deref()
            .context("--from is required unless --sync is given")?,
    )?;
    let range = gitio::commits_from(&cwd, &from, &head)?;
    if range.is_empty() {
        bail!("{from} is not an ancestor of {branch}");
    }

    // What the edits make of each commit they name, found before any commit
    // is recreated so that one that cannot be applied leaves nothing behind.
    let edited = apply_edits(&cwd, &edits, &range, &branch, &from)?;
    if args.dry_run {
        for edit in &edits {
            println!(
                "{} {} {} -> {}",
                short(&edit.commit),
                edit.action.as_str(),
                edit.old,
                edit.new
            );
        }
    }

    let sign = (!args.no_sign).then_some(args.key.as_deref());
    let mut walked = Walked::over(&range, branch, from, head, "arc rewrite trailers", true);
    walked.reason = edit_reason(&args, edits.len(), &walked.branch, &walked.from);
    let revisions: Vec<_> = range.iter().map(String::as_str).collect();
    for (old, mut commit) in range.iter().zip(gitio::read_commits(&cwd, &revisions)?) {
        let named = edited.get(old).unwrap_or(&commit.message);
        let message = crate::trailers::edit(named, &args.drop, &args.append);
        let parents = map_parents(&cwd, old, &commit.parents, &walked.mapping)?;
        // Nothing to say differently and nowhere else to say it from: this is
        // the commit it already is, and recreating it would sign a fresh
        // object and record a move nothing asked for.
        if message == commit.message && parents == commit.parents {
            continue;
        }
        commit.message = message;
        commit.parents = parents;
        walked.recreated(&cwd, old, &commit, sign)?;
    }
    if !args.include_shared {
        let alias_protected = alias_protected_branches(&cwd, &walked.branch, &targets, &states);
        protect_shared(
            &cwd,
            &targets,
            &alias_protected,
            &walked,
            walked.mapping.keys(),
            args.retag,
        )?;
    }
    Ok(complete(ctx, &store, walked, sign, args.dry_run, args.retag)?.exit_code)
}

/// Each commit the edits name, with the message the edits make of it.
///
/// An edit has to name a commit of the range, and the range's own commits are
/// the only ones a rewrite recreates: a commit below it would be an edit to
/// history this run does not touch.
fn apply_edits(
    cwd: &Path,
    edits: &[crate::trailers::LineEdit],
    range: &[String],
    branch: &str,
    from: &str,
) -> Result<BTreeMap<String, Vec<u8>>> {
    let in_range: BTreeSet<&str> = range.iter().map(String::as_str).collect();
    let mut by_commit: BTreeMap<&str, Vec<&crate::trailers::LineEdit>> = BTreeMap::new();
    for edit in edits {
        if !in_range.contains(edit.commit.as_str()) {
            bail!(
                "{}: {} is not in the range {}..{branch} this rewrite recreates",
                edit.origin,
                edit.commit,
                short(from)
            );
        }
        by_commit.entry(&edit.commit).or_default().push(edit);
    }
    let mut edited = BTreeMap::new();
    let revisions: Vec<_> = by_commit.keys().copied().collect();
    for ((commit, named), read) in by_commit
        .into_iter()
        .zip(gitio::read_commits(cwd, &revisions)?)
    {
        edited.insert(
            commit.to_string(),
            crate::trailers::edit_lines(&read.message, &named)?,
        );
    }
    Ok(edited)
}

/// Branches that must never qualify for a namespaced tracking-ref alias
/// exemption: the change's targets, every recorded change's target branch,
/// configured `replica.protected_targets`, and standard trunk names (`master`,
/// `main`). If policy cannot be loaded, `branch` itself is marked protected so
/// alias exemption fails closed.
fn alias_protected_branches(
    cwd: &Path,
    branch: &str,
    targets: &BTreeSet<String>,
    states: &BTreeMap<String, ChangeState>,
) -> BTreeSet<String> {
    let mut protected: BTreeSet<String> = targets.iter().cloned().collect();
    protected.insert("master".to_string());
    protected.insert("main".to_string());
    for state in states.values() {
        protected.insert(
            state
                .target_branch
                .trim_start_matches("refs/heads/")
                .to_string(),
        );
        if let Some(target) = state
            .closure
            .as_ref()
            .and_then(|closure| closure.target_branch.as_deref())
        {
            protected.insert(target.trim_start_matches("refs/heads/").to_string());
        }
    }
    match crate::policy::load(cwd) {
        Ok(loaded) => {
            for target in &loaded.replica.protected_targets {
                protected.insert(target.trim_start_matches("refs/heads/").to_string());
            }
        }
        Err(_) => {
            protected.insert(branch.to_string());
        }
    }
    protected
}

fn collect_protected_remote_refs(
    cwd: &Path,
    branch: &str,
    targets: &BTreeSet<String>,
    alias_protected: &BTreeSet<String>,
    target_upstreams: &BTreeSet<String>,
    protected: &mut BTreeMap<String, String>,
    mut target_protected: Option<&mut BTreeMap<String, String>>,
) -> Result<()> {
    let fetches = gitio::FetchMap::read(cwd)?;
    for (reference, tip) in gitio::list_refs(cwd, "refs/remotes/")? {
        let ownership = fetches.classify_remote_ref(&reference, branch, alias_protected);
        let target_ref = target_upstreams.contains(&reference)
            || match &ownership {
                gitio::RemoteRefOwnership::DirectOwn
                | gitio::RemoteRefOwnership::ProvenNamespacedOwn { .. } => targets.contains(branch),
                gitio::RemoteRefOwnership::Other { mapped_branches } => {
                    mapped_branches.iter().any(|name| targets.contains(name))
                }
            };
        let own_ref = matches!(
            ownership,
            gitio::RemoteRefOwnership::DirectOwn
                | gitio::RemoteRefOwnership::ProvenNamespacedOwn { .. }
        );
        if target_ref {
            if let Some(ref mut target_map) = target_protected {
                target_map.insert(reference.clone(), tip.clone());
            }
        }
        if target_ref || !own_ref {
            protected.insert(reference, tip);
        }
    }
    Ok(())
}

fn protect_shared<'a>(
    cwd: &Path,
    targets: &BTreeSet<String>,
    alias_protected: &BTreeSet<String>,
    walked: &Walked,
    commits: impl Iterator<Item = &'a String>,
    retag: bool,
) -> Result<()> {
    let branch = &walked.branch;
    let candidates: Vec<&str> = commits.map(String::as_str).collect();
    if candidates.is_empty() {
        return Ok(());
    }
    let mut protected: BTreeMap<String, String> = gitio::local_refs(cwd)?
        .into_iter()
        .filter(|reference| {
            reference.name.starts_with("refs/heads/")
                && reference.name != format!("refs/heads/{branch}")
        })
        .map(|reference| (reference.name, reference.commit))
        .collect();
    let mut target_protected = BTreeMap::new();
    let mut target_upstreams = BTreeSet::new();
    for target in targets {
        if let Some((_, reference)) = gitio::branch_upstream(cwd, target)? {
            target_upstreams.insert(reference);
        }
        let reference = format!("refs/heads/{target}");
        let tip = gitio::branch_head(cwd, target)?;
        target_protected.insert(reference.clone(), tip.clone());
        protected.insert(reference, tip);
    }
    collect_protected_remote_refs(
        cwd,
        branch,
        targets,
        alias_protected,
        &target_upstreams,
        &mut protected,
        Some(&mut target_protected),
    )?;
    if protected.is_empty() {
        return Ok(());
    }
    let tips: Vec<&str> = protected.values().map(String::as_str).collect();
    let exclusive = gitio::rev_list_excluding(cwd, &candidates, &tips)?;
    let Some(commit) = candidates
        .iter()
        .find(|commit| !exclusive.contains(**commit))
    else {
        return Ok(());
    };
    let containing = gitio::git(
        cwd,
        &[
            "for-each-ref",
            &format!("--contains={commit}"),
            "--format=%(refname)",
            "refs/heads/",
            "refs/remotes/",
        ],
    )?;
    let refs: Vec<&str> = containing
        .lines()
        .filter(|name| protected.contains_key(*name))
        .collect();
    if refs.is_empty() {
        bail!("protected refs changed during shared-history checking; retry the rewrite");
    }
    let target_notice = if target_protected.is_empty() {
        String::new()
    } else {
        let tips: Vec<&str> = target_protected.values().map(String::as_str).collect();
        let outside_targets = gitio::rev_list_excluding(cwd, &candidates, &tips)?;
        let shared: Vec<&str> = candidates
            .iter()
            .copied()
            .filter(|commit| !outside_targets.contains(*commit))
            .collect();
        if shared.is_empty() {
            String::new()
        } else {
            format!(
                "; protected target commits: {}; target refs: {}",
                shared.join(", "),
                target_protected
                    .keys()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
    };
    let planned = plan_ref_moves(cwd, branch, &walked.from, &walked.mapping, retag)?;
    let mut moves: Vec<String> = planned
        .moves
        .iter()
        .map(|(name, moved)| format!("{name}: {} → {}", moved.old, moved.new))
        .collect();
    if let Some(Some(new)) = walked.mapping.get(&walked.head) {
        moves.push(format!("refs/heads/{branch}: {} → {new}", walked.head));
    }
    moves.extend(
        planned
            .retags
            .iter()
            .map(|tag| format!("{}: re-point tag onto {}", tag.name, tag.target)),
    );
    let effects = if moves.is_empty() {
        "no refs would move".to_string()
    } else {
        format!("refs this range would move:\n  {}", moves.join("\n  "))
    };
    let permission = if walked.explicit_from {
        format!("--include-shared --from {}", walked.from)
    } else {
        "--include-shared".to_string()
    };
    bail!(
        "refusing to recreate {commit}: reachable from {}; to permit exactly this range, \
        repeat the same `{}` command with {permission}{target_notice}; {effects}",
        refs.join(", "),
        walked.tool
    );
}

/// What a trailer rewrite did, for the record it leaves: which keys went,
/// how many lines arrived, and over what.
fn edit_reason(args: &TrailerArgs, lines: usize, branch: &str, from: &str) -> String {
    let mut edits: Vec<String> = Vec::new();
    if lines > 0 {
        edits.push(format!("edited {}", plural(lines, "line")));
    }
    if !args.drop.is_empty() {
        edits.push(format!("dropped {}", args.drop.join(", ")));
    }
    if !args.append.is_empty() {
        edits.push(format!("appended {}", plural(args.append.len(), "line")));
    }
    format!("{}, on {branch} from {}", edits.join(", "), short(from))
}

/// The branch a rewrite is to run on, or the exit code of the unfinished one
/// that was finished instead.
enum Opened {
    Branch(String),
    Finished(i32),
}

/// Where every rewrite starts: the branch it runs on, an unfinished rewrite
/// finished before another is begun, and a worktree with nothing in it to
/// strand.
fn open(ctx: &Ctx, store: &Store) -> Result<Opened> {
    let branch = gitio::current_branch(&ctx.cwd)?
        .context("HEAD is detached; check out the branch whose history is being rewritten")?;
    // An interrupted rewrite is finished rather than repeated. Repeating it
    // recreates the same commits with fresh signatures, so the map would name
    // a second successor for every commit the first run already moved a ref
    // onto — a record that contradicts itself about every commit in range.
    //
    // This comes before the cleanliness check because an interruption after
    // the refs moved leaves the index describing the commit the branch moved
    // off, which reads as a worktree full of edits.
    if let Some(intent) = store.rewrite_intent()? {
        return Ok(Opened::Finished(resume(ctx, store, &branch, &intent)?));
    }
    // A rewrite that moved the branch out from under uncommitted work would
    // leave the operator holding a diff against a commit that no longer
    // exists.
    if !gitio::is_clean(&ctx.cwd)? {
        bail!(
            "the worktree has uncommitted changes; commit the work in progress or copy it aside first"
        );
    }
    Ok(Opened::Branch(branch))
}

/// One mode's walk, in the terms every mode's remainder is the same in: what
/// the walk considered, what it replaced, and what the record is to say.
struct Walked {
    branch: String,
    from: String,
    explicit_from: bool,
    head: String,
    /// How many commits the walk read, which is what "changed none of them"
    /// counts.
    considered: usize,
    mapping: BTreeMap<String, Option<String>>,
    /// Commits recreated with a header this module does not interpret, and
    /// which headers those were.
    carried: Vec<(String, Vec<String>)>,
    reason: String,
    tool: &'static str,
}

impl Walked {
    fn over(
        range: &[String],
        branch: String,
        from: String,
        head: String,
        tool: &'static str,
        explicit_from: bool,
    ) -> Self {
        Walked {
            branch,
            from,
            explicit_from,
            head,
            considered: range.len(),
            mapping: BTreeMap::new(),
            carried: Vec::new(),
            reason: String::new(),
            tool,
        }
    }

    /// Write one commit as the walk now has it, and record the move unless
    /// the object that came back is the object it started as.
    fn recreated(
        &mut self,
        cwd: &Path,
        old: &str,
        commit: &gitio::RawCommit,
        sign: Option<Option<&str>>,
    ) -> Result<()> {
        // `commit-tree` writes a fixed set of headers in a fixed order from
        // the parts it is given, so a commit whose header text it cannot
        // spell back — one carrying `mergetag`, one whose headers sit in
        // another order, one whose identity line has whitespace of its own —
        // is assembled here instead. The common case stays with
        // `commit-tree`, where Git makes the signature itself.
        let new = if commit.commit_tree_writes_it_back() {
            gitio::commit_tree_as(cwd, commit, sign)?
        } else {
            let fields = commit.extra_header_fields();
            if !fields.is_empty() {
                self.carried.push((old.to_string(), fields));
            }
            gitio::write_commit_object(cwd, commit, sign)?
        };
        // A commit whose parents and content are unchanged and which gained no
        // signature is the commit it started as. Recording that as a rewrite
        // would claim a move that did not happen.
        if new != old {
            self.mapping.insert(old.to_string(), Some(new));
        }
        Ok(())
    }
}

/// Outcome of completing a rewrite walk.
struct CompleteOutcome {
    exit_code: i32,
    rewritten_commits: usize,
    new_head: Option<String>,
    rewrite_event_id: Option<String>,
}

/// Everything a rewrite does once its commits exist: plan the ref moves,
/// report a dry run, write the intent, apply it, and say what happened.
///
/// This is the whole of a rewrite that has nothing to do with what the mode
/// changed about a commit, which is why every mode ends here: a second way to
/// move refs or record a map is a second set of answers to how an
/// interruption is finished.
fn complete(
    ctx: &Ctx,
    store: &Store,
    walked: Walked,
    sign: Option<Option<&str>>,
    dry_run: bool,
    retag: bool,
) -> Result<CompleteOutcome> {
    let cwd = ctx.cwd.clone();
    let Walked {
        branch,
        from,
        head,
        considered,
        mapping,
        carried,
        reason,
        tool,
        ..
    } = walked;
    for (old, fields) in &carried {
        println!(
            "carried through on {}: the {} header",
            short(old),
            fields.join(" header and the ")
        );
    }
    if mapping.is_empty() {
        println!(
            "recreating {} changed none of them",
            plural(considered, "commit")
        );
        return Ok(CompleteOutcome {
            exit_code: 0,
            rewritten_commits: 0,
            new_head: None,
            rewrite_event_id: None,
        });
    }

    let mut moves = plan_ref_moves(&cwd, &branch, &from, &mapping, retag)?;
    let retention = crate::retention::plan(&cwd, store, &mapping, &moves.moves)?;
    let new_head = mapping
        .get(&head)
        .and_then(|new| new.clone())
        .unwrap_or_else(|| head.clone());
    moves.moves.insert(
        format!("refs/heads/{branch}"),
        RefMove {
            old: head.clone(),
            new: new_head.clone(),
        },
    );
    if dry_run {
        let _repository_events = store.lock_repository_events()?;
        let event = history::prepare_mapping(
            ctx,
            store,
            mapping.clone(),
            reason,
            Some(tool.to_string()),
            moves.moves.clone(),
            retention.retain.clone(),
        )?;
        store.ensure_repository_event_allowed(&event)?;
        for (old, new) in &mapping {
            println!("{old} {}", new.as_deref().unwrap_or("dropped"));
        }
        println!(
            "{} would be rewritten; nothing was moved or recorded",
            plural(mapping.len(), "commit")
        );
        for (name, moved) in &moves.moves {
            println!("would move: {name} {} → {}", moved.old, moved.new);
        }
        for (name, commit) in &retention.retain {
            println!("would retain: {name} {commit}");
        }
        report_unretained(&retention.gone);
        // The tags are the half of a rewrite that is a decision rather than a
        // consequence, so a preview that stopped at the map would leave the
        // operator to run the real thing to find out what it does to a
        // release. No tag object is written to say it: the plan names the
        // commit each tag would be recreated on, which is what the decision
        // is about.
        for planned in &moves.retags {
            println!(
                "would re-point {}: tag object {} onto {}{}",
                planned.name,
                short(&planned.old),
                short(&planned.target),
                signature_note(sign.is_some(), planned.signed)
            );
        }
        for name in &moves.left {
            println!("would leave alone: {name}");
        }
        for name in &moves.stranded {
            println!("would strand: {name} sits on the replaced line");
        }
        return Ok(CompleteOutcome {
            exit_code: 0,
            rewritten_commits: mapping.len(),
            new_head: Some(new_head),
            rewrite_event_id: None,
        });
    }

    let retagged = write_retags(&cwd, &mut moves, sign)?;
    // The branch moves inside the same transaction as everything else. Moving
    // it last, on its own, is what leaves the refs arc keeps on one history
    // and the branch on another.
    let intent = RewriteIntent {
        schema_version: crate::model::SCHEMA_VERSION,
        branch: branch.clone(),
        from: from.clone(),
        reason,
        tool: Some(tool.to_string()),
        mapping: mapping.clone(),
        refs: moves.moves.clone(),
        retained: retention.retain.clone(),
        created_at: chrono::Utc::now(),
    };
    // Everything above only wrote objects nothing points at, which change
    // nothing about what the repository says. From here the rewrite becomes
    // visible, so what it is about to do is on disk first.
    let event_id = apply(ctx, store, &intent, true)?;

    println!(
        "{} rewritten on {branch}; head is now {}",
        plural(mapping.len(), "commit"),
        short(&new_head)
    );
    println!("{} moved", plural(intent.refs.len(), "ref"));
    report_ref_moves(&intent);
    report_unretained(&retention.gone);
    println!("rewrite recorded as {event_id}");
    for retag in &retagged {
        println!(
            "re-pointed {}: tag object {} is now {}{}",
            retag.name,
            short(&retag.old),
            short(&retag.new),
            signature_note(retag.signed, retag.was_signed)
        );
    }
    for name in &moves.left {
        println!("left alone: {name}");
    }
    // A stranded branch shares no commit with the branch it was cut from, so
    // every question that compares the two — how far behind it is, what
    // merging it would ship — has no answer until it is replayed. Saying which
    // branches and how to replay them is the difference between a rewrite the
    // operator finishes and one they discover half-done.
    for name in &moves.stranded {
        println!(
            "stranded: {name} sits on the replaced line; replay it with `git rebase --onto \
             {} {} {}`",
            short(&new_head),
            short(&from),
            name.trim_start_matches("refs/heads/")
        );
    }
    Ok(CompleteOutcome {
        exit_code: 0,
        rewritten_commits: mapping.len(),
        new_head: Some(new_head),
        rewrite_event_id: Some(event_id),
    })
}

/// What a tag recreation says about its signature: that it is made, or that
/// the original's could not be. An unsigned original recreated unsigned has
/// nothing to say.
fn signature_note(signs: bool, was_signed: bool) -> &'static str {
    match (signs, was_signed) {
        (true, _) => ", signed",
        (false, true) => ", unsigned because the rewrite signs nothing",
        (false, false) => "",
    }
}

/// Finish a rewrite an earlier run left half-applied.
///
/// The intent names every commit the rewrite produced, so nothing is
/// recreated: whatever remains is a ref to move, a map to record, or both.
fn resume(ctx: &Ctx, store: &Store, branch: &str, intent: &RewriteIntent) -> Result<i32> {
    if branch != intent.branch {
        bail!(
            "an unfinished rewrite of {} is on record; check that branch out to finish it, or \
             remove {}",
            intent.branch,
            store.rewrite_intent_path().display()
        );
    }
    println!(
        "finishing the rewrite of {} from {}, recorded {}",
        intent.branch,
        short(&intent.from),
        intent.created_at.to_rfc3339()
    );
    let event_id = apply(ctx, store, intent, false)?;
    report_ref_moves(intent);
    println!("rewrite recorded as {event_id}");
    Ok(0)
}

/// Apply an intent, from wherever it got to: move the refs that have not
/// moved, record the map unless it is recorded already, then drop the intent.
///
/// Answers with the event holding the map, whether this call recorded it or
/// an interrupted one already had.
fn apply(ctx: &Ctx, store: &Store, intent: &RewriteIntent, write_intent: bool) -> Result<String> {
    let cwd = &ctx.cwd;
    let _repository_events = store.lock_repository_events()?;
    // A commit the intent names has to still be here. Objects nothing points
    // at are pruned, and a map recorded over pruned successors would name
    // commits no reader can reach.
    let mut pruned: Vec<&str> = Vec::new();
    for successor in intent.mapping.values().flatten() {
        if !gitio::commit_exists(cwd, successor)? {
            pruned.push(successor);
        }
    }
    if !pruned.is_empty() {
        bail!(
            "{} of the commits this rewrite produced are no longer in this repository ({}); the \
             rewrite cannot be finished. Remove {} and run it again.",
            pruned.len(),
            pruned
                .iter()
                .take(3)
                .map(|revision| short(revision))
                .collect::<Vec<_>>()
                .join(", "),
            store.rewrite_intent_path().display()
        );
    }

    let mut pending: Vec<gitio::RefUpdate> = Vec::new();
    for (name, RefMove { old, new }) in &intent.refs {
        match gitio::fresh_read(|| gitio::ref_value(cwd, name))?.as_deref() {
            // Already where the rewrite is taking it, from a run that got
            // this far.
            Some(value) if value == new => {}
            Some(value) if value == old => pending.push(gitio::RefUpdate {
                name: name.clone(),
                old: old.clone(),
                new: new.clone(),
            }),
            // Something other than this rewrite decided where this ref
            // points. Choosing between that decision and the rewrite's is
            // not arc's to make.
            other => bail!(
                "{name} holds {}, which is neither what the rewrite read ({}) nor what it writes \
                 ({}); settle it by hand, then remove {}",
                other.map_or("nothing".to_string(), |value| short(value).to_string()),
                short(old),
                short(new),
                store.rewrite_intent_path().display()
            ),
        }
    }
    let pending_moves = pending.len();
    // The commits the rewrite replaces are held in the transaction that moves
    // the refs, so there is no instant at which a pin has moved off a commit
    // nothing else reaches.
    let (retentions, unheld) = crate::retention::creations(cwd, &intent.retained)?;
    for name in &unheld {
        eprintln!("warning: {name} is not created: its commit is no longer in this repository");
    }
    pending.extend(retentions);
    let recorded = recorded_as(store, intent)?;
    let event = if recorded.is_none() {
        let event = history::prepare_mapping(
            ctx,
            store,
            intent.mapping.clone(),
            intent.reason.clone(),
            intent.tool.clone(),
            intent.refs.clone(),
            intent.retained.clone(),
        )?;
        store.ensure_repository_event_allowed(&event)?;
        Some(event)
    } else {
        None
    };
    if write_intent {
        store.write_rewrite_intent(intent)?;
        interrupted_after("intent")?;
    }
    gitio::update_refs(cwd, &pending).with_context(|| {
        format!(
            "rewrite ref transaction failed; retain {} for recovery",
            store.rewrite_intent_path().display()
        )
    })?;
    interrupted_after("refs")?;

    let event_id = match event {
        None => recorded.context("rewrite event disappeared")?,
        Some(mut event) => {
            let publication = super::pause_until_released("ARC_REWRITE_PAUSE")
                .and_then(|()| store.append_local_repository_event(&mut event))
                .and_then(|()| interrupted_after("record"));
            if let Err(error) = publication {
                match store.repository_event_is_published(&event) {
                    Ok(false) => {
                        let rollback: Vec<_> = pending
                            .iter()
                            .map(|moved| gitio::RefUpdate {
                                name: moved.name.clone(),
                                old: moved.new.clone(),
                                new: moved.old.clone(),
                            })
                            .collect();
                        gitio::update_refs(cwd, &rollback).with_context(|| format!(
                            "rewrite publication failed ({error:#}); refs could not be restored; \
                             retain {} for recovery", store.rewrite_intent_path().display()))?;
                        let effects = if pending_moves == 0 {
                            "no ref moves were made by this attempt; refs remain applied from a previous attempt"
                        } else if pending_moves == intent.refs.len() {
                            "ref moves from this attempt were restored"
                        } else {
                            "ref moves from this attempt were restored; refs already applied by a previous attempt remain applied"
                        };
                        return Err(error.context(format!(
                            "rewrite was not recorded; {effects}; retain {} and run `arc history rewrite sign` \
                             in a checkout of {} to finish", store.rewrite_intent_path().display(), intent.branch)));
                    }
                    Ok(true) => return Err(error.context(format!(
                        "rewrite event {} is published and refs are applied; retain {} and retry to finish",
                        event.event_id, store.rewrite_intent_path().display()))),
                    Err(inspection) => return Err(error.context(format!(
                        "rewrite publication is uncertain ({inspection:#}); refs are applied; \
                         retain {} for recovery", store.rewrite_intent_path().display()))),
                }
            }
            println!(
                "history rewrite recorded: {} revisions",
                intent.mapping.len()
            );
            event.event_id.clone()
        }
    };
    // The branch moved under the checkout, whose index still describes the
    // commit it moved off. Nothing about the tree changed, so this only
    // teaches the index which commit it is looking at when that branch is
    // checked out here.
    let branch_ref = format!("refs/heads/{}", intent.branch);
    if gitio::current_branch(cwd)?.as_deref() == Some(intent.branch.as_str()) {
        if let Some(new_head) = intent.refs.get(&branch_ref) {
            gitio::git(cwd, &["reset", "--mixed", "--quiet", &new_head.new]).with_context(
                || {
                    format!(
                        "rewrite {event_id} is recorded and refs are applied; \
                    index refresh failed; retry using {}",
                        store.rewrite_intent_path().display()
                    )
                },
            )?;
        }
    }
    store.clear_rewrite_intent().with_context(|| format!(
        "rewrite {event_id} is recorded and refs are applied; intent cleanup failed; retry to finish"))?;
    Ok(event_id)
}

fn report_ref_moves(intent: &RewriteIntent) {
    for (name, moved) in &intent.refs {
        println!("moved: {name} {} → {}", moved.old, moved.new);
    }
    if !intent.retained.is_empty() {
        println!("{} retained", plural(intent.retained.len(), "commit"));
    }
    for (name, commit) in &intent.retained {
        println!("retained: {name} {commit}");
    }
}

/// Cited commits the rewrite replaces that this repository no longer holds:
/// nothing can keep an object that is gone, and saying so is what separates a
/// rewrite that retained everything from one that retained what survived.
pub(super) fn report_unretained(gone: &[crate::retention::Cited]) {
    for cited in gone {
        println!(
            "not retained: {} ({} of {}) is not in this repository",
            short(&cited.commit),
            cited.what,
            cited.change_id
        );
    }
}

/// The event already holding this intent's map, if an interrupted run
/// recorded it. Recording it a second time would put two events on record
/// claiming one rewrite.
pub(super) fn recorded_as(store: &Store, intent: &RewriteIntent) -> Result<Option<String>> {
    let read = store.read()?;
    Ok(
        crate::rewrite::active_assertions(read.repository_events()?, read.scope()?)?
            .into_iter()
            .find(|event| {
                matches!(
                    &event.payload,
                    Payload::HistoryRewritten { mapping, .. } if mapping == &intent.mapping
                )
            })
            .map(|event| event.event_id.clone()),
    )
}

/// A fault the test suite injects to stop a rewrite between two of its
/// phases, so the resume path is exercised on a repository a real
/// interruption could have left. Unset, which is every run that is not a
/// test, this does nothing.
fn interrupted_after(phase: &str) -> Result<()> {
    if std::env::var("ARC_REWRITE_INTERRUPT").as_deref() == Ok(phase) {
        bail!("interrupted after {phase} by ARC_REWRITE_INTERRUPT");
    }
    Ok(())
}

/// The oldest commit that is not signed by the key being signed with.
///
/// `G` and `U` are Git's letters for a good signature; both mean a signature
/// arc can read a key off. Anything else — no signature, one that cannot be
/// checked, one from a revoked or expired key — is a commit to recreate.
/// Without a named key, the newest signature's key is the one to match: the
/// point is one key over the whole history, and the key in use is the one Git
/// most recently signed with.
fn oldest_unsigned(survey: &[(String, String, String)], key: Option<&str>) -> Option<String> {
    let wanted = key
        .map(|key| key.trim_end_matches('!').to_string())
        .or_else(|| {
            survey
                .iter()
                .find(|(_, verification, _)| is_good(verification))
                .map(|(_, _, signer)| signer.clone())
        });
    // The survey is newest first, so the last row that needs signing is the
    // oldest commit that does.
    survey
        .iter()
        .rfind(|(_, verification, signer)| match &wanted {
            // A key that signed nothing in this history cannot be matched
            // against, so every commit is one to sign.
            Some(wanted) => !is_good(verification) || !same_key(signer, wanted),
            None => true,
        })
        .map(|(commit, _, _)| commit.clone())
}

/// Whether Git read a signature it could check.
fn is_good(verification: &str) -> bool {
    matches!(verification, "G" | "U")
}

/// Whether two spellings name one key.
///
/// A key is named by its fingerprint, by a long id, or by a short one, and
/// each shorter form is a suffix of the longer. Git reports whichever the
/// signature carries, which is rarely the spelling the operator typed, so
/// demanding they match exactly would re-sign a history that is already
/// signed by the requested key — and gpg produces a different signature every
/// time, so that rewrite would look like progress and never converge.
fn same_key(left: &str, right: &str) -> bool {
    let (left, right) = (left.to_ascii_uppercase(), right.to_ascii_uppercase());
    !left.is_empty() && !right.is_empty() && (left.ends_with(&right) || right.ends_with(&left))
}

/// Each parent as it stands after the rewrite.
///
/// A parent outside the range keeps its identity, which is what makes the
/// range a range. A parent that is neither rewritten nor still a commit here
/// cannot be carried forward at all, and a rewrite that picked something is
/// guessing at ancestry.
fn map_parents(
    cwd: &Path,
    commit: &str,
    parents: &[String],
    mapping: &BTreeMap<String, Option<String>>,
) -> Result<Vec<String>> {
    parents
        .iter()
        .map(|parent| match mapping.get(parent) {
            Some(Some(new)) => Ok(new.clone()),
            Some(None) => bail!(
                "{} is a parent of {} and the rewrite dropped it; the ancestry cannot be rebuilt",
                short(parent),
                short(commit)
            ),
            None if gitio::commit_exists(cwd, parent)? => Ok(parent.clone()),
            None => bail!(
                "{} is a parent of {} and is not a commit in this repository; the ancestry \
                 cannot be rebuilt",
                short(parent),
                short(commit)
            ),
        })
        .collect()
}

/// Which refs a rewrite moves, and which it reports instead.
struct RefMoves {
    /// Every ref that moves, refname to the values it moves between. The
    /// branch being rewritten is added by the caller, so the plan and the
    /// transaction that applies it are the same set.
    moves: BTreeMap<String, RefMove>,
    /// Refs naming a rewritten commit that arc will not move, each with why.
    left: Vec<String>,
    /// Branches whose own commits sit on top of the rewritten range, so
    /// moving the ref would not help: they need replaying.
    stranded: Vec<String>,
    /// Annotated tags to recreate on the commit that replaced their target.
    retags: Vec<PlannedRetag>,
}

/// One annotated tag a rewrite is to recreate, as the plan knows it: the tag
/// object the ref names, the commit it is to name instead, and whether it
/// carried a signature.
struct PlannedRetag {
    name: String,
    old: String,
    target: String,
    signed: bool,
}

/// One annotated tag recreated on a rewritten commit.
struct Retag {
    name: String,
    /// The tag object the ref named, and the one it is to name.
    old: String,
    new: String,
    /// Whether the new object is signed, which is whether the rewrite signs.
    signed: bool,
    /// Whether the original carried a signature. A signature covers the tag
    /// object it sits on, so the new object's is made afresh or is absent.
    was_signed: bool,
}

/// Every ref that points at a rewritten commit, and what becomes of it.
///
/// arc's own refs pin evidence — reviewed patchset heads, evaluated trees,
/// synthesized merges — and evidence that stops being reachable stops being
/// evidence, so they all move, except the retention refs that exist to hold
/// what a rewrite replaced. Branches and tags move too, since a rewrite
/// nobody's branch survived is a rewrite that stranded the work.
///
/// An annotated tag is re-pointed only when asked for: re-pointing one means
/// writing a new tag object, which is a decision about somebody's release
/// rather than a consequence of rewriting a branch. Left alone, it keeps
/// naming the commit it named, which is on the line the rewrite replaced.
///
/// Nothing here writes an object, so a rewrite can be described before it is
/// performed. The tag objects a re-pointing needs are written by
/// [`write_retags`], in the phase that is allowed to change what the
/// repository holds.
fn plan_ref_moves(
    cwd: &Path,
    branch: &str,
    from: &str,
    mapping: &BTreeMap<String, Option<String>>,
    retag: bool,
) -> Result<RefMoves> {
    let mut moves = RefMoves {
        moves: BTreeMap::new(),
        left: Vec::new(),
        stranded: Vec::new(),
        retags: Vec::new(),
    };
    let successor = |old: &str| mapping.get(old).and_then(|new| new.clone());
    for (name, value) in gitio::list_refs(cwd, "refs/arc/")? {
        // A retention ref holds a commit because a rewrite replaced it. Moving
        // it onto its successor would give the commit up a second time.
        if name.starts_with(gitio::RETAINED_PREFIX) {
            continue;
        }
        if let Some(new) = successor(&value) {
            moves.moves.insert(name, RefMove { old: value, new });
        }
    }
    let branch_ref = format!("refs/heads/{branch}");
    for reference in gitio::local_refs(cwd)? {
        let gitio::LocalRef {
            name,
            object,
            kind,
            commit,
        } = reference;
        if name == branch_ref {
            continue;
        }
        // An annotated tag names its commit through its own object, so the
        // commit it leads to is what the map answers for.
        let Some(new) = successor(&commit) else {
            // A branch with commits of its own on top of the range has a tip
            // the rewrite never reached, so there is no successor to move it
            // to. Its commits are still built on the line that was replaced,
            // and only replaying them onto the new one reunites the two.
            if kind == "commit" && gitio::is_ancestor(cwd, from, &commit).unwrap_or(false) {
                moves.stranded.push(name);
            }
            continue;
        };
        if kind == "commit" {
            moves.moves.insert(name, RefMove { old: object, new });
        } else if retag {
            moves.retags.push(PlannedRetag {
                name,
                signed: gitio::read_tag(cwd, &object)?.signed,
                old: object,
                target: new,
            });
        } else {
            moves.left.push(format!(
                "{name} is an annotated tag naming a replaced commit; `git describe` and the \
                 changelog projection have no release boundary until it is re-pointed, which \
                 `--retag` does"
            ));
        }
    }
    Ok(moves)
}

/// Recreate each planned tag on the commit that replaced its target, and add
/// the ref move that names the object written for it.
///
/// The tag name, message, tagger and date are the original's, so the only
/// thing a new object says differently is which commit it names and its
/// signature. A signature covers the object it sits on, so none carries over:
/// every tag is signed afresh by the key the commits are signed with, whether
/// or not the original was. A rewrite that signs nothing writes unsigned tags,
/// and dropping a signature is reported rather than passed off as the tag it
/// recreated.
///
/// The objects are written here and the refs moved later, alongside every
/// other ref: an unreferenced tag object changes nothing about what the
/// repository says, so a rewrite that fails between the two leaves no tag
/// half-moved.
fn write_retags(
    cwd: &Path,
    moves: &mut RefMoves,
    sign: Option<Option<&str>>,
) -> Result<Vec<Retag>> {
    let mut written = Vec::new();
    for planned in &moves.retags {
        let mut tag = gitio::read_tag(cwd, &planned.old)?;
        tag.object = planned.target.clone();
        let retag = Retag {
            name: planned.name.clone(),
            old: planned.old.clone(),
            new: gitio::write_tag_object(cwd, &tag, sign)?,
            signed: sign.is_some(),
            was_signed: tag.signed,
        };
        moves.moves.insert(
            retag.name.clone(),
            RefMove {
                old: retag.old.clone(),
                new: retag.new.clone(),
            },
        );
        written.push(retag);
    }
    Ok(written)
}

fn plural(count: usize, noun: &str) -> String {
    match count {
        1 => format!("1 {noun}"),
        count => format!("{count} {noun}s"),
    }
}

fn short(revision: &str) -> &str {
    &revision[..revision.len().min(8)]
}
