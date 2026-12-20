use super::*;
use crate::context::shell_quote;
use crate::perf::Counted;
use crate::policy;
use crate::ExecutionRole;

#[allow(clippy::too_many_arguments)]
pub fn begin(
    ctx: &Ctx,
    slug: &str,
    title: Option<String>,
    profile: &str,
    target: Option<String>,
    base: Option<String>,
    branch: Option<String>,
    worktree: Option<Option<String>>,
    no_worktree: bool,
    slot: bool,
    adopt: Option<String>,
    blocked_by: Vec<String>,
    tags: Vec<String>,
    from_journal: Option<String>,
    plan: Option<String>,
    items: Vec<String>,
    from_fork: Option<String>,
    dangerous: bool,
    iterating: bool,
    review_rounds: Option<crate::model::ReviewRoundsArg>,
    final_round_max_lines: Option<std::num::NonZeroU64>,
    recovery_role: Option<&str>,
    planned_by: Vec<String>,
    orchestrated_by: Vec<String>,
) -> Result<()> {
    let contribution_roles = super::roles::assertions(ctx, planned_by, orchestrated_by)?;
    ids::validate_slug(slug)?;
    let from_journal = match plan {
        Some(plan_file) => {
            crate::journal::validate_plan_artifact(ctx, &plan_file)?;
            Some(plan_file)
        }
        None => from_journal,
    };
    if from_fork.is_some() && adopt.is_some() && base.is_none() {
        bail!(
            "--from-fork cannot be combined with --adopt without an explicit --base for recovery"
        );
    }
    let item_targets = super::progress::preflight_begin_items(ctx, &items)?;
    // If linked progress items carry `--from` source artifacts, propagate a
    // unique open actionable source as `--from-journal` when omitted, refuse
    // ambiguity across multiple distinct open actionable sources, or verify an
    // explicit `--from-journal` agrees with the items' sources.
    let sourced_items: Vec<(
        &super::progress::ItemTarget,
        &crate::journal::series::ItemSource,
    )> = item_targets
        .iter()
        .filter_map(|target| target.source_spec().map(|source| (target, source)))
        .collect();
    let from_journal = match (from_journal, sourced_items.is_empty()) {
        (Some(explicit), false) => {
            let mut distinct_refs: Vec<(String, String)> = Vec::new();
            for (target, item_source) in &sourced_items {
                let Some(item_ref) = super::progress::item_source_journal_ref(item_source)? else {
                    bail!(
                        "progress item {}:{} records source {item_source}, whose project is not \
                         registered; refusing --from-journal {explicit} because source identity \
                         cannot be verified",
                        target.series(),
                        target.item()
                    );
                };
                let mut already_seen = false;
                for (seen_ref, _) in &distinct_refs {
                    if crate::journal::same_artifact_reference(ctx, seen_ref, &item_ref)? {
                        already_seen = true;
                        break;
                    }
                }
                if !already_seen {
                    distinct_refs.push((item_ref, item_source.to_string()));
                }
            }
            let mut matches_any = false;
            for (item_ref, _) in &distinct_refs {
                if crate::journal::same_artifact_reference(ctx, &explicit, item_ref)? {
                    matches_any = true;
                    break;
                }
            }
            if !matches_any {
                if distinct_refs.len() == 1 {
                    bail!(
                        "--from-journal {explicit} differs from progress item source {}; \
                         pass the matching artifact or update the item's source with `arc progress source`",
                        distinct_refs[0].1
                    );
                }
                let listed = distinct_refs
                    .iter()
                    .map(|(_, shown)| shown.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                bail!(
                    "--from-journal {explicit} differs from progress item sources ({listed}); \
                     pass one of those artifacts or update the items' sources with `arc progress source`"
                );
            }
            Some(explicit)
        }
        (None, false) => {
            let mut open_actionable: Vec<(String, String)> = Vec::new();
            for (_, item_source) in &sourced_items {
                if let Some(item_ref) = super::progress::item_source_journal_ref(item_source)? {
                    if crate::journal::reference_is_open_actionable(ctx, &item_ref).unwrap_or(false)
                    {
                        let mut already_seen = false;
                        for (seen_ref, _) in &open_actionable {
                            if crate::journal::same_artifact_reference(ctx, seen_ref, &item_ref)? {
                                already_seen = true;
                                break;
                            }
                        }
                        if !already_seen {
                            open_actionable.push((item_ref, item_source.to_string()));
                        }
                    }
                }
            }
            match open_actionable.as_slice() {
                [] => None,
                [(item_ref, _)] => {
                    println!("from-journal: {item_ref} (from progress item source)");
                    Some(item_ref.clone())
                }
                many => {
                    let listed = many
                        .iter()
                        .map(|(_, shown)| shown.as_str())
                        .collect::<Vec<_>>()
                        .join(", ");
                    bail!(
                        "progress items carry distinct open actionable sources ({listed}); \
                         pass `--from-journal <file>` explicitly to choose which artifact to promote"
                    );
                }
            }
        }
        (explicit, true) => explicit,
    };
    // Promotion and item linking share one continuous transition lock set:
    // when `--from-journal` and `--item` live in different journals, both
    // transition locks are acquired in canonical path order and held through
    // revalidation, consumption, and item attachment.
    let transition_locks = crate::journal::lock_begin_transitions(
        ctx,
        from_journal.as_deref(),
        !item_targets.is_empty(),
    )?;
    // Revalidate every progress item's recorded link and source once both
    // transition locks are held so a concurrent `progress source` or `link`
    // edit cannot cause `begin` to promote one artifact and attach to another.
    for target in &item_targets {
        super::progress::revalidate_begin_item(ctx, target)?;
    }
    let targeted_series: Vec<&str> = item_targets
        .iter()
        .map(super::progress::ItemTarget::series)
        .collect();
    let inherited_contract =
        crate::journal::milestone::inherited_contract_for_series(ctx, &targeted_series)?;
    // Validate the journal source before writing anything: a bad
    // --from-journal must fail cleanly with no branch, worktree, or event.
    let journal_kind = from_journal
        .as_deref()
        .map(|filename| crate::journal::require_open_actionable(ctx, filename))
        .transpose()?;
    let journal_ref_digest = from_journal
        .as_deref()
        .map(|filename| crate::journal::artifact_digest(ctx, filename))
        .transpose()?;
    let store = ctx.store()?;
    ctx.ensure_declared_actor(&store)?;
    let blocked_by = blocked_by
        .iter()
        .map(|reference| store.resolve_change(reference))
        .collect::<Result<BTreeSet<_>>>()?
        .into_iter()
        .collect::<Vec<_>>();
    let tags = normalize_tags(tags)?;

    let explicit_target = target.is_some();
    let primary_branch = if explicit_target {
        None
    } else {
        gitio::primary_worktree_branch(&ctx.cwd)?
    };
    let primary_worktree = if primary_branch.is_some() {
        Some(gitio::primary_worktree(&ctx.cwd)?)
    } else {
        None
    };
    let mut open_change_branches: Vec<String> = Vec::new();
    let mut open_change_by_branch: BTreeMap<String, String> = BTreeMap::new();
    let mut open_change_worktrees: Vec<(PathBuf, String)> = Vec::new();
    let mut closed_in_place_target: Option<(String, String)> = None;
    let read = store.read()?;
    read.rewrites()?;
    for existing in read.change_ids()? {
        let events = read.events(&existing)?;
        let mut st = read.project(&events)?;
        crate::replica::localize_change(&store.repository_id, &events, &mut st);
        if st.is_closed() {
            let belongs_to_primary_in_place_change = primary_branch
                .as_deref()
                .is_some_and(|branch| st.branch == branch)
                && primary_worktree.as_deref().is_some_and(|worktree| {
                    st.worktree
                        .as_deref()
                        .is_some_and(|recorded| Path::new(recorded) == worktree)
                });
            if belongs_to_primary_in_place_change {
                closed_in_place_target = Some((existing, st.target_branch));
            }
            continue;
        }
        if st.slug == slug {
            bail!(
                "open change {existing} already uses slug {slug:?}; continue it or close it first"
            );
        }
        open_change_by_branch
            .entry(st.branch.clone())
            .or_insert_with(|| existing.clone());
        if let Some(worktree) = &st.worktree {
            open_change_worktrees.push((crate::config::resolved(Path::new(worktree)), existing));
        }
        open_change_branches.push(st.branch);
    }

    // Changes derive from the branch they intend to merge into. The default
    // is the primary worktree's branch, unless that checkout belongs to a
    // closed in-place change, whose recorded target remains authoritative.
    // Stacking on another open change requires an explicit --target.
    let target_branch = match target {
        Some(t) => t,
        None => match closed_in_place_target {
            Some((change_id, recorded_target)) => {
                if !gitio::branch_exists(&ctx.cwd, &recorded_target) {
                    bail!(
                        "closed in-place change {change_id} records target branch \
                         {recorded_target:?}, but it no longer exists; pass --target explicitly"
                    );
                }
                Some(recorded_target)
            }
            None => primary_branch.or(gitio::current_branch(&ctx.cwd)?),
        }
        .context("cannot determine a target branch (detached?); pass --target")?,
    };
    if !explicit_target && open_change_branches.contains(&target_branch) {
        bail!(
            "default target {target_branch:?} is another open change's branch; \
             pass --target explicitly to stack changes deliberately"
        );
    }
    let mut adopt = adopt;
    let mut auto_adopted_t3: Option<String> = None;
    let mut t3_note: Option<String> = None;
    let no_explicit_checkout_flag = worktree.is_none()
        && !slot
        && adopt.is_none()
        && !no_worktree
        && branch.is_none()
        && from_fork.is_none();
    if no_explicit_checkout_flag {
        if let Ok(top) = gitio::toplevel(&ctx.cwd) {
            if crate::host::t3::is_linked_worktree(&ctx.cwd, &top) {
                match gitio::current_branch(&ctx.cwd)? {
                    None => {
                        t3_note = Some(
                            "note: T3 worktree has a detached HEAD; pass --adopt <branch> or --no-worktree to track it in place"
                                .to_string(),
                        );
                    }
                    Some(current) if current == target_branch => {
                        t3_note = Some(format!(
                            "note: T3 worktree holds target branch {target_branch}; pass --no-worktree only if you intend to move this host checkout's branch"
                        ));
                    }
                    Some(current) => {
                        if let Some(owner_id) = open_change_by_branch.get(&current) {
                            t3_note = Some(format!(
                                "note: this checkout holds {owner_id}; run `arc catchup {owner_id}` to resume it"
                            ));
                        } else if super::fork::fork_slug_for_branch(&ctx.cwd, &current)?.is_none() {
                            auto_adopted_t3 = Some(current.clone());
                            adopt = Some(current);
                        }
                    }
                }
            }
        }
    }
    let checkout = if no_worktree {
        Some(crate::style::Checkout::InPlace)
    } else if worktree.is_some() {
        Some(crate::style::Checkout::Worktree)
    } else {
        None
    };
    let style = crate::style::resolved_style(
        &ctx.cwd,
        &target_branch,
        crate::style::StyleFlags {
            checkout,
            ..Default::default()
        },
    )?;
    // A declared pool is read only by a begin that may use it, so a
    // malformed file never blocks a begin that asks for no slot.
    let slot_declaration = if slot
        || (adopt.is_none()
            && worktree.is_none()
            && !no_worktree
            && style.checkout() == crate::style::Checkout::Worktree)
    {
        match gitio::toplevel(&ctx.cwd) {
            Ok(top) => crate::warm_worktree::slot_declaration(&top, slot)?,
            Err(_) if !slot && gitio::is_bare_common_repo(&ctx.cwd) => None,
            Err(error) => return Err(error),
        }
    } else {
        None
    };
    let slot_declaration = match slot_declaration {
        Some(declaration) if slot || declaration.default => Some(declaration),
        None if slot => bail!("--slot needs a [slots] pool declared in .arc/worktrees.toml"),
        _ => None,
    };
    let target_head = gitio::branch_head(&ctx.cwd, &target_branch)?;
    let _confinement = crate::confinement::Scope::at(&ctx.cwd, &target_head);
    // Read the promotion source before anything is created: a `--from-fork`
    // naming no fork refuses by name, and the record is the fork as it stood
    // at promotion rather than whatever it becomes while this runs.
    let fork_provenance = match &from_fork {
        Some(slug) => Some(super::fork::promotion_source(&ctx.cwd, slug, &target_head)?),
        None => None,
    };

    let change_id = ids::new_change_id(slug);
    let title = title.unwrap_or_else(|| slug.replace('-', " "));
    let base_from_target = base.is_none();
    let adopting = adopt.is_some();
    let mut worktree_owner_token = None;
    let mut worktree_admin = None;
    let mut slot_lease = None;

    let (branch_name, base_rev, worktree_path) = if let Some(adopted) = adopt {
        if !gitio::branch_exists(&ctx.cwd, &adopted) {
            bail!("--adopt branch {adopted:?} does not exist");
        }
        // A change on a fork's branch can be gated nowhere and merged
        // nowhere: the fork contract is unintegrated by intent, and
        // integration refuses that branch from every directory. Refuse the
        // opening rather than producing the state the refusal then explains.
        if let Some(fork) = super::fork::fork_slug_for_branch(&ctx.cwd, &adopted)? {
            bail!("{}", super::fork::promotion_refusal(&fork));
        }
        let branch_head = gitio::branch_head(&ctx.cwd, &adopted)?;
        let base_rev = match base {
            Some(b) => gitio::rev_parse(&ctx.cwd, &b)?,
            None => gitio::merge_base(&ctx.cwd, &target_head, &branch_head)?,
        };
        let wt = if no_worktree {
            let path = gitio::toplevel(&ctx.cwd)?;
            gitio::git(&ctx.cwd, &["checkout", "--no-overwrite-ignore", &adopted])?;
            Some(path.display().to_string())
        } else {
            gitio::worktree_for_branch(&ctx.cwd, &adopted)?.map(|p| p.display().to_string())
        };
        (adopted, base_rev, wt)
    } else {
        let branch_name = branch.unwrap_or_else(|| format!("{}{slug}", style.branch_prefix()));
        if let Some(fork) = super::fork::fork_slug_of_branch(&branch_name) {
            bail!("{}", super::fork::promotion_refusal(&fork));
        }
        if gitio::branch_exists(&ctx.cwd, &branch_name) {
            bail!("branch {branch_name:?} already exists; use --adopt {branch_name} to track it");
        }
        let base_rev = match base {
            Some(b) => gitio::rev_parse(&ctx.cwd, &b)?,
            None => target_head.clone(),
        };
        let wt = if let Some(declaration) = &slot_declaration {
            let root = crate::slots::declared_root(&ctx.cwd, declaration)?;
            if let Some(prefix) = ctx.excluded_by_sandbox(&root)? {
                bail!(
                    "slot pool {} is outside the sandbox at {}",
                    root.display(),
                    prefix.display()
                );
            }
            let pool = crate::slots::Pool::declared(&ctx.cwd, declaration)?;
            let leased = crate::slots::lease(
                &ctx.cwd,
                pool,
                declaration,
                &crate::slots::LeaseRequest {
                    wait_for_warm: true,
                    change_id: Some(&change_id),
                    branch: Some(&branch_name),
                    target: &base_rev,
                    actor: Some(&ctx.actor),
                    session: ctx.session.as_deref(),
                },
            )?;
            let path = crate::config::resolved(&leased.path);
            let open_change = open_change_worktrees
                .iter()
                .find(|(worktree, _)| *worktree == path)
                .map(|(_, change)| change.as_str());
            let reserved = (|| -> Result<_> {
                let cache = crate::warm_worktree::reserve_slot_cache(&ctx.cwd, &base_rev)?;
                if base_from_target
                    && gitio::fresh_branch_head(&ctx.cwd, &target_branch)? != base_rev
                {
                    bail!("target moved during slot allocation; retry begin");
                }
                // A different slot can become available while begin
                // waits for a warm. Recheck its previous holder.
                let open_change = match open_change {
                    Some(id) if !super::slots::holds_its_slot(&store.state(id)?) => None,
                    other => other,
                };
                Ok((cache, open_change))
            })();
            let (cache, open_change) = match reserved {
                Ok(reservation) => reservation,
                Err(error) => {
                    // Only our token has changed. No checkout or branch has
                    // been touched, so there is nothing to recover.
                    leased
                        .pool
                        .free(&leased.name, &leased.token)
                        .with_context(|| leased.kept())?;
                    return Err(error);
                }
            };
            if let Err(error) = leased.switch(&ctx.cwd, declaration, &base_rev, open_change, cache)
            {
                return Err(error.context(leased.kept()));
            }
            let path = leased.path.display().to_string();
            println!("slot: {} at {path}", leased.name);
            slot_lease = Some(leased);
            Some(path)
        } else if style.checkout() == crate::style::Checkout::InPlace {
            let path = gitio::toplevel(&ctx.cwd)?;
            // Git creates the branch only if the checkout succeeds, preserving
            // tracked, untracked, and ignored work or refusing an overwrite atomically.
            gitio::git(
                &ctx.cwd,
                &[
                    "checkout",
                    "--no-overwrite-ignore",
                    "-b",
                    &branch_name,
                    &base_rev,
                ],
            )?;
            Some(path.display().to_string())
        } else {
            gitio::create_branch(&ctx.cwd, &branch_name, &base_rev)?;
            let path = match worktree.flatten() {
                Some(p) => PathBuf::from(p),
                None => default_worktree_path(&ctx.cwd, slug)?,
            };
            if path.exists() {
                bail!("worktree path {} already exists", path.display());
            }
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("cannot create {}", parent.display()))?;
            }
            // What the filesystem has left is reported before the worktree
            // exists, whether or not the project declared a floor: the cost
            // of a checkout is spent at creation, and a filesystem that
            // fills up reports as success everywhere else.
            crate::worktree_usage::report_root_free(&path);
            warn_below_worktree_floor(&ctx.cwd, &path);
            gitio::add_worktree(&ctx.cwd, &path, &branch_name)?;
            let admin = gitio::worktree_admin_dir(&path)?;
            let owner_token = gitio::write_worktree_owner(&admin, &change_id)?;
            if let Err(error) = gitio::populate_worktree(&path) {
                let adopt = begin_adoption_recipe(
                    slug,
                    &branch_name,
                    &title,
                    &target_branch,
                    &base_rev,
                    profile,
                    dangerous,
                    iterating,
                    review_rounds,
                    final_round_max_lines,
                    &blocked_by,
                    &tags,
                    &items,
                    from_journal.as_deref(),
                    from_fork.as_deref(),
                    recovery_role,
                    ctx.on_behalf_of.as_deref(),
                );
                let mut recovery = gitio::worktree_population_error(&branch_name, &path, &adopt);
                if let Err(cleanup) = gitio::remove_worktree_owner(&admin, &change_id, &owner_token)
                {
                    recovery.push_str(&format!("owner record cleanup failed: {cleanup:#}\n"));
                }
                return Err(error.context(recovery));
            }
            worktree_owner_token = Some(owner_token);
            worktree_admin = Some((path.clone(), admin));
            Some(path.display().to_string())
        };
        (branch_name, base_rev, wt)
    };
    let stale_target = base_from_target
        .then(|| {
            let basis = if adopting {
                format!(
                    "change {change_id} is based on {}, the merge base of {branch_name} with the local target",
                    render::short_sha(&base_rev)
                )
            } else {
                format!("change {change_id} is based on the local target")
            };
            stale_target_warning(&ctx.cwd, &change_id, &basis, &target_branch, &target_head)
        })
        .flatten();

    /// Warn that creating this worktree adds to a filesystem running out of
    /// space, when the project declared a floor. A full disk does not announce
    /// itself: it fails as exit 0 elsewhere — empty reports, bare exit codes —
    /// which reads as nothing-to-do. The floor is advice, never a refusal; a
    /// project that declares none gets no warning and no opinion.
    fn warn_below_worktree_floor(cwd: &Path, worktree: &Path) {
        let policy = match gitio::toplevel(cwd)
            .ok()
            .and_then(|t| policy::load(&t).ok())
        {
            Some(policy) => policy,
            None => return,
        };
        let Some(floor) = policy.policy.worktree_free_floor_bytes else {
            return;
        };
        let Some(free) = free_bytes(worktree) else {
            return;
        };
        if free >= floor {
            return;
        }
        let sources = policy
            .sources
            .sources_for(&format!("policy.worktree_free_floor_bytes={floor}"));
        let source = if sources.is_empty() {
            "source unavailable".to_string()
        } else {
            sources.join(", ")
        };
        println!(
            "warning: {} free below the declared worktree floor of {}; \
         adding a worktree adds a full build to it — \
         existing ones are listed by `arc doctor`",
            crate::worktree_usage::human(free),
            crate::worktree_usage::human(floor)
        );
        println!("  policy source: {source}");
    }

    /// Bytes available on the filesystem holding `path`, via `df -kP`
    /// (portable, and correct on the mount that matters rather than the one
    /// that is free). The path may not exist yet — `begin` warns before
    /// creating the worktree — so the query lands on the nearest existing
    /// ancestor, which sits on the same mount unless an operator mounted into
    /// the worktree about to be created. A failed read is a silent omission:
    /// a convenience warning must never invent a number, and never block the
    /// worktree it reports on.
    fn free_bytes(path: &Path) -> Option<u64> {
        let probe = path.ancestors().find(|candidate| candidate.exists())?;
        #[allow(
            clippy::disallowed_methods,
            reason = "Arc reads filesystem space with a fixed utility and fixed arguments."
        )]
        let output = crate::child_command::command("df")
            .arg("-kP")
            .arg(probe)
            .counted_output()
            .ok()
            .filter(|output| output.status.success())?;
        let text = String::from_utf8_lossy(&output.stdout);
        let line = text.lines().nth(1)?;
        let columns: Vec<&str> = line.split_whitespace().collect();
        // POSIX df: Filesystem 512-blocks... with -P; column 4 is Available.
        columns
            .get(3)?
            .parse::<u64>()
            .ok()
            .map(|blocks| blocks * 1024)
    }

    if let Some((path, admin)) = &worktree_admin {
        if !gitio::worktree_admin_matches(&ctx.cwd, path, admin) {
            worktree_owner_token = None;
            eprintln!(
                "warning: worktree {} changed administrative identity during checkout; keeping all worktrees and recording no creation authority",
                path.display()
            );
        }
    }

    let checkout_host = if auto_adopted_t3.is_some() {
        Some("t3".to_string())
    } else if adopting {
        worktree_path.as_deref().and_then(|wt| {
            let path = Path::new(wt);
            crate::host::t3::is_linked_worktree(path, path).then(|| "t3".to_string())
        })
    } else {
        None
    };

    let mut ev = ctx.event(
        &store,
        &change_id,
        Payload::ChangeOpened {
            slug: slug.to_string(),
            title,
            profile: profile.to_string(),
            target_branch: target_branch.clone(),
            branch: branch_name.clone(),
            base: base_rev.clone(),
            worktree: worktree_path.clone(),
            worktree_created: worktree_owner_token.is_some(),
            worktree_owner_token,
            branch_created: Some(!adopting),
            checkout_host,
            blocked_by,
            tags,
            journal_ref: from_journal.clone(),
            journal_ref_digest,
            from_fork: fork_provenance.clone(),
            dangerous,
            inherited_brief_scaffold: inherited_contract.brief_scaffold.clone(),
            review_rounds: match review_rounds {
                Some(crate::model::ReviewRoundsArg::Count(n)) => Some(n),
                _ => None,
            },
            review_rounds_unlimited: matches!(
                review_rounds,
                Some(crate::model::ReviewRoundsArg::Unlimited)
            ),
            milestone_review_rounds: inherited_contract.review_rounds,
            final_round_max_lines,
            milestone_final_round_max_lines: inherited_contract.final_round_max_lines,
            inherited_must_read: inherited_contract.must_read.clone(),
        },
    )?;
    store.append_local_event(&mut ev)?;
    if let Some(leased) = &slot_lease {
        let mut event = ctx.event(
            &store,
            &change_id,
            Payload::SlotLeased {
                root: leased.pool.root.display().to_string(),
                slot: leased.name.clone(),
                path: leased.path.display().to_string(),
                token: leased.token.clone(),
            },
        )?;
        store
            .append_local_event(&mut event)
            .with_context(|| leased.kept())?;
        leased.recorded().with_context(|| leased.kept())?;
    }
    super::roles::append(
        ctx,
        &store,
        &change_id,
        &store.state(&change_id)?,
        contribution_roles,
        BTreeMap::new(),
    )?;
    if iterating {
        let mut event = ctx.event(
            &store,
            &change_id,
            Payload::IterationScopeSet { iterating: true },
        )?;
        store.append_local_event(&mut event)?;
    }

    // Advisory bridge to the journal, all best-effort: record a promotion in
    // another project's journal that holds the source, mark the source item
    // consumed, and narrate the opening if auto-log is enabled. None can fail
    // the authoritative change that already exists.
    let promotion = from_journal.as_deref().map(|reference| {
        let promotion = crate::journal::promotion_from(ctx, &store, &change_id, "journal_ref");
        if let Err(error) = crate::journal::record_foreign_promotion(ctx, reference, &promotion) {
            eprintln!("warning: could not record the promotion of {reference}: {error:#}");
        }
        promotion
    });
    if let Some(filename) = from_journal
        .as_ref()
        .filter(|_| journal_kind.as_deref() != Some("plan"))
    {
        if let Err(error) = crate::journal::consume_superseded_by_change(
            ctx,
            filename,
            &change_id,
            promotion.as_ref(),
            transition_locks
                .source_lock()
                .expect("from-journal promotion holds the source journal transition"),
        ) {
            eprintln!("warning: could not mark {filename} consumed: {error:#}");
        }
        // Thread the source's content into an initial brief so the change
        // starts with the resolution instead of an empty contract. Advisory:
        // a read or write failure warns but never unwinds the change that
        // already exists.
        match crate::journal::read_artifact_body(ctx, filename) {
            Ok(body) => {
                let seeded = format!(
                    "> Seeded from journal artifact `{filename}` by `begin --from-journal`.\n\n{}",
                    body.trim_end_matches('\n')
                );
                let mut event = ctx.event(
                    &store,
                    &change_id,
                    Payload::BriefRecorded {
                        title: Some(format!("Seeded from {filename}")),
                        body: seeded,
                        caused_by: Vec::new(),
                        base_revision: Some(base_rev.clone()),
                        acceptance_probes: Vec::new(),
                        plan_ref: None,
                        plan_slice: None,
                        plan_source: None,
                        must_read: Vec::new(),
                        scaffold: None,
                        required_sections: Vec::new(),
                        siblings_mode: None,
                        siblings: Vec::new(),
                    },
                )?;
                if let Err(error) = store.append_local_event(&mut event) {
                    eprintln!("warning: could not seed a brief from {filename}: {error:#}");
                }
            }
            Err(error) => {
                eprintln!("warning: could not read {filename} to seed a brief: {error:#}")
            }
        }
    }
    if !item_targets.is_empty() {
        let item_lock = transition_locks
            .item_lock()
            .expect("begin --item holds the item journal transition");
        if let Err(error) =
            super::progress::link_opened_many(ctx, &item_targets, &change_id, item_lock)
        {
            drop(transition_locks);
            let listed = item_targets
                .iter()
                .map(|target| format!("{}:{}", target.series(), target.item()))
                .collect::<Vec<_>>()
                .join(", ");
            let extra = item_targets[1..]
                .iter()
                .map(|target| format!(" --item {}:{}", target.series(), target.item()))
                .collect::<String>();
            let recovery = format!(
                "arc progress link {} {} {change_id}{extra}",
                item_targets[0].series(),
                item_targets[0].item()
            );
            bail!(
                "opened change {change_id} on branch {branch_name}, but failed to link progress \
                 item(s) ({listed}): {error:#}; link them explicitly with `{recovery}` or \
                 abandon the change with `arc close {change_id} --abandoned`"
            );
        }
    }
    drop(transition_locks);
    crate::journal::auto_log(ctx, slug, &format!("opened change {change_id}"));
    // Opening a change is the moment a directory provably becomes an arc
    // project, and the journal root is what makes projects enumerable. Record
    // the binding here rather than relying on someone also writing a note.
    if let Err(error) = crate::journal::register_project(ctx) {
        eprintln!("warning: could not register this project for cross-project views: {error:#}");
    }

    if let Some(provenance) = &fork_provenance {
        match worktree_path.as_deref() {
            Some(path) => carry_fork_work(Path::new(path), provenance)?,
            None => println!(
                "from-fork: no checkout was created; replay {}'s commits with \
                 `git cherry-pick {}..{}` in the change's checkout",
                provenance.slug, provenance.base, provenance.head
            ),
        }
        println!("from-fork: {} ({})", provenance.slug, provenance.branch);
        println!("fork-head: {}", provenance.head);
    }

    println!("change: {change_id}");
    println!("branch: {branch_name}");
    if let Some(wt) = worktree_path {
        println!("worktree: {wt}");
    }
    if let Some(adopted_branch) = &auto_adopted_t3 {
        println!(
            "adopted T3 worktree checkout on branch {adopted_branch} (pass --worktree for a separate arc checkout)"
        );
    }
    if let Some(note) = &t3_note {
        println!("{note}");
    }
    if gitio::is_bare_common_repo(&ctx.cwd) {
        let common = gitio::common_dir(&ctx.cwd)
            .map(|path| path.display().to_string())
            .unwrap_or_else(|_| "<bare-git-dir>".to_string());
        let work_tree = gitio::explicit_bare_checkout(&ctx.cwd)
            .map(|(_, tree)| tree.display().to_string())
            .unwrap_or_else(|| "<work-tree>".to_string());
        println!(
            "integration-route: bare repository — use `GIT_DIR={common} GIT_WORK_TREE={work_tree} arc integrate {change_id}` (when {target_branch} is HEAD with no tracked edits), or integrate manually and run `arc close {change_id} --assert-integrated <commit> --target-before {target_head}`"
        );
    }
    if let Some(scaffold) = &inherited_contract.brief_scaffold {
        println!("brief-scaffold: {scaffold}");
    }
    for locator in &inherited_contract.must_read {
        println!("must-read: {locator}");
    }
    if let Some(warning) = stale_target {
        eprint!("{warning}");
    }
    Ok(())
}

/// The warning for a change based on a target that lacks commits its
/// configured upstream holds, with `basis` saying which revision the change
/// took from that target. arc makes no network call: the upstream is the
/// ref the last fetch left, so this compares local refs only. A target level
/// with or ahead of its upstream, or tracking none, gets no warning, and a
/// failed read is a silent omission, since the warning is advice and never
/// blocks the change it reports on.
///
/// Strictly behind, the fix is a fast-forward: a merge in the checkout that
/// holds the target, or a fetch from the repository into a target nobody has
/// checked out, both of which refuse anything but a fast-forward. Diverged,
/// no fast-forward exists and reconciling is the operator's call.
fn stale_target_warning(
    cwd: &Path,
    change_id: &str,
    basis: &str,
    target: &str,
    target_head: &str,
) -> Option<String> {
    let (upstream, upstream_ref) = gitio::branch_upstream(cwd, target).ok()??;
    let upstream_head = gitio::rev_parse(cwd, &upstream_ref).ok()?;
    let (target_only, upstream_only) = gitio::divergence(cwd, target_head, &upstream_head).ok()?;
    if upstream_only == 0 {
        return None;
    }
    let commits = |count: usize| match count {
        1 => "1 commit".to_string(),
        count => format!("{count} commits"),
    };
    let target_at = format!("{target} at {}", render::short_sha(target_head));
    let upstream_at = format!("{upstream} at {}", render::short_sha(&upstream_head));
    let (standing, fix) = if target_only > 0 {
        (
            format!(
                "has diverged from its upstream {upstream_at} ({} ahead, {} behind)",
                commits(target_only),
                commits(upstream_only)
            ),
            format!("no fast-forward exists: reconcile {target} with {upstream}"),
        )
    } else {
        let fast_forward = match gitio::worktree_for_branch(cwd, target).ok()? {
            Some(checkout) => format!(
                "git -C {} merge --ff-only {}",
                shell_quote(&checkout.display().to_string()),
                shell_quote(&upstream)
            ),
            None => format!(
                "git fetch . {}",
                shell_quote(&format!("{upstream}:{target}"))
            ),
        };
        (
            format!(
                "is {} behind its upstream {upstream_at}",
                commits(upstream_only)
            ),
            format!("fast-forward the target: `{fast_forward}`"),
        )
    };
    Some(format!(
        "warning: target {target_at} {standing}; {basis}\n  {fix}\n  then replay the change onto it: `arc rebase {change_id}`\n"
    ))
}

/// Replay a fork's own commits onto the change that promotes it, in the
/// change's own checkout.
///
/// The change owns its patchset: no fork ref is merged, so every commit the
/// target would receive is one the change's own branch holds. A conflict
/// stops the promotion with the change open and the link recorded, and
/// nothing carried — the operator replays the range by hand rather than arc
/// choosing a resolution.
fn carry_fork_work(worktree: &Path, provenance: &crate::model::ForkProvenance) -> Result<()> {
    if provenance.base == provenance.head {
        println!(
            "from-fork: {} has no commits of its own to carry",
            provenance.slug
        );
        return Ok(());
    }
    let range = format!("{}..{}", provenance.base, provenance.head);
    if let Err(error) = gitio::git(worktree, &["cherry-pick", &range]) {
        let _ = gitio::git(worktree, &["cherry-pick", "--abort"]);
        bail!(
            "the fork's commits ({range}) do not apply cleanly, so nothing was carried: \
             {error}. The change is open with the promotion recorded; replay the range in \
             {} with `git cherry-pick {range}`",
            worktree.display()
        );
    }
    Ok(())
}

pub fn iterating(ctx: &Ctx, reference: &str, off: bool) -> Result<()> {
    let store = ctx.store()?;
    let (change_id, _transition, state) = locked_state(&store, reference)?;
    let iterating = !off;
    if state.iterating == iterating {
        println!("iterating: {iterating} (unchanged)");
        return Ok(());
    }
    let mut event = ctx.event(&store, &change_id, Payload::IterationScopeSet { iterating })?;
    store.append_local_event(&mut event)?;
    println!("iterating: {iterating}");
    println!("event: {}", event.event_id);
    Ok(())
}

pub fn guard_decision(ctx: &Ctx, args: crate::review_guards::Args) -> Result<()> {
    let store = ctx.store()?;
    let (id, _transition, state) = locked_state(&store, &args.change)?;
    let home = args
        .home
        .as_deref()
        .map(|target| review::finding_home(ctx, &store, &id, target))
        .transpose()?;
    let report = ctx.report(&store, &state)?;
    let guards = report
        .review_guards
        .context("no review guards on this change")?;
    let entry = guards
        .entry(args.guard)
        .context("review guard is inactive")?;
    anyhow::ensure!(
        entry.token.as_deref() == Some(args.basis.as_str()),
        "stale, ambiguous or already decided guard basis; inspect status --get review_guards"
    );
    let decision = crate::review_guards::Decision {
        guard: args.guard,
        basis: guards.basis,
        rationale_event: args.rationale_event,
        action: args.action,
        findings: args.finding,
        home,
    };
    let payload = Payload::GuardDecisionRecorded {
        decision: Box::new(decision),
    };
    ensure_append_allowed(&state, &payload)?;
    let mut event = ctx.event(&store, &id, payload)?;
    if let Payload::GuardDecisionRecorded { decision } = &event.payload {
        crate::review_guards::Record::replay(&state, &event, decision)?;
    }
    store.append_local_event(&mut event)?;
    println!("event: {}", event.event_id);
    Ok(())
}

/// Record a one-off mid-change review-round limit (`N` or `unlimited`) on an
/// open change without modifying repository policy files.
pub fn set_review_rounds(
    ctx: &Ctx,
    reference: &str,
    rounds: crate::model::ReviewRoundsArg,
    reason: Option<String>,
) -> Result<()> {
    let store = ctx.store()?;
    let (change_id, _transition, state) = locked_state(&store, reference)?;
    let (count, unlimited) = match rounds {
        crate::model::ReviewRoundsArg::Count(n) => (Some(n), false),
        crate::model::ReviewRoundsArg::Unlimited => (None, true),
    };
    let reason = reason
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty());
    let payload = Payload::ReviewRoundsSet {
        rounds: count,
        unlimited,
        reason,
    };
    ensure_append_allowed(&state, &payload)?;
    let mut event = ctx.event(&store, &change_id, payload)?;
    store.append_local_event(&mut event)?;
    println!("review-rounds: {rounds}");
    println!("event: {}", event.event_id);
    Ok(())
}

pub fn list(ctx: &Ctx, open_only: bool, json: bool, format: ListFormat) -> Result<()> {
    let store = if ctx.for_partner_repo {
        ctx.store()?
    } else {
        match crate::store::Store::discover_existing_for_reading(&ctx.cwd)? {
            Some(store) => store,
            None => {
                if json || matches!(format, ListFormat::Json) {
                    println!("[]");
                } else {
                    println!("no changes");
                }
                return Ok(());
            }
        }
    };
    let states = if open_only {
        store.readable_orientation_states_shared()?
    } else {
        store.readable_states_shared()?
    };
    let selected = states
        .values()
        .filter(|state| !open_only || !state.is_closed())
        .collect::<Vec<_>>();

    if json || matches!(format, ListFormat::Json) {
        let rows = selected
            .iter()
            .map(|state| list_row(state, &states))
            .collect::<Vec<_>>();
        println!("{}", serde_json::to_string_pretty(&rows)?);
    } else if selected.is_empty() {
        println!("no changes");
    } else {
        match format {
            ListFormat::Compact => {
                for state in selected {
                    println!("{}", state.change_id);
                }
            }
            ListFormat::Wide => {
                println!(
                    "{:<36} {:>8} {:<12} {:<18} {:<24} Target",
                    "Change", "Priority", "Status", "Verdict", "Blocker"
                );
                for state in selected {
                    println!(
                        "{:<36} {:>8} {:<12} {:<18} {:<24} {}",
                        state.change_id,
                        state.priority,
                        change_status(state),
                        verdict_label(state),
                        blocker_label(state, &states),
                        state.target_branch
                    );
                }
            }
            ListFormat::Default | ListFormat::Json => {
                for state in selected {
                    println!(
                        "{}  [{}] {} ({})",
                        state.change_id,
                        change_status(state),
                        state.title,
                        state.branch,
                    );
                }
            }
        }
    }
    Ok(())
}

pub fn query(ctx: &Ctx, args: QueryArgs) -> Result<()> {
    if let Some(status) = &args.status {
        if !matches!(
            status.as_str(),
            "open" | "closed" | "integrated" | "abandoned" | "superseded"
        ) {
            bail!(
                "unknown status {status:?}; expected open, closed, integrated, abandoned, or superseded"
            );
        }
    }
    let forge_identity = args
        .forge
        .as_deref()
        .map(crate::forge_view::Identity::parse)
        .transpose()?;
    let store = if args.forge.is_some() {
        match crate::store::Store::discover_existing_for_reading(&ctx.cwd)? {
            Some(store) => store,
            None => {
                if args.json {
                    println!("[]");
                }
                return Ok(());
            }
        }
    } else {
        ctx.store()?
    };
    let states = store.readable_states_shared()?;
    let forge_matches = forge_identity.as_ref().map(|identity| {
        crate::forge_view::related_closure(
            &states,
            states
                .values()
                .filter(|state| identity.matches(state))
                .map(|state| state.change_id.clone())
                .collect(),
        )
    });
    let tags = normalize_tags(args.tags)?;
    let selected = states
        .values()
        .filter(|state| {
            forge_matches
                .as_ref()
                .is_none_or(|matches| matches.contains(&state.change_id))
                && args
                    .status
                    .as_deref()
                    .is_none_or(|wanted| status_matches(state, wanted))
                && args
                    .target
                    .as_deref()
                    .is_none_or(|target| state.target_branch == target)
                && tags.iter().all(|tag| state.tags.contains(tag))
                && args.verdict.is_none_or(|verdict| {
                    state.latest_verdict().is_some_and(|v| v.verdict == verdict)
                })
                && args
                    .actor
                    .as_deref()
                    .is_none_or(|actor| state.opened_by == actor)
                && args
                    .harness
                    .as_deref()
                    .is_none_or(|harness| state.opened_harness.as_deref() == Some(harness))
                && (!args.debt || state.debt_outstanding())
                && (args.debt_importance.is_empty()
                    || state
                        .debt
                        .as_ref()
                        .is_some_and(|debt| args.debt_importance.contains(&debt.importance.rank)))
                && args.debt_min_importance.is_none_or(|min| {
                    state
                        .debt
                        .as_ref()
                        .is_some_and(|debt| debt.importance.rank.meets_minimum(min))
                })
                && (!args.provisional || state.provisional_approval_outstanding())
        })
        .collect::<Vec<_>>();

    // Debt is worked through highest effective importance first, then weakest
    // coverage, then below-floor reads, then oldest first. Any other selection
    // keeps its change-id order, which is what a caller scripting against
    // `arc query` already reads.
    let mut selected = selected;
    if args.debt {
        selected.sort_by(|a, b| {
            let da = a.debt.as_ref();
            let db = b.debt.as_ref();
            crate::inbox::debt_sort_key(
                da.map(|d| d.importance.rank)
                    .unwrap_or(DebtImportance::Normal),
                da.and_then(|d| d.missing),
                da.and_then(|d| d.ineligible.as_ref()),
                da.map(|d| d.declared_at),
                &a.change_id,
            )
            .cmp(&crate::inbox::debt_sort_key(
                db.map(|d| d.importance.rank)
                    .unwrap_or(DebtImportance::Normal),
                db.and_then(|d| d.missing),
                db.and_then(|d| d.ineligible.as_ref()),
                db.map(|d| d.declared_at),
                &b.change_id,
            ))
        });
    }

    if args.json {
        let rows = selected
            .iter()
            .map(|state| list_row(state, &states))
            .collect::<Vec<_>>();
        println!("{}", serde_json::to_string_pretty(&rows)?);
    } else {
        for state in selected {
            println!("{}", state.change_id);
        }
    }
    Ok(())
}

pub fn show_selection(
    ctx: &Ctx,
    role: ExecutionRole,
    reference: Option<&str>,
    tags: Vec<String>,
    json: bool,
    at: Option<&str>,
) -> Result<()> {
    match (reference, tags.is_empty()) {
        (Some(reference), true) => show(ctx, reference, json, role, at),
        (None, false) => show_tagged(ctx, normalize_tags(tags)?, json),
        (Some(_), false) => bail!("provide a change or --tag, not both"),
        (None, true) => bail!("provide a change or at least one --tag"),
    }
}

#[allow(clippy::too_many_arguments)]
/// Resolve `kind:ref` cause arguments against this change's own history.
/// References are stored canonically so a later reader never re-resolves a
/// prefix, and each is validated against the kind it claims to be — a
/// reference that merely exists is not evidence of the relationship asserted.
fn resolve_brief_causes(
    ctx: &Ctx,
    state: &ChangeState,
    caused_by: &[String],
    cause_note: Option<&str>,
) -> Result<Vec<BriefCause>> {
    let mut causes = Vec::new();
    for raw in caused_by {
        let (kind, reference) = raw
            .split_once(':')
            .with_context(|| format!("--caused-by {raw} must be <kind>:<reference>"))?;
        let reference = reference.trim();
        if reference.is_empty() {
            bail!("--caused-by {raw} has an empty reference");
        }
        causes.push(match kind {
            "operator" => BriefCause::Operator {
                source: Box::new(crate::operator_corrections::Source::resolve(ctx, state, reference)?),
            },
            "forge" => BriefCause::Forge {
                source: crate::forge_observation::resolve_source(&state.forge, reference)?,
            },
            "finding" => BriefCause::Finding {
                finding_id: state.resolve_finding_id(reference)?,
            },
            "verdict" => {
                let event_id = crate::state::resolve_unique_id(
                    state
                        .verdicts
                        .iter()
                        .map(|verdict| verdict.event_id.as_str()),
                    reference,
                    "verdict",
                )?;
                let verdict = state
                    .verdicts
                    .iter()
                    .find(|verdict| verdict.event_id == event_id)
                    .expect("resolved id came from this collection");
                if verdict.verdict != Verdict::ChangesRequested {
                    bail!("event {reference} is not a changes-requested verdict");
                }
                BriefCause::Verdict { event_id }
            }
            "blocked-on" => BriefCause::BlockedOnStage {
                event_id: crate::state::resolve_unique_id(
                    state.blocked_on_stages.iter().map(String::as_str),
                    reference,
                    "blocked-on stage",
                )?,
            },
            other => {
                bail!("unknown cause kind {other}; expected finding, verdict, blocked-on, forge, or operator")
            }
        });
    }
    if let Some(summary) = cause_note {
        let summary = summary.trim();
        if summary.is_empty() {
            bail!("--cause-note cannot be empty");
        }
        causes.push(BriefCause::External {
            summary: summary.to_string(),
        });
    }
    Ok(causes)
}

pub const BRIEF_SCHEMA: &str = "arc-brief/2";

// The brief verb is a wide CLI surface: body, title, base, version, scaffold,
// plan link, probes, and causes are all independent options on one command.
#[allow(clippy::too_many_arguments)]
pub fn brief(
    ctx: &Ctx,
    role: ExecutionRole,
    reference: &str,
    body: Option<String>,
    body_file: Option<String>,
    title: Option<String>,
    base: Option<String>,
    version: Option<usize>,
    scaffold: Option<String>,
    plan_ref: Option<String>,
    plan: Option<String>,
    plan_slice: Option<String>,
    probes_json: Option<String>,
    probes: Vec<String>,
    withdraw_probes: Vec<String>,
    probe_budgets: Vec<String>,
    probe_timeouts: Vec<String>,
    probe_for: Vec<String>,
    probe_overlays: Vec<String>,
    caused_by: Vec<String>,
    cause_note: Option<String>,
    must_read: Vec<String>,
    json: bool,
    planned_by: Vec<String>,
) -> Result<i32> {
    let contribution_roles = super::roles::assertions(ctx, planned_by, Vec::new())?;
    let writing = body.is_some()
        || body_file.is_some()
        || scaffold.is_some()
        || probes_json.is_some()
        || !probes.is_empty()
        || !withdraw_probes.is_empty()
        || !probe_budgets.is_empty()
        || !probe_timeouts.is_empty()
        || !probe_for.is_empty()
        || !probe_overlays.is_empty();
    if body.is_some() && body_file.is_some() {
        bail!("--body and --body-file are mutually exclusive");
    }
    let operator = caused_by.iter().any(|cause| cause.starts_with("operator:"));
    if !contribution_roles.is_empty() && !writing {
        bail!("--planned-by requires a brief write; use arc roles to assert roles directly");
    }
    if (plan_ref.is_some() && plan_slice.is_none())
        || (plan_ref.is_none() && plan.is_none() && plan_slice.is_some())
    {
        bail!("--plan-ref and --plan-slice must be provided together");
    }
    let has_plan_flag = plan.is_some();
    let plan_ref = plan_ref.or(plan);
    if body_file.as_deref() == Some("-") && probes_json.as_deref() == Some("-") {
        bail!("--body-file - and --probes-json - cannot both read stdin");
    }
    if writing {
        if role != ExecutionRole::Lead {
            eprintln!(
                "role refusal: {} may not brief (requires lead)",
                role.as_str()
            );
            return Ok(9);
        }
        if version.is_some() {
            bail!("--version cannot be used when recording a brief");
        }
        let records_plan = plan_ref.is_some();
        let journal_lock =
            crate::journal::lock_begin_transitions(ctx, plan_ref.as_deref(), operator)?;
        let plan_source = if let Some(plan_ref) = &plan_ref {
            let slice = plan_slice.as_deref().unwrap_or("whole");
            Some(crate::journal::plan_source(ctx, plan_ref, slice)?)
        } else {
            None
        };
        if let Some(slice) = plan_slice.as_deref() {
            crate::ids::validate_slug(slice)?;
        }
        // The body fills the scaffold template's slot, or follows a template
        // that has none; --scaffold with no --body or --body-file records the
        // template alone unless the scaffold's front-matter requires caller
        // sections.
        let replaces_contract = body.is_some() || body_file.is_some() || scaffold.is_some();
        let content = match (&body, &body_file) {
            (Some(text), None) => text.clone(),
            (None, Some(path)) => read_body_file_verbatim(path)?,
            (None, None) => String::new(),
            (Some(_), Some(_)) => unreachable!("mutually exclusive, checked above"),
        };
        let store = ctx.store()?;
        let (change_id, _transition, state) = locked_state(&store, reference)?;
        let previous = state.latest_brief();
        let is_first_brief = state.briefs.is_empty();
        let effective_scaffold = if is_first_brief && replaces_contract {
            scaffold.or_else(|| state.inherited_brief_scaffold.clone())
        } else {
            scaffold
        };
        let parsed_scaffold = match &effective_scaffold {
            Some(name) => {
                let raw = super::scaffold::resolve(ctx, name)?;
                let parsed = super::scaffold::parse(&raw)
                    .with_context(|| format!("invalid scaffold {name:?}"))?;
                Some((name.clone(), parsed))
            }
            None => None,
        };
        if let Some((name, parsed)) = &parsed_scaffold {
            if let Err(err) =
                super::scaffold::validate_required_sections(&content, &parsed.meta.required)
            {
                let detail = err.to_string();
                let detail = detail
                    .strip_prefix("missing required section(s): ")
                    .unwrap_or(&detail);
                bail!("brief is missing required section(s) for scaffold {name:?}: {detail}");
            }
        }
        let (body, recorded_scaffold, required_sections, siblings_mode, siblings) =
            if replaces_contract {
                let (body, recorded_scaffold, required_sections, siblings_mode) =
                    match parsed_scaffold {
                        Some((name, parsed)) => (
                            super::scaffold::filled(&parsed.body, &content),
                            Some(name),
                            parsed.meta.required,
                            parsed.meta.siblings,
                        ),
                        None => (content.clone(), None, Vec::new(), None),
                    };
                let siblings = crate::siblings::parse_and_validate(
                    ctx,
                    &content,
                    siblings_mode,
                    recorded_scaffold.as_deref(),
                )?;
                (
                    body,
                    recorded_scaffold,
                    required_sections,
                    siblings_mode,
                    siblings,
                )
            } else {
                (String::new(), None, Vec::new(), None, Vec::new())
            };
        let effective_must_read_locators = if is_first_brief && replaces_contract {
            let mut merged = state.inherited_must_read.clone();
            for locator in &must_read {
                if !merged.contains(locator) {
                    merged.push(locator.clone());
                }
            }
            merged
        } else {
            must_read
        };
        let must_read = super::selection::read_requirements(ctx, &effective_must_read_locators)?;
        let (
            body,
            title,
            plan_ref,
            plan_slice,
            plan_source,
            must_read,
            recorded_scaffold,
            required_sections,
            siblings_mode,
            siblings,
        ) = if !replaces_contract {
            let previous = previous.ok_or_else(|| {
                anyhow::anyhow!(
                    "probe-only edits require a preceding brief; supply --body-file, --body, or --scaffold"
                )
            })?;
            let inherits_plan = plan_ref.is_none();
            (
                previous.body.clone(),
                title.or_else(|| previous.title.clone()),
                plan_ref.or_else(|| previous.plan_ref.clone()),
                if inherits_plan {
                    previous.plan_slice.clone()
                } else {
                    plan_slice
                },
                if inherits_plan {
                    previous.plan_source.clone()
                } else {
                    plan_source
                },
                if must_read.is_empty() {
                    previous.must_read.clone()
                } else {
                    must_read
                },
                previous.scaffold.clone(),
                previous.required_sections.clone(),
                previous.siblings_mode,
                if previous.siblings.is_empty()
                    && previous.siblings_mode == Some(crate::model::SiblingsMode::Enforce)
                {
                    crate::siblings::parse_and_validate(
                        ctx,
                        &previous.body,
                        previous.siblings_mode,
                        previous.scaffold.as_deref(),
                    )?
                } else {
                    previous.siblings.clone()
                },
            )
        } else {
            (
                body,
                title,
                plan_ref,
                plan_slice,
                plan_source,
                must_read,
                recorded_scaffold,
                required_sections,
                siblings_mode,
                siblings,
            )
        };
        let acceptance_probes = match probes_json.as_deref() {
            Some(source) => read_acceptance_probes(ctx, source)?,
            None => edit_acceptance_probes(
                ctx,
                previous
                    .map(|brief| brief.acceptance_probes.as_slice())
                    .unwrap_or_default(),
                &probes,
                &withdraw_probes,
                &probe_budgets,
                &probe_timeouts,
                &probe_for,
                &probe_overlays,
            )?,
        };
        let base_revision = Some(gitio::rev_parse(
            &ctx.cwd,
            base.as_deref()
                .or_else(|| previous.and_then(|brief| brief.base_revision.as_deref()))
                .unwrap_or("HEAD"),
        )?);
        let output_base_revision = base_revision.clone();
        warn_on_gate_shaped_probes(ctx, &state, &acceptance_probes)?;
        let next_version = state.briefs.len() + 1;
        let causes = resolve_brief_causes(ctx, &state, &caused_by, cause_note.as_deref())?;
        let has_causes = !causes.is_empty();
        let has_non_forge_causes = causes
            .iter()
            .any(|cause| !matches!(cause, BriefCause::Forge { .. }));
        let output_plan_ref = plan_ref.clone();
        let output_plan_slice = plan_slice.clone();
        let payload = Payload::BriefRecorded {
            title,
            body,
            caused_by: causes,
            base_revision,
            acceptance_probes,
            plan_ref,
            plan_slice,
            plan_source: plan_source.clone(),
            must_read: must_read.clone(),
            scaffold: recorded_scaffold.clone(),
            required_sections: required_sections.clone(),
            siblings_mode,
            siblings: siblings.clone(),
        };
        ensure_append_allowed(&state, &payload)?;
        // A first brief renegotiates nothing, so non-forge causes are refused
        // on v1; a forge observation origin (`forge:<obs>:<gen>`) is allowed
        // because an observed PR or review comment can originate the initial
        // contract. Every later version requires at least one cause.
        if next_version > 1 && !has_causes {
            bail!("brief v{next_version} requires at least one cause: pass --caused-by or --cause-note");
        }
        if next_version == 1 && has_non_forge_causes {
            bail!(concat!(
                "brief v1 cannot have a renegotiation cause: the first brief on a change ",
                "renegotiates nothing; drop non-forge --caused-by and --cause-note ",
                "(a forge observation origin is allowed via --caused-by forge:<obs>:<gen>, ",
                "or declare a preparation origin with `arc context declare --forge-origin`)"
            ));
        }
        let mut event = ctx.event(&store, &change_id, payload)?;
        if let Payload::BriefRecorded { caused_by, .. } = &event.payload {
            crate::operator_corrections::validate_brief(&state, &event, caused_by)?;
        }
        let event_plan_source = plan_source.clone();
        store.append_local_event(&mut event)?;
        let event_id = event.event_id.clone();
        super::roles::append(
            ctx,
            &store,
            &change_id,
            &state,
            contribution_roles,
            BTreeMap::new(),
        )?;
        // A plan in another project's journal learns of the brief framed by
        // it there; the brief already exists, so a failure only warns.
        if let Some(reference) = output_plan_ref.as_deref().filter(|_| records_plan) {
            let mut promotion =
                crate::journal::promotion_from(ctx, &store, &change_id, "brief.plan_ref");
            promotion.slice = output_plan_slice.clone();
            promotion.brief_event_id = Some(event_id.clone());
            if let Err(error) = crate::journal::record_foreign_promotion(ctx, reference, &promotion)
            {
                eprintln!("warning: could not record the promotion of {reference}: {error:#}");
            }
        }
        drop(journal_lock);
        if json {
            let mut brief_json = serde_json::json!({
                "version": next_version,
                "event_id": event_id,
                "base_revision": output_base_revision,
                "plan_ref": output_plan_ref,
                "plan_slice": output_plan_slice,
                "plan_source": event_plan_source,
                "must_read": must_read,
            });
            if let Some(name) = &recorded_scaffold {
                brief_json["scaffold"] = serde_json::json!(name);
            }
            if !required_sections.is_empty() {
                brief_json["required_sections"] = serde_json::json!(required_sections);
            }
            if let Some(mode) = siblings_mode {
                brief_json["siblings_mode"] = serde_json::json!(mode);
            }
            if !siblings.is_empty() {
                brief_json["siblings"] = serde_json::json!(siblings);
            }
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "schema": BRIEF_SCHEMA,
                    "brief": brief_json,
                }))?
            );
        } else {
            println!("brief: v{next_version}");
            if let Some(base) = output_base_revision {
                println!("base-revision: {base}");
            }
            if let Some(name) = &recorded_scaffold {
                println!("scaffold: {name}");
            }
            for requirement in &must_read {
                println!("must-read: {requirement}");
            }
            println!("event: {}", event.event_id);
        }
        return Ok(0);
    }

    if title.is_some() {
        bail!("--title requires --body-file, --body, or --scaffold");
    }
    if base.is_some() {
        bail!("--base requires --body-file, --body, or --scaffold");
    }
    if plan_ref.is_some() {
        if has_plan_flag {
            bail!("--plan requires --body-file, --body, or --scaffold");
        }
        bail!("--plan-ref and --plan-slice require --body-file, --body, or --scaffold");
    }
    if !caused_by.is_empty() || cause_note.is_some() {
        bail!("--caused-by and --cause-note require --body-file, --body, or --scaffold");
    }
    if !must_read.is_empty() {
        bail!("--must-read requires --body-file, --body, or --scaffold");
    }
    let store = ctx.store()?;
    let (_, state) = ctx.load_state(&store, reference)?;
    let selected = match version {
        Some(0) => None,
        Some(version) => state.briefs.get(version - 1),
        None => state.latest_brief(),
    };
    let selected = selected.ok_or_else(|| match version {
        Some(version) => anyhow::anyhow!("brief version {version} not found"),
        None => anyhow::anyhow!("no brief recorded for change {}", state.change_id),
    })?;
    let current_head = gitio::branch_head(&ctx.cwd, &state.branch).ok();
    let base_drift = status::brief_base_drift(
        &ctx.cwd,
        selected.base_revision.as_deref(),
        current_head.as_deref(),
    );
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "schema": BRIEF_SCHEMA,
                "brief": selected,
            }))?
        );
        return Ok(0);
    }
    for cause in &selected.caused_by {
        if let BriefCause::Operator { source } = cause {
            println!(
                "operator answer: {} {} replacing {} (see status for standing)",
                source.file, source.question, source.previous
            );
        }
    }
    if let Some(base_revision) = &selected.base_revision {
        let drift = base_drift
            .as_ref()
            .and_then(status::BriefBaseDrift::annotation)
            .unwrap_or_default();
        println!("base-revision: {base_revision}{drift}");
    }
    if let Some(scaffold) = &selected.scaffold {
        println!("scaffold: {scaffold}");
    }
    if let Some(plan_ref) = &selected.plan_ref {
        println!("plan-ref: {plan_ref}");
        if let Some(plan_slice) = &selected.plan_slice {
            println!("plan-slice: {plan_slice}");
        }
        println!();
    }
    if let Some(source) = &selected.plan_source {
        println!("plan-sha256: {}", source.sha256);
        println!(
            "planner-status: {} ({})",
            source.planner_status, source.provenance_basis
        );
        for planner in &source.planners {
            println!("planned-by: {}", serde_json::to_string(planner)?);
        }
        for trailer in source.planner_trailers() {
            println!("suggested-credit: {trailer}");
        }
    }
    for probe in &selected.acceptance_probes {
        println!(
            "acceptance-probe: {} = {}{}",
            probe.name,
            probe.command,
            probe.display_suffix()
        );
    }
    for requirement in &selected.must_read {
        println!("must-read: {requirement}");
    }
    if !selected.acceptance_probes.is_empty() || !selected.must_read.is_empty() {
        println!();
    }
    print!("{}", selected.body);
    Ok(0)
}

/// An acceptance probe discriminates a change: it must fail at the brief's base
/// and pass at the head. A probe that runs one of the gates this change must
/// pass to integrate is usually the mistake that produced this warning — a
/// gate is expected to be green on both sides — but not always: a gate command
/// can genuinely fail before the change and pass after. So this says what is
/// suspicious rather than refusing what it cannot prove, at the moment of the
/// declaration instead of rounds later as an integration blocker.
fn warn_on_gate_shaped_probes(
    ctx: &Ctx,
    state: &ChangeState,
    probes: &[AcceptanceProbe],
) -> Result<()> {
    if probes.is_empty() {
        return Ok(());
    }
    let declarations = crate::declarations::for_change(&ctx.cwd, state)?;
    if declarations.target_unreadable {
        return Ok(());
    }
    let gates = declarations.gates;
    for probe in probes {
        let matched = gates
            .required_for(&state.profile)
            .into_iter()
            .find(|(_, gate)| same_command(&gate.command, &probe.command));
        if let Some((name, _)) = matched {
            eprintln!(
                "warning: acceptance probe {:?} runs gate {name:?}, which this change must pass \
                 to integrate. If it also passes at the brief's base, the probe can never \
                 discriminate and integration will block on it.",
                probe.name
            );
        }
    }
    Ok(())
}

/// Whether two commands are the same command. Compared verbatim, because
/// whitespace inside a shell command is not noise: `printf 'a b'` and
/// `printf 'a  b'` do different things.
fn same_command(left: &str, right: &str) -> bool {
    left.trim() == right.trim()
}

/// Lazily opens this project's journal to validate and canonicalize local
/// `<series>:<item>` references bound to acceptance probes.
struct LocalProbeItemResolver<'a> {
    ctx: &'a Ctx,
    loaded: Option<(PathBuf, Vec<crate::journal::JournalEvent>)>,
}

impl<'a> LocalProbeItemResolver<'a> {
    fn new(ctx: &'a Ctx) -> Self {
        Self { ctx, loaded: None }
    }

    fn resolve(&mut self, raw: &str) -> Result<String> {
        if raw.contains(crate::journal::REFERENCE_SEPARATOR) {
            bail!(
                "probe item reference {raw:?} names another project; proof checking is \
                 local-journal-only, so name a series in this project's journal as <series>:<item>"
            );
        }
        let Some((series_name, item_id)) = raw.rsplit_once(':') else {
            bail!("probe item reference takes <series>:<item>, such as my-series:i1; got {raw:?}");
        };
        if series_name.trim().is_empty() || !crate::journal::series::valid_item_id(item_id) {
            bail!("probe item reference takes <series>:<item>, such as my-series:i1; got {raw:?}");
        }
        if self.loaded.is_none() {
            let dir = crate::journal::resolve_dir(&self.ctx.cwd)?;
            let events = crate::journal::read_events(&dir)?;
            self.loaded = Some((dir, events));
        }
        let (dir, events) = self.loaded.as_ref().expect("just loaded");
        let series = crate::journal::series::named_in(events, dir, series_name)?;
        if series.retired.is_some() {
            bail!(
                "series {} was retired; cannot bind a probe to a retired series",
                series.file
            );
        }
        let item = series
            .item(item_id)
            .with_context(|| format!("{} has no item {item_id}", series.file))?;
        if !item.stands() {
            bail!(
                "item {item_id} of {} no longer stands in the list; cannot bind a probe to it",
                series.file
            );
        }
        Ok(format!("{}:{}", series.file, item.id))
    }
}

#[allow(clippy::too_many_arguments)]
fn edit_acceptance_probes(
    ctx: &Ctx,
    previous: &[AcceptanceProbe],
    declarations: &[String],
    withdrawals: &[String],
    budgets: &[String],
    timeouts: &[String],
    probe_for: &[String],
    probe_overlays: &[String],
) -> Result<Vec<AcceptanceProbe>> {
    let mut probes = previous.to_vec();
    let mut names = BTreeSet::new();
    let mut declared_names = Vec::new();
    for declaration in declarations {
        let (name, command) = declaration
            .split_once('=')
            .context("--probe requires NAME=COMMAND")?;
        crate::ids::validate_slug(name)?;
        if command.trim().is_empty() {
            bail!("acceptance probe {name:?} has an empty command");
        }
        if !names.insert(name) {
            bail!("duplicate acceptance probe name {name:?}");
        }
        if withdrawals.iter().any(|withdrawn| withdrawn == name) {
            bail!("acceptance probe {name:?} cannot be declared and withdrawn together");
        }
        declared_names.push(name.to_string());
        if let Some(existing) = probes.iter_mut().find(|probe| probe.name == name) {
            existing.command = command.to_string();
        } else {
            probes.push(AcceptanceProbe {
                name: name.to_string(),
                command: command.to_string(),
                budget_ms: None,
                timeout_seconds: None,
                items: Vec::new(),
                overlay_paths: Vec::new(),
            });
        }
    }
    for name in withdrawals {
        let index = probes
            .iter()
            .position(|probe| &probe.name == name)
            .with_context(|| format!("unknown acceptance probe {name:?}"))?;
        probes.remove(index);
    }
    let parse_bound = |spec: &'static str, raw: &str| -> Result<(String, String)> {
        if let Some((name, duration)) = raw.split_once('=') {
            crate::ids::validate_slug(name)?;
            Ok((name.to_string(), duration.to_string()))
        } else if declared_names.len() == 1 {
            Ok((declared_names[0].clone(), raw.to_string()))
        } else {
            bail!("{spec} requires NAME=DURATION unless exactly one --probe is passed")
        }
    };
    let mut seen_budgets = BTreeSet::new();
    for entry in budgets {
        let (name, raw_duration) = parse_bound("--probe-budget", entry)?;
        if !seen_budgets.insert(name.clone()) {
            bail!("duplicate --probe-budget for acceptance probe {name:?}");
        }
        if withdrawals.iter().any(|withdrawn| withdrawn == &name) {
            bail!("acceptance probe {name:?} cannot be budgeted and withdrawn together");
        }
        let budget_ms = super::parse_duration_ms(&raw_duration)
            .with_context(|| format!("invalid --probe-budget for acceptance probe {name:?}"))?;
        let probe = probes
            .iter_mut()
            .find(|probe| probe.name == name)
            .with_context(|| format!("unknown acceptance probe {name:?}"))?;
        probe.budget_ms = Some(budget_ms);
    }
    let mut seen_timeouts = BTreeSet::new();
    for entry in timeouts {
        let (name, raw_duration) = parse_bound("--probe-timeout", entry)?;
        if !seen_timeouts.insert(name.clone()) {
            bail!("duplicate --probe-timeout for acceptance probe {name:?}");
        }
        if withdrawals.iter().any(|withdrawn| withdrawn == &name) {
            bail!("acceptance probe {name:?} cannot set a timeout and be withdrawn together");
        }
        let timeout_seconds = super::parse_duration(&raw_duration)
            .with_context(|| format!("invalid --probe-timeout for acceptance probe {name:?}"))?;
        let probe = probes
            .iter_mut()
            .find(|probe| probe.name == name)
            .with_context(|| format!("unknown acceptance probe {name:?}"))?;
        probe.timeout_seconds = Some(timeout_seconds);
    }
    let mut resolver = LocalProbeItemResolver::new(ctx);
    let mut seen_for: BTreeSet<(String, String)> = BTreeSet::new();
    for entry in probe_for {
        let (name, raw_item) = if let Some((name, item_ref)) = entry.split_once('=') {
            crate::ids::validate_slug(name)?;
            (name.to_string(), item_ref)
        } else if declared_names.len() == 1 {
            (declared_names[0].clone(), entry.as_str())
        } else {
            bail!("--for requires PROBE=SERIES:ITEM unless exactly one --probe is passed");
        };
        if withdrawals.iter().any(|withdrawn| withdrawn == &name) {
            bail!("acceptance probe {name:?} cannot bind items and be withdrawn together");
        }
        let canonical = resolver.resolve(raw_item)?;
        if !seen_for.insert((name.clone(), canonical.clone())) {
            bail!("duplicate --for item {canonical:?} on acceptance probe {name:?} (from {raw_item:?})");
        }
        let probe = probes
            .iter_mut()
            .find(|probe| probe.name == name)
            .with_context(|| format!("unknown acceptance probe {name:?}"))?;
        if !probe.items.contains(&canonical) {
            probe.items.push(canonical);
        }
    }
    let mut seen_overlays: BTreeSet<(String, String)> = BTreeSet::new();
    for entry in probe_overlays {
        let (name, raw_path) = if let Some((name, path)) = entry.split_once('=') {
            crate::ids::validate_slug(name)?;
            (name.to_string(), path)
        } else if declared_names.len() == 1 {
            (declared_names[0].clone(), entry.as_str())
        } else {
            bail!("--probe-overlay requires PROBE=PATH unless exactly one --probe is passed");
        };
        if withdrawals.iter().any(|withdrawn| withdrawn == &name) {
            bail!("acceptance probe {name:?} cannot set overlay paths and be withdrawn together");
        }
        let normalized = crate::model::validate_overlay_path(raw_path)
            .with_context(|| format!("invalid --probe-overlay for acceptance probe {name:?}"))?;
        if !seen_overlays.insert((name.clone(), normalized.clone())) {
            bail!("duplicate --probe-overlay path {normalized:?} on acceptance probe {name:?}");
        }
        let probe = probes
            .iter_mut()
            .find(|probe| probe.name == name)
            .with_context(|| format!("unknown acceptance probe {name:?}"))?;
        if probe.overlay_paths.contains(&normalized) {
            bail!("duplicate --probe-overlay path {normalized:?} on acceptance probe {name:?}");
        }
        probe.overlay_paths.push(normalized);
    }
    Ok(probes)
}

fn read_acceptance_probes(ctx: &Ctx, source: &str) -> Result<Vec<AcceptanceProbe>> {
    // Documented as a JSON array, and every caller that had one to hand passed
    // it inline before reaching for a temporary file. A path wins the tie: a
    // file that exists was named deliberately.
    let raw = if !Path::new(source).exists() && source.trim_start().starts_with('[') {
        source.to_string()
    } else {
        read_body_file_verbatim(source)?
    };
    let mut probes = serde_json::from_str::<Vec<AcceptanceProbe>>(&raw)
        .with_context(|| format!("invalid acceptance probe JSON from {source:?}"))?;
    let mut names = BTreeSet::new();
    let mut resolver = LocalProbeItemResolver::new(ctx);
    for probe in &mut probes {
        crate::ids::validate_slug(&probe.name)
            .with_context(|| format!("invalid acceptance probe name {:?}", probe.name))?;
        if !names.insert(probe.name.clone()) {
            bail!("duplicate acceptance probe name {:?}", probe.name);
        }
        if probe.command.trim().is_empty() {
            bail!("acceptance probe {:?} has an empty command", probe.name);
        }
        let mut canonical_items = Vec::with_capacity(probe.items.len());
        let mut seen_items = BTreeSet::new();
        for raw_item in &probe.items {
            let canonical = resolver.resolve(raw_item).with_context(|| {
                format!(
                    "invalid item reference on acceptance probe {:?}",
                    probe.name
                )
            })?;
            if !seen_items.insert(canonical.clone()) {
                bail!(
                    "duplicate item {canonical:?} on acceptance probe {:?} (from {raw_item:?})",
                    probe.name
                );
            }
            canonical_items.push(canonical);
        }
        probe.items = canonical_items;
        let mut normalized_overlays = Vec::with_capacity(probe.overlay_paths.len());
        let mut seen_overlays = BTreeSet::new();
        for raw_path in &probe.overlay_paths {
            let normalized = crate::model::validate_overlay_path(raw_path).with_context(|| {
                format!("invalid overlay path on acceptance probe {:?}", probe.name)
            })?;
            if !seen_overlays.insert(normalized.clone()) {
                bail!(
                    "duplicate overlay path {normalized:?} on acceptance probe {:?}",
                    probe.name
                );
            }
            normalized_overlays.push(normalized);
        }
        probe.overlay_paths = normalized_overlays;
    }
    Ok(probes)
}

#[allow(clippy::too_many_arguments)]
pub fn metadata(
    ctx: &Ctx,
    reference: &str,
    blocked_by: Vec<String>,
    remove_blocked_by: Vec<String>,
    tags: Vec<String>,
    remove_tags: Vec<String>,
    assign: Option<String>,
    priority: Option<i32>,
) -> Result<()> {
    let store = ctx.store()?;
    let _graph = store.lock_graph()?;
    let (change_id, _transition, state) = locked_state(&store, reference)?;
    let states = ctx.load_all_states(&store)?;
    let add_blocked_by = blocked_by
        .iter()
        .map(|dependency| store.resolve_change(dependency))
        .collect::<Result<BTreeSet<_>>>()?
        .into_iter()
        .collect::<Vec<_>>();
    let remove_blocked_by = remove_blocked_by
        .iter()
        .map(|dependency| resolve_blocker_removal(&store, &state, dependency))
        .collect::<Result<BTreeSet<_>>>()?
        .into_iter()
        .collect::<Vec<_>>();
    for dependency in &add_blocked_by {
        if dependency == &change_id || dependency_reaches(dependency, &change_id, &states) {
            bail!("adding blocker {dependency} would create a dependency cycle");
        }
    }
    let add_tags = normalize_tags(tags)?;
    let remove_tags = normalize_tags(remove_tags)?;
    // An assignment value may contain no whitespace-delimited surprises: a
    // harness label, or empty to clear. Store the trimmed form verbatim.
    let assign = match &assign {
        Some(value) => {
            let trimmed = value.trim();
            if trimmed.chars().any(char::is_whitespace) {
                bail!("assignment harness must not contain whitespace: {value:?}");
            }
            Some(trimmed.to_string())
        }
        None => None,
    };
    if add_blocked_by.is_empty()
        && remove_blocked_by.is_empty()
        && add_tags.is_empty()
        && remove_tags.is_empty()
        && assign.is_none()
        && priority.is_none()
    {
        bail!("provide at least one metadata change");
    }
    let payload = Payload::MetadataUpdated {
        add_blocked_by,
        remove_blocked_by,
        add_tags,
        remove_tags,
        assign,
        priority,
    };
    ensure_append_allowed(&state, &payload)?;
    let mut event = ctx.event(&store, &change_id, payload)?;
    store.append_local_event(&mut event)?;
    println!("event: {}", event.event_id);
    Ok(())
}

#[derive(serde::Serialize)]
struct MetadataOutput<'a> {
    schema: &'static str,
    change_id: &'a str,
    blocked_by: &'a [String],
    tags: &'a [String],
    assigned_to: Option<&'a str>,
    priority: i32,
    #[serde(skip_serializing_if = "slice_is_empty")]
    lands_with: &'a [String],
    #[serde(skip_serializing_if = "slice_is_empty")]
    cross_repo_lands_with: &'a [crate::landing::CrossRepoLandsWithPartner],
}

fn slice_is_empty<T>(slice: &[T]) -> bool {
    slice.is_empty()
}

pub fn read_metadata(ctx: &Ctx, reference: &str, json: bool) -> Result<()> {
    let store = ctx.store()?;
    let (change_id, state) = ctx.load_state(&store, reference)?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&MetadataOutput {
                schema: "arc-metadata/1",
                change_id: &change_id,
                blocked_by: &state.blocked_by,
                tags: &state.tags,
                assigned_to: state.assigned_to.as_deref(),
                priority: state.priority,
                lands_with: &state.lands_with,
                cross_repo_lands_with: &state.cross_repo_lands_with,
            })?
        );
    } else {
        println!("change: {change_id}");
        println!("blocked-by: {}", state.blocked_by.join(", "));
        println!("tags: {}", state.tags.join(", "));
        println!(
            "assigned-to: {}",
            state.assigned_to.as_deref().unwrap_or("")
        );
        println!("priority: {}", state.priority);
        if !state.lands_with.is_empty() {
            println!("lands-with: {}", state.lands_with.join(", "));
        }
        if !state.cross_repo_lands_with.is_empty() {
            let partners: Vec<String> = state
                .cross_repo_lands_with
                .iter()
                .map(|p| format!("{}::{}", p.partner_project, p.partner_change_id))
                .collect();
            println!("cross-repo-lands-with: {}", partners.join(", "));
        }
    }
    Ok(())
}

pub fn status_cmd(
    ctx: &Ctx,
    reference: &str,
    get: Option<&str>,
    fields: Option<&str>,
    at: Option<&str>,
) -> Result<()> {
    let store = ctx.store()?;
    let change_id = store.resolve_change(reference)?;
    let output = match at {
        Some(at) => {
            let st = super::reduce_at(&store, &change_id, at)?;
            status_output_as_of(ctx, &store, &st, at)?
        }
        None => {
            let st = store.state(&change_id)?;
            let mut output = status_output(ctx, &store, &st)?;
            super::doctor::advise_unclassified_additions(ctx, &st, &mut output.report);
            output.report.t3_delegates = crate::host::t3::change_delegates(&st);
            output
        }
    };
    let value = serde_json::to_value(output)?;
    print_projected(value, get, fields)?;
    Ok(())
}

pub(crate) fn print_projected(
    value: serde_json::Value,
    get: Option<&str>,
    fields: Option<&str>,
) -> Result<()> {
    match (get, fields) {
        (Some(path), None) => {
            let value =
                crate::project::get(value, path).with_context(|| format!("no value at {path}"))?;
            match value {
                serde_json::Value::String(value) => println!("{value}"),
                serde_json::Value::Array(_) | serde_json::Value::Object(_) => {
                    println!("{}", serde_json::to_string(&value)?);
                }
                value => println!("{value}"),
            }
        }
        (None, Some(fields)) => println!(
            "{}",
            serde_json::to_string(&crate::project::fields(value, fields))?
        ),
        (None, None) => println!("{}", serde_json::to_string_pretty(&value)?),
        (Some(_), Some(_)) => unreachable!("clap rejects conflicting projection flags"),
    }
    Ok(())
}

/// Correction evidence belongs to the requested account of the change.
/// Eligibility and action checks use the status report alone.
fn view_report(
    ctx: &Ctx,
    store: &Store,
    state: &ChangeState,
    at: Option<&str>,
) -> Result<StatusReport> {
    let mut report = match at {
        None => ctx.report(store, state)?,
        Some(_) => ctx.report_as_of(store, state, at)?,
    };
    report.operator_corrections = crate::operator_corrections::project(ctx, store, state, at)?;
    Ok(report)
}

pub(crate) fn status_output(ctx: &Ctx, store: &Store, state: &ChangeState) -> Result<StatusOutput> {
    status_output_with(store, state, view_report(ctx, store, state, None)?)
}

fn status_output_as_of(
    ctx: &Ctx,
    store: &Store,
    state: &ChangeState,
    at: &str,
) -> Result<StatusOutput> {
    status_output_with(store, state, view_report(ctx, store, state, Some(at))?)
}

fn status_output_with(
    store: &Store,
    state: &ChangeState,
    report: StatusReport,
) -> Result<StatusOutput> {
    let states = store.readable_states()?;
    let suggested_alternatives = if report.blocker_status.blocked {
        find_unblocked_changes(&state.change_id, &states)
    } else {
        Vec::new()
    };
    Ok(StatusOutput {
        report,
        suggested_alternatives,
    })
}

pub fn blocker_status_cmd(ctx: &Ctx, reference: &str) -> Result<()> {
    let store = ctx.store()?;
    let (_, state) = ctx.load_state(&store, reference)?;
    let states = store.readable_states()?;
    println!(
        "{}",
        serde_json::to_string_pretty(&dependency_status(&state, &states))?
    );
    Ok(())
}

pub fn is_blocked(ctx: &Ctx, reference: &str, json: bool) -> Result<i32> {
    let store = ctx.store()?;
    let (_, state) = ctx.load_state(&store, reference)?;
    let states = store.readable_states()?;
    let blocker_status = dependency_status(&state, &states);
    if json {
        println!("{}", serde_json::to_string_pretty(&blocker_status)?);
        return Ok(if blocker_status.blocked { 1 } else { 0 });
    }
    if blocker_status.blocked {
        for blocker in blocker_status
            .blockers_ready
            .iter()
            .filter(|blocker| !blocker.integrated)
        {
            println!("blocked by {} ({})", blocker.change_id, blocker.status);
        }
        Ok(1)
    } else {
        println!("ready: all prerequisite changes are integrated");
        Ok(0)
    }
}

fn default_worktree_path(cwd: &Path, slug: &str) -> Result<PathBuf> {
    worktree_path_for(cwd, slug)
}

/// Where the checkout named `name` for this repository goes.
///
/// Every checkout arc creates sits in the configured worktrees directory as
/// `<repo>-<name>`, so a scratch tree lands beside the change's own rather
/// than somewhere only whoever made it knows to look.
pub(crate) fn worktree_path_for(cwd: &Path, name: &str) -> Result<PathBuf> {
    let base_dir = match gitio::toplevel(cwd) {
        Ok(top) => top,
        Err(_) if gitio::is_bare_common_repo(cwd) => gitio::common_dir(cwd)?,
        Err(error) => return Err(error),
    };
    let repo_name = base_dir
        .file_name()
        .context("cannot determine repository name")?
        .to_string_lossy()
        .into_owned();
    let config = crate::config::load()?;
    Ok(config.worktrees_dir.join(format!("{repo_name}-{name}")))
}

pub(super) fn list_row(
    state: &ChangeState,
    states: &BTreeMap<String, ChangeState>,
) -> serde_json::Value {
    serde_json::json!({
        "change_id": state.change_id,
        "slug": state.slug,
        "title": state.title,
        "profile": state.profile,
        "branch": state.branch,
        "target_branch": state.target_branch,
        "state": if state.is_closed() { "closed" } else { "open" },
        "status": change_status(state),
        "verdict": verdict_label(state),
        "blocked_by": state.blocked_by,
        "blocker": blocker_label(state, states),
        "tags": state.tags,
        "priority": state.priority,
        // The obligation's coordinates, each as its own field: what kind of
        // deficit, what review the work did have, and who produced it. Null
        // together when the change owes nothing.
        "debt_missing": state.debt.as_ref().and_then(|debt| debt.missing).map(DebtMissing::as_str),
        "debt_importance": state.debt.as_ref().map(|debt| debt.importance.rank.as_str()),
        "debt_importance_source": state.debt.as_ref().map(|debt| debt.importance.source.as_str()),
        "debt_coverage": state.debt.as_ref().and_then(|debt| debt.coverage.clone()),
        "debt_production": state.debt.as_ref().and_then(|debt| debt.production.clone()),
        "debt_ineligible": state.debt.as_ref().and_then(|debt| debt.ineligible.clone()),
    })
}

fn status_matches(state: &ChangeState, wanted: &str) -> bool {
    match wanted {
        "closed" => state.is_closed(),
        other => change_status(state) == other,
    }
}

fn verdict_label(state: &ChangeState) -> &'static str {
    if let Some(external) = state
        .latest_patchset()
        .and_then(|patchset| state.latest_external_verdict_for_revision(&patchset.head))
    {
        return match external.verdict {
            crate::model::ExternalVerdict::Approved => "external-approved",
            crate::model::ExternalVerdict::ChangesRequested => "external-changes-requested",
            crate::model::ExternalVerdict::Rejected => "external-rejected",
        };
    }
    match state.latest_verdict().map(|verdict| verdict.verdict) {
        Some(Verdict::Approved) => "approved",
        Some(Verdict::ChangesRequested) => "changes-requested",
        Some(Verdict::CommentOnly) => "comment-only",
        None => "none",
    }
}

fn blocker_label(state: &ChangeState, states: &BTreeMap<String, ChangeState>) -> String {
    let dependencies = dependency_status(state, states);
    if let Some(blocker) = dependencies
        .blockers_ready
        .iter()
        .find(|blocker| !blocker.integrated)
    {
        return format!("blocked-by:{}", blocker.slug);
    }
    if !state.open_blocking_findings().is_empty() {
        return format!("{} findings", state.open_blocking_findings().len());
    }
    if !state.holds.is_empty() {
        return "hold".into();
    }
    "—".into()
}

fn show(
    ctx: &Ctx,
    reference: &str,
    json: bool,
    role: ExecutionRole,
    at: Option<&str>,
) -> Result<()> {
    let store = ctx.store()?;
    let change_id = store.resolve_change(reference)?;
    let st = match at {
        Some(at) => super::reduce_at(&store, &change_id, at)?,
        None => store.state(&change_id)?,
    };
    if json {
        let mut value = serde_json::to_value(&st)?;
        match view_report(ctx, &store, &st, at) {
            Ok(report) => {
                value["gate_status"] = serde_json::to_value(&report.gates)?;
                if !report.operator_corrections.is_empty() {
                    value["operator_corrections"] =
                        serde_json::to_value(&report.operator_corrections)?;
                }
                if let Some(guards) = &report.review_guards {
                    value["review_guards"] = serde_json::to_value(guards)?;
                }
                value["probe_status"] = serde_json::to_value(&report.probes)?;
                if let Some(siblings) = &report.siblings {
                    value["siblings"] = serde_json::to_value(siblings)?;
                }
                if let Some(scope_drift) = &report.scope_drift {
                    value["scope_drift"] = serde_json::to_value(scope_drift)?;
                }
                if !report.unproved_items.is_empty() {
                    value["unproved_items"] = serde_json::to_value(&report.unproved_items)?;
                }
                if let Some(error) = &report.proof_check_error {
                    value["proof_check_error"] = serde_json::to_value(error)?;
                }
                value["budget_raise_status"] = serde_json::to_value(&report.budget_raises)?;
                value["budget_errors"] = serde_json::to_value(&report.budget_errors)?;
                value["budget_rules"] = serde_json::to_value(&report.budget_rules)?;
                if let Some(findings_obj) =
                    value.get_mut("findings").and_then(|v| v.as_object_mut())
                {
                    for summary in &report.findings {
                        if let Some(entry) = findings_obj
                            .get_mut(&summary.id)
                            .and_then(|v| v.as_object_mut())
                        {
                            entry.insert(
                                "effective_status".into(),
                                serde_json::Value::String(summary.status.clone()),
                            );
                            if let Some(survival) = &summary.resolution_survival {
                                entry.insert(
                                    "resolution_survival".into(),
                                    serde_json::to_value(survival)?,
                                );
                            }
                        }
                    }
                }
            }
            Err(error) => value["gate_status_error"] = serde_json::json!(format!("{error:#}")),
        }
        if at.is_none() {
            value["landing_time"] = serde_json::to_value(
                super::gate_reports::landing::Costs::of_change(&store, &change_id)?,
            )?;
            if let Some(t3_delegates) = crate::host::t3::change_delegates(&st) {
                value["t3_delegates"] = serde_json::to_value(&t3_delegates)?;
            }
        }
        if let Some(summary) = build_change_timing_summary(&st) {
            value["timing_summary"] = serde_json::to_value(summary)?;
        }
        if !st.role_corrections.is_empty() {
            let shipped = super::roles::shipped_commits_best_effort(&ctx.cwd, &st);
            let effective = crate::trailers::effective_roles_for_change(&st, shipped.as_deref());
            value["effective_contribution_roles"] = serde_json::to_value(&effective)?;
        }
        if crate::forge_round_trip::applies(&st) {
            value["forge_view"] = crate::forge_view::build(
                &store,
                &ctx.cwd,
                &st,
                &crate::forge_view::Options {
                    change_at: at.map(str::to_string),
                    ..Default::default()
                },
            )?;
        }
        println!("{}", serde_json::to_string_pretty(&value)?);
    } else {
        let states = store.readable_states()?;
        let mut report = view_report(ctx, &store, &st, at)?;
        if at.is_none() {
            report.t3_delegates = crate::host::t3::change_delegates(&st);
        }
        let alternatives = if report.blocker_status.blocked {
            find_unblocked_changes(&st.change_id, &states)
        } else {
            Vec::new()
        };
        print!("{}", render::markdown(&st, &report, &alternatives));
        if at.is_none() {
            if let Some(figure) =
                super::gate_reports::landing::Costs::of_change(&store, &change_id)?
            {
                println!("\n## Landing time\n\n{}", figure.line());
            }
        }
        if !report.budget_raises.is_empty() {
            println!("\n## Budget raises\n");
            for entry in &report.budget_raises {
                println!(
                    "{}: {}\n{}",
                    entry.record.event_id,
                    if entry.applicable {
                        "applicable; subject to review or recorded debt"
                    } else {
                        "stale"
                    },
                    serde_json::to_string_pretty(&entry.record.raise)?
                );
            }
            println!("\n## Budget review checklist\n\n- [ ] Assess each budget raise: old/new values, eligible growth, allowance, execution, reason, total and operator ceiling. Recorded debt leaves that review owed.");
        }
        if !matches!(role, ExecutionRole::Implementer) {
            let declarations = crate::declarations::for_change(&ctx.cwd, &st)?;
            let policy = declarations.policy;
            if !policy.review.checklist.is_empty() {
                println!("\n## Review checklist\n");
                for item in policy.review.checklist {
                    let source = policy
                        .sources
                        .sources_for(&format!("review.checklist[{item:?}]"));
                    println!(
                        "- [ ] {item} (declared by {})",
                        if source.is_empty() {
                            "source unavailable".to_string()
                        } else {
                            source.join(", ")
                        }
                    );
                }
            }
        }
    }
    Ok(())
}

fn show_tagged(ctx: &Ctx, tags: Vec<String>, json: bool) -> Result<()> {
    let store = ctx.store()?;
    let states = store.readable_states()?;
    let selected = states
        .values()
        .filter(|state| tags.iter().all(|tag| state.tags.contains(tag)))
        .collect::<Vec<_>>();
    if selected.is_empty() {
        bail!("no changes match tags {}", tags.join(", "));
    }
    if json {
        let projected = selected
            .iter()
            .map(|state| {
                let mut value = serde_json::to_value(state)?;
                match view_report(ctx, &store, state, None) {
                    Ok(report) => {
                        value["gate_status"] = serde_json::to_value(&report.gates)?;
                        if !report.operator_corrections.is_empty() {
                            value["operator_corrections"] =
                                serde_json::to_value(&report.operator_corrections)?;
                        }
                        if let Some(guards) = &report.review_guards {
                            value["review_guards"] = serde_json::to_value(guards)?;
                        }
                        value["probe_status"] = serde_json::to_value(&report.probes)?;
                        if let Some(siblings) = &report.siblings {
                            value["siblings"] = serde_json::to_value(siblings)?;
                        }
                        if !report.unproved_items.is_empty() {
                            value["unproved_items"] = serde_json::to_value(&report.unproved_items)?;
                        }
                        if let Some(error) = &report.proof_check_error {
                            value["proof_check_error"] = serde_json::to_value(error)?;
                        }
                        value["budget_raise_status"] = serde_json::to_value(&report.budget_raises)?;
                        value["budget_errors"] = serde_json::to_value(&report.budget_errors)?;
                        value["budget_rules"] = serde_json::to_value(&report.budget_rules)?;
                    }
                    Err(error) => {
                        value["gate_status_error"] = serde_json::json!(format!("{error:#}"))
                    }
                }
                if let Some(summary) = build_change_timing_summary(state) {
                    value["timing_summary"] = serde_json::to_value(summary)?;
                }
                Ok(value)
            })
            .collect::<Result<Vec<_>>>()?;
        println!("{}", serde_json::to_string_pretty(&projected)?);
    } else {
        for state in selected {
            let report = view_report(ctx, &store, state, None)?;
            let alternatives = if report.blocker_status.blocked {
                find_unblocked_changes(&state.change_id, &states)
            } else {
                Vec::new()
            };
            print!("{}", render::markdown(state, &report, &alternatives));
        }
    }
    Ok(())
}

fn resolve_blocker_removal(store: &Store, state: &ChangeState, reference: &str) -> Result<String> {
    if state.blocked_by.iter().any(|blocker| blocker == reference) {
        return Ok(reference.to_string());
    }
    let matches = state
        .blocked_by
        .iter()
        .filter(|blocker| blocker.starts_with(reference))
        .collect::<Vec<_>>();
    match matches.as_slice() {
        [blocker] => Ok((*blocker).clone()),
        [] => store.resolve_change(reference),
        _ => bail!(
            "ambiguous blocker {reference:?}: matches {}",
            matches
                .iter()
                .map(|blocker| blocker.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

fn dependency_reaches(start: &str, target: &str, states: &BTreeMap<String, ChangeState>) -> bool {
    let mut pending = vec![start];
    let mut visited = BTreeSet::new();
    while let Some(change_id) = pending.pop() {
        if change_id == target {
            return true;
        }
        if !visited.insert(change_id) {
            continue;
        }
        if let Some(state) = states.get(change_id) {
            pending.extend(state.blocked_by.iter().map(String::as_str));
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn begin_adoption_recipe(
    slug: &str,
    branch: &str,
    title: &str,
    target: &str,
    base: &str,
    profile: &str,
    dangerous: bool,
    iterating: bool,
    review_rounds: Option<crate::model::ReviewRoundsArg>,
    final_round_max_lines: Option<std::num::NonZeroU64>,
    blocked_by: &[String],
    tags: &[String],
    items: &[String],
    from_journal: Option<&str>,
    from_fork: Option<&str>,
    role: Option<&str>,
    on_behalf_of: Option<&str>,
) -> String {
    let mut args = vec!["arc".to_string(), "begin".to_string(), shell_quote(slug)];
    for (flag, value) in [
        ("--adopt", branch),
        ("--title", title),
        ("--target", target),
        ("--base", base),
        ("--profile", profile),
    ] {
        args.push(format!("{flag}={}", shell_quote(value)));
    }
    if dangerous {
        args.push("--dangerous".to_string());
    }
    if iterating {
        args.push("--iterating".to_string());
    }
    if let Some(rounds) = review_rounds {
        args.push(format!("--review-rounds={rounds}"));
    }
    if let Some(max_lines) = final_round_max_lines {
        args.push(format!("--final-round-max-lines={max_lines}"));
    }
    for (flag, values) in [
        ("--blocked-by", blocked_by),
        ("--tag", tags),
        ("--item", items),
    ] {
        for value in values {
            args.push(format!("{flag}={}", shell_quote(value)));
        }
    }
    for (flag, value) in [
        ("--from-journal", from_journal),
        ("--from-fork", from_fork),
        ("--role", role),
        ("--on-behalf-of", on_behalf_of),
    ] {
        if let Some(value) = value {
            args.push(format!("{flag}={}", shell_quote(value)));
        }
    }
    args.join(" ")
}

#[derive(serde::Serialize)]
struct ChangeVerificationTimingSummary {
    runs: usize,
    attested: usize,
    not_admitted: usize,
    legacy_duration_samples: usize,
    wall: super::gate_reports::distributions::MetricDistribution,
    cpu: super::gate_reports::distributions::MetricDistribution,
    prepare: super::gate_reports::distributions::MetricDistribution,
}

#[derive(serde::Serialize)]
struct ChangeTimingSummary {
    stage_timings_recorded: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    stage_timings: Option<crate::verification_timing::LandingStageTimings>,
    verifications: ChangeVerificationTimingSummary,
}

fn build_change_timing_summary(state: &ChangeState) -> Option<ChangeTimingSummary> {
    let stage_timings = state.closure.as_ref().and_then(|c| c.stage_timings.clone());
    let integrated = state
        .closure
        .as_ref()
        .is_some_and(|c| c.outcome == crate::model::Closure::Integrated);
    if !integrated && state.verifications.is_empty() {
        return None;
    }
    let mut runs = 0usize;
    let mut attested = 0usize;
    let mut not_admitted = 0usize;
    let mut legacy_duration_samples = 0usize;
    let mut wall = Vec::new();
    let mut cpu = Vec::new();
    let mut prepare = Vec::new();
    for v in &state.verifications {
        if v.bypass.is_some() {
            continue;
        }
        if v.attested {
            attested += 1;
            continue;
        }
        if v.result == crate::model::VerifyResult::NotAdmitted {
            not_admitted += 1;
            continue;
        }
        runs += 1;
        match v.timing.run_ms {
            Some(ms) => wall.push(ms),
            None if v.duration_ms.is_some() => legacy_duration_samples += 1,
            None => {}
        }
        if let Some(cpu_ms) = crate::gate_work::observed_tree_cpu_ms(&v.timing) {
            cpu.push(cpu_ms);
        }
        if let Some(prep_ms) = v.timing.prepare_ms {
            prepare.push(prep_ms);
        }
    }
    Some(ChangeTimingSummary {
        stage_timings_recorded: stage_timings.is_some(),
        stage_timings,
        verifications: ChangeVerificationTimingSummary {
            runs,
            attested,
            not_admitted,
            legacy_duration_samples,
            wall: super::gate_reports::distributions::MetricDistribution::from_values(wall, runs),
            cpu: super::gate_reports::distributions::MetricDistribution::from_values(cpu, runs),
            prepare: super::gate_reports::distributions::MetricDistribution::from_values(
                prepare, runs,
            ),
        },
    })
}
