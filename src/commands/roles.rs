use super::*;

pub const ROLES_VIEW_SCHEMA: &str = "arc-roles/1";

pub(crate) struct RolesArgs {
    pub change: String,
    pub planned_by: Vec<String>,
    pub orchestrated_by: Vec<String>,
    pub withdraw: Vec<String>,
    pub after_integration: bool,
    pub commit: Vec<String>,
    pub range: Option<String>,
    pub withdraw_correction: Option<String>,
    pub reason: Option<String>,
    pub show: bool,
    pub json: bool,
}

#[derive(serde::Serialize)]
struct RolesView {
    schema: &'static str,
    change_id: String,
    closed: bool,
    original_roles: BTreeMap<String, Vec<String>>,
    effective_roles: BTreeMap<String, Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    commit_exceptions: Vec<crate::trailers::ScopedRoleException>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    conflicts: Vec<crate::trailers::RoleCorrectionConflict>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    corrections: Vec<RoleCorrectionView>,
}

#[derive(serde::Serialize)]
struct RoleCorrectionView {
    status: &'static str,
    #[serde(flatten)]
    entry: crate::state::RoleCorrectionEntry,
}

/// The role assertions a write records. Each value, typed or resolved from
/// the invoking identity, is a fresh coordinate: a placeholder or a session id
/// refuses, and the assertion is omitted instead.
pub(crate) fn assertions(
    ctx: &Ctx,
    planned_by: Vec<String>,
    orchestrated_by: Vec<String>,
) -> Result<BTreeMap<String, Vec<String>>> {
    let mut roles = BTreeMap::new();
    for (role, values) in [
        ("Planned-by", planned_by),
        ("Orchestrated-by", orchestrated_by),
    ] {
        for value in values {
            let value = if value.is_empty() {
                invoking_identity(ctx, role)?
            } else {
                value.trim().to_string()
            };
            let entry = roles.entry(role.to_string()).or_insert_with(Vec::new);
            if !entry.contains(&value) {
                entry.push(value);
            }
        }
    }
    crate::trailers::validate_roles(&roles)?;
    for (role, values) in &roles {
        for value in values {
            if let Some(defect) =
                crate::coordinate::coordinate_defect(value, ctx.session.as_deref())
            {
                bail!(
                    "{role} value {value:?}: {}; omit the assertion",
                    defect.reason()
                );
            }
        }
    }
    Ok(roles)
}

/// The coordinate a role flag given without a value stands for: a declared
/// person's own `Name <email>`, or else the invocation's resolved harness and
/// model, under a declared actor or one arc derived from the harness session.
/// A role assertion is no approval, so a derived actor may make one; an
/// identity assumed from git config is nobody's claim and stands for none.
fn invoking_identity(ctx: &Ctx, role: &str) -> Result<String> {
    const REMEDY: &str = "omit the role, or pass a real coordinate as its value";
    if ctx.actor_source.declared()
        && ctx.actor.contains('<')
        && crate::trailers::value_is_readable(&ctx.actor)
    {
        return Ok(ctx.actor.trim().to_string());
    }
    if ctx.actor_source == ActorSource::GitFallback {
        bail!(
            "{role} without a value requires a declared invoking identity or one derived from \
             the harness session (`eval \"$(arc env)\"`); pass --actor, or {REMEDY}"
        );
    }
    let model = ctx.resolve_model().model;
    let (Some(harness), Some(model)) = (ctx.harness.as_deref(), model) else {
        bail!("{role} without a value has unresolved harness or model; {REMEDY}");
    };
    if let Some(defect) =
        crate::coordinate::coordinate_defect(&format!("{harness}:{model}"), ctx.session.as_deref())
    {
        bail!(
            "{role} without a value resolves harness {harness:?} and model {model:?}: {}; {REMEDY}",
            defect.reason()
        );
    }
    Ok(format!("{harness}:{model}"))
}

fn parse_withdrawals(withdraw: Vec<String>) -> Result<BTreeMap<String, Vec<String>>> {
    let mut withdrawn = BTreeMap::new();
    for withdrawal in withdraw {
        let (role, value) = withdrawal
            .split_once('=')
            .ok_or_else(|| anyhow::anyhow!("--withdraw requires ROLE=VALUE"))?;
        let trimmed = value.trim().to_string();
        let entry = withdrawn.entry(role.to_string()).or_insert_with(Vec::new);
        if !entry.contains(&trimmed) {
            entry.push(trimmed);
        }
    }
    crate::trailers::validate_roles(&withdrawn)?;
    Ok(withdrawn)
}

/// Exact shipped commit SHAs (parents before children) belonging to an
/// integrated change.
pub(crate) fn shipped_commits(cwd: &Path, state: &ChangeState) -> Result<Vec<String>> {
    let Some(closure) = state
        .closure
        .as_ref()
        .filter(|closure| closure.outcome == Closure::Integrated)
    else {
        bail!("change {} is not integrated", state.change_id);
    };
    if let (Some(base), Some(head)) = (closure.range_base(), closure.integrated_commit.as_deref()) {
        if let Ok(commits) = gitio::range_commits(cwd, base, head) {
            if !commits.is_empty() {
                return Ok(commits);
            }
        }
    }
    if !closure.correspondence.is_empty() {
        let mut commits = Vec::new();
        for pair in &closure.correspondence {
            if !commits.contains(&pair.landed) {
                commits.push(pair.landed.clone());
            }
        }
        if !commits.is_empty() {
            return Ok(commits);
        }
    }
    if let Some(head) = closure.integrated_commit.as_deref() {
        let fallback_base = state
            .debt_subject_patchset()
            .map(|ps| ps.base.as_str())
            .unwrap_or(state.base.as_str());
        if gitio::is_ancestor(cwd, fallback_base, head).unwrap_or(false) {
            let commits = gitio::range_commits(cwd, fallback_base, head)?;
            if !commits.is_empty() {
                return Ok(commits);
            }
        }
        if gitio::commit_exists(cwd, head).unwrap_or(false) {
            return Ok(vec![head.to_string()]);
        }
    }
    bail!(
        "integrated change {} has no resolvable shipped commits in Git",
        state.change_id
    )
}

pub(crate) fn shipped_commits_best_effort(cwd: &Path, state: &ChangeState) -> Option<Vec<String>> {
    if state
        .closure
        .as_ref()
        .is_some_and(|closure| closure.outcome == Closure::Integrated)
    {
        shipped_commits(cwd, state).ok()
    } else {
        None
    }
}

fn resolve_correction_scope(
    cwd: &Path,
    state: &ChangeState,
    commits: &[String],
    range: Option<&str>,
) -> Result<crate::model::RoleCorrectionScope> {
    if !commits.is_empty() && range.is_some() {
        bail!("--commit and --range cannot be combined");
    }
    if commits.is_empty() && range.is_none() {
        return Ok(crate::model::RoleCorrectionScope::Change);
    }
    let shipped = shipped_commits(cwd, state)?;
    let shipped_set: BTreeSet<&str> = shipped.iter().map(String::as_str).collect();
    if !commits.is_empty() {
        let mut resolved = Vec::new();
        for rev in commits {
            let sha = gitio::rev_parse(cwd, rev)
                .with_context(|| format!("cannot resolve commit {rev:?}"))?;
            if !shipped_set.contains(sha.as_str()) {
                bail!(
                    "commit {} ({}) does not belong to integrated change {}",
                    rev,
                    &sha[..sha.len().min(8)],
                    state.change_id
                );
            }
            if !resolved.contains(&sha) {
                resolved.push(sha);
            }
        }
        return Ok(crate::model::RoleCorrectionScope::Commits { commits: resolved });
    }
    let spec = range.expect("range checked above");
    let Some((base_rev, head_rev)) = spec.split_once("..") else {
        bail!("--range requires BASE..HEAD");
    };
    if base_rev.trim().is_empty()
        || head_rev.trim().is_empty()
        || head_rev.starts_with('.')
        || base_rev.ends_with('.')
    {
        bail!("invalid --range {spec:?}: expected two-dot BASE..HEAD");
    }
    let base = gitio::rev_parse(cwd, base_rev.trim())
        .with_context(|| format!("cannot resolve range base {:?}", base_rev.trim()))?;
    let head = gitio::rev_parse(cwd, head_rev.trim())
        .with_context(|| format!("cannot resolve range head {:?}", head_rev.trim()))?;
    if !gitio::is_ancestor(cwd, &base, &head)? {
        bail!(
            "range base {} is not an ancestor of range head {}",
            base_rev.trim(),
            head_rev.trim()
        );
    }
    let resolved = gitio::range_commits(cwd, &base, &head)?;
    if resolved.is_empty() {
        bail!("--range {spec:?} selects no commits");
    }
    for sha in &resolved {
        if !shipped_set.contains(sha.as_str()) {
            bail!(
                "range {spec:?} includes commit {}, which does not belong to integrated change {}",
                &sha[..sha.len().min(8)],
                state.change_id
            );
        }
    }
    Ok(crate::model::RoleCorrectionScope::Range {
        base,
        head,
        commits: resolved,
    })
}

fn normalized_scope_commits(scope: &crate::model::RoleCorrectionScope) -> Option<BTreeSet<&str>> {
    scope
        .commits()
        .map(|commits| commits.iter().map(String::as_str).collect())
}

fn check_duplicate_or_conflict(
    state: &ChangeState,
    scope: &crate::model::RoleCorrectionScope,
    asserted: &BTreeMap<String, Vec<String>>,
    withdrawn: &BTreeMap<String, Vec<String>>,
) -> Result<Option<String>> {
    let new_commits = normalized_scope_commits(scope);
    let touched_roles: BTreeSet<&str> = asserted
        .keys()
        .chain(withdrawn.keys())
        .map(String::as_str)
        .collect();

    for entry in state
        .role_corrections
        .iter()
        .filter(|entry| entry.is_active())
    {
        let entry_commits = normalized_scope_commits(&entry.scope);
        if entry_commits == new_commits
            && entry.asserted == *asserted
            && entry.withdrawn == *withdrawn
        {
            return Ok(Some(entry.event_id.clone()));
        }
    }

    for entry in state
        .role_corrections
        .iter()
        .filter(|entry| entry.is_active())
    {
        let entry_commits = normalized_scope_commits(&entry.scope);
        match (&new_commits, &entry_commits) {
            (None, None) => {
                for role in &touched_roles {
                    if entry.touches_role(role) {
                        bail!(
                            "conflicting active change-wide {role} correction {} on {}; withdraw it first with `arc roles {} --after-integration --withdraw-correction {}`",
                            entry.event_id,
                            state.change_id,
                            state.change_id,
                            entry.event_id
                        );
                    }
                }
            }
            (Some(new_set), Some(existing_set)) => {
                let overlap: Vec<&str> = new_set
                    .intersection(existing_set)
                    .copied()
                    .map(|sha| &sha[..sha.len().min(8)])
                    .collect();
                if !overlap.is_empty() {
                    for role in &touched_roles {
                        if entry.touches_role(role) {
                            bail!(
                                "conflicting active {role} correction {} on {} covering {}; withdraw it first with `arc roles {} --after-integration --withdraw-correction {}`",
                                entry.event_id,
                                state.change_id,
                                overlap.join(", "),
                                state.change_id,
                                entry.event_id
                            );
                        }
                    }
                }
            }
            // A commit- or range-scoped correction may narrow a change-wide
            // correction (and vice versa) without conflict.
            (Some(_), None) | (None, Some(_)) => {}
        }
    }

    Ok(None)
}

fn show_roles(ctx: &Ctx, reference: &str, json: bool) -> Result<()> {
    let store = ctx.store()?;
    let (_, state) = ctx.load_state(&store, reference)?;
    let shipped = shipped_commits_best_effort(&ctx.cwd, &state);
    let view_data = crate::trailers::effective_roles_for_change(&state, shipped.as_deref());
    let corrections: Vec<RoleCorrectionView> = state
        .role_corrections
        .iter()
        .map(|entry| RoleCorrectionView {
            status: if entry.is_active() {
                "active"
            } else {
                "withdrawn"
            },
            entry: entry.clone(),
        })
        .collect();
    let closed = state.closure.is_some();
    if json {
        let out = RolesView {
            schema: ROLES_VIEW_SCHEMA,
            change_id: state.change_id.clone(),
            closed,
            original_roles: view_data.original,
            effective_roles: view_data.effective,
            commit_exceptions: view_data.commit_exceptions,
            conflicts: view_data.conflicts,
            corrections,
        };
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(());
    }
    println!("change: {}", state.change_id);
    println!("state: {}", if closed { "closed" } else { "open" });
    println!("original pre-integration assertions:");
    if view_data.original.is_empty() {
        println!("  (none)");
    } else {
        for (role, values) in &view_data.original {
            for value in values {
                println!("  {role}: {value}");
            }
        }
    }
    println!("effective contribution roles:");
    if view_data.effective.is_empty() {
        println!("  (none)");
    } else {
        for (role, values) in &view_data.effective {
            for value in values {
                println!("  {role}: {value}");
            }
        }
    }
    if !view_data.commit_exceptions.is_empty() {
        println!("commit-scoped exceptions:");
        for exception in &view_data.commit_exceptions {
            let roles: Vec<String> = exception
                .roles
                .iter()
                .map(|(role, values)| {
                    if values.is_empty() {
                        format!("{role}: (none)")
                    } else {
                        format!("{role}: {}", values.join(", "))
                    }
                })
                .collect();
            let reason = exception
                .reason
                .as_deref()
                .map(|r| format!(" — {r}"))
                .unwrap_or_default();
            println!(
                "  {} ({}): {}{reason}",
                exception.correction_event_id,
                exception.scope.describe(),
                roles.join("; ")
            );
        }
    }
    if !view_data.conflicts.is_empty() {
        println!("conflicts:");
        for conflict in &view_data.conflicts {
            println!("  {}", conflict.detail);
        }
    }
    if !corrections.is_empty() {
        println!("post-integration corrections:");
        for item in &corrections {
            let reason = item
                .entry
                .reason
                .as_deref()
                .map(|r| format!("; reason: {r}"))
                .unwrap_or_default();
            println!(
                "  {} [{}] by {} on {}{reason}",
                item.entry.event_id,
                item.status,
                item.entry.actor,
                item.entry.scope.describe()
            );
            if let Some(withdrawal) = &item.entry.withdrawal {
                let w_reason = withdrawal
                    .reason
                    .as_deref()
                    .map(|r| format!(" ({r})"))
                    .unwrap_or_default();
                println!(
                    "    withdrawn by {} ({}){w_reason}",
                    withdrawal.actor, withdrawal.event_id
                );
            }
        }
    }
    Ok(())
}

pub(crate) fn record(ctx: &Ctx, args: RolesArgs) -> Result<()> {
    if args.show {
        if args.after_integration
            || !args.planned_by.is_empty()
            || !args.orchestrated_by.is_empty()
            || !args.withdraw.is_empty()
            || !args.commit.is_empty()
            || args.range.is_some()
            || args.withdraw_correction.is_some()
            || args.reason.is_some()
        {
            bail!("--show cannot be combined with role assertion or correction flags");
        }
        return show_roles(ctx, &args.change, args.json);
    }
    if args.json {
        bail!("--json on `arc roles` requires --show");
    }

    let has_post_only_flags = !args.commit.is_empty()
        || args.range.is_some()
        || args.withdraw_correction.is_some()
        || args.reason.is_some();
    if has_post_only_flags && !args.after_integration {
        bail!("--commit, --range, --withdraw-correction, and --reason require --after-integration");
    }

    if let Some(reason) = &args.reason {
        if reason.trim().is_empty() {
            bail!("--reason must not be blank");
        }
    }

    if args.after_integration {
        if let Some(target_id) = args.withdraw_correction {
            if !args.planned_by.is_empty()
                || !args.orchestrated_by.is_empty()
                || !args.withdraw.is_empty()
                || !args.commit.is_empty()
                || args.range.is_some()
            {
                bail!(
                    "--withdraw-correction cannot be combined with --planned-by, --orchestrated-by, --withdraw, --commit, or --range"
                );
            }
            let store = ctx.store()?;
            let (change_id, _transition, state) = locked_state(&store, &args.change)?;
            let payload = Payload::RoleCorrectionWithdrawn {
                correction_event_id: target_id.trim().to_string(),
                reason: args.reason.map(|r| r.trim().to_string()),
            };
            ensure_append_allowed(&state, &payload)?;
            let Some(existing) = state
                .role_corrections
                .iter()
                .find(|entry| entry.event_id == target_id.trim())
            else {
                bail!(
                    "unknown role correction {:?} on {change_id}",
                    target_id.trim()
                );
            };
            if let Some(withdrawal) = &existing.withdrawal {
                bail!(
                    "role correction {} on {change_id} is already withdrawn by {}",
                    existing.event_id,
                    withdrawal.event_id
                );
            }
            let mut event = ctx.event(&store, &change_id, payload)?;
            store.append_local_event(&mut event)?;
            println!(
                "withdrew post-integration role correction {} on {change_id} (event {}; commits, closure authorization, approvals, and review debt unchanged)",
                existing.event_id, event.event_id
            );
            return Ok(());
        }

        let asserted = assertions(ctx, args.planned_by, args.orchestrated_by)?;
        let withdrawn = parse_withdrawals(args.withdraw)?;
        if asserted.is_empty() && withdrawn.is_empty() {
            bail!(
                "roles --after-integration requires at least one --planned-by, --orchestrated-by, --withdraw, or --withdraw-correction"
            );
        }
        for (role, values) in &asserted {
            if let Some(removed) = withdrawn.get(role) {
                for value in values {
                    if removed.contains(value) {
                        bail!("cannot both assert and withdraw {role}: {value} in one correction");
                    }
                }
            }
        }
        let store = ctx.store()?;
        let (change_id, _transition, state) = locked_state(&store, &args.change)?;
        let probe = Payload::RoleCorrectionRecorded {
            scope: crate::model::RoleCorrectionScope::Change,
            asserted: asserted.clone(),
            withdrawn: withdrawn.clone(),
            reason: None,
        };
        ensure_append_allowed(&state, &probe)?;
        let scope =
            resolve_correction_scope(&ctx.cwd, &state, &args.commit, args.range.as_deref())?;
        if let Some(existing_id) =
            check_duplicate_or_conflict(&state, &scope, &asserted, &withdrawn)?
        {
            println!(
                "role correction already active as {existing_id} on {change_id}; nothing recorded"
            );
            return Ok(());
        }
        let scope_desc = scope.describe();
        let payload = Payload::RoleCorrectionRecorded {
            scope,
            asserted,
            withdrawn,
            reason: args.reason.map(|r| r.trim().to_string()),
        };
        let mut event = ctx.event(&store, &change_id, payload)?;
        store.append_local_event(&mut event)?;
        println!(
            "recorded post-integration role correction {} on {change_id} ({scope_desc}; ledger-only, original assertions and commits unchanged)",
            event.event_id
        );
        return Ok(());
    }

    let asserted = assertions(ctx, args.planned_by, args.orchestrated_by)?;
    let withdrawn = parse_withdrawals(args.withdraw)?;
    if asserted.is_empty() && withdrawn.is_empty() {
        bail!("roles requires at least one --planned-by, --orchestrated-by, or --withdraw");
    }
    let store = ctx.store()?;
    let (change_id, _transition, state) = locked_state(&store, &args.change)?;
    if let Err(err) = append(ctx, &store, &change_id, &state, asserted, withdrawn) {
        if state
            .closure
            .as_ref()
            .is_some_and(|closure| closure.outcome == Closure::Integrated)
        {
            bail!(
                "{err}. Pre-integration assertions are immutable; to record an append-only \
                 ledger-only correction, pass --after-integration (with optional --commit <rev> \
                 or --range <base>..<head> and --reason <text>)"
            );
        }
        return Err(err);
    }
    println!("recorded contribution roles on {change_id}");
    Ok(())
}

pub(crate) fn append(
    ctx: &Ctx,
    store: &Store,
    change_id: &str,
    state: &ChangeState,
    asserted: BTreeMap<String, Vec<String>>,
    withdrawn: BTreeMap<String, Vec<String>>,
) -> Result<()> {
    if asserted.is_empty() && withdrawn.is_empty() {
        return Ok(());
    }
    let payload = Payload::ChangeRolesAsserted {
        asserted: asserted.clone(),
        withdrawn,
    };
    ensure_append_allowed(state, &payload)?;
    store.append_local_event(&mut ctx.event(store, change_id, payload)?)?;
    advise_unsupported_roles(ctx, store, change_id, state, &asserted);
    Ok(())
}

/// Advise when an asserted `Orchestrated-by` has no recorded dispatch or other
/// participant's patchset yet, or when `Planned-by` matches the sole recorded
/// implementer across existing patchsets.
fn advise_unsupported_roles(
    ctx: &Ctx,
    store: &Store,
    change_id: &str,
    state: &ChangeState,
    asserted: &BTreeMap<String, Vec<String>>,
) {
    let orchestrated = asserted
        .get("Orchestrated-by")
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let planned = asserted.get("Planned-by").map(Vec::as_slice).unwrap_or(&[]);
    if orchestrated.is_empty() && (planned.is_empty() || state.patchsets.is_empty()) {
        return;
    }
    let has_dispatch = has_recorded_dispatch(store, change_id);
    if !orchestrated.is_empty() && !has_dispatch {
        for value in orchestrated {
            let has_other_participant = state.patchsets.iter().any(|patchset| {
                let impls = crate::trailers::patchset_implementers(state, patchset);
                if !impls.is_empty() {
                    impls
                        .iter()
                        .any(|coord| !crate::trailers::same_participant(coord, value))
                } else {
                    patchset.effective_author() != ctx.actor
                }
            });
            if !has_other_participant {
                let quoted = crate::context::shell_quote(&format!("Orchestrated-by={value}"));
                eprintln!(
                    "advice: Orchestrated-by: {value} asserted on {change_id} with no recorded \
                     dispatch or other participant's patchset; Orchestrated-by credits \
                     coordinating at least one other participant whose work landed (omit or \
                     withdraw with `arc roles {change_id} --withdraw {quoted}` if this change \
                     stays solo)"
                );
            }
        }
    }
    if !planned.is_empty() && !state.patchsets.is_empty() && !has_dispatch {
        let all_impls: Vec<String> = state
            .patchsets
            .iter()
            .flat_map(|patchset| crate::trailers::patchset_implementers(state, patchset))
            .collect();
        if !all_impls.is_empty() {
            for value in planned {
                if all_impls
                    .iter()
                    .all(|coord| crate::trailers::same_participant(coord, value))
                {
                    let quoted = crate::context::shell_quote(&format!("Planned-by={value}"));
                    eprintln!(
                        "advice: Planned-by: {value} asserted on {change_id} whose recorded \
                         patchsets are solely implemented by the same participant; Planned-by \
                         credits a plan another participant implemented (omit or withdraw with \
                         `arc roles {change_id} --withdraw {quoted}` if this change stays solo)"
                    );
                }
            }
        }
    }
}

fn has_recorded_dispatch(store: &Store, change_id: &str) -> bool {
    let Ok(read) = store.read() else {
        return false;
    };
    let Ok(repository_events) = read.repository_events() else {
        return false;
    };
    super::run::rounds(repository_events)
        .into_iter()
        .any(|round| match &round.subject {
            Some(super::run::RunSubject::Change { id }) => {
                id == change_id
                    || store
                        .resolve_change(id)
                        .is_ok_and(|resolved| resolved == change_id)
            }
            _ => false,
        })
}

/// Resolve a commit's pre-integration baseline roles and owning patchset
/// implementers within the change's commit range (matching B008 phase scoping).
fn commit_baseline(
    cwd: &Path,
    state: &ChangeState,
    commit_sha: &str,
    range_base: Option<&str>,
    range_head: Option<&str>,
) -> (BTreeMap<String, Vec<String>>, Option<Vec<String>>) {
    let (Some(base), Some(head)) = (range_base, range_head) else {
        return (state.contribution_roles.clone(), None);
    };
    let Ok(commits_with_parents) = gitio::range_commits_with_parents(cwd, base, head) else {
        return (state.contribution_roles.clone(), None);
    };
    let Some(target_idx) = commits_with_parents
        .iter()
        .position(|(sha, _)| sha == commit_sha)
    else {
        return (state.contribution_roles.clone(), None);
    };

    let sha_to_idx: std::collections::HashMap<&str, usize> = commits_with_parents
        .iter()
        .enumerate()
        .map(|(idx, (sha, _))| (sha.as_str(), idx))
        .collect();
    let ancestors_of = |start_sha: &str| -> Option<Vec<bool>> {
        let &start_idx = sha_to_idx.get(start_sha)?;
        let mut visited = vec![false; commits_with_parents.len()];
        let mut stack = vec![start_idx];
        visited[start_idx] = true;
        while let Some(idx) = stack.pop() {
            for parent in &commits_with_parents[idx].1 {
                if let Some(&parent_idx) = sha_to_idx.get(parent.as_str()) {
                    if !visited[parent_idx] {
                        visited[parent_idx] = true;
                        stack.push(parent_idx);
                    }
                }
            }
        }
        Some(visited)
    };

    let mut latest_by_head: BTreeMap<&str, usize> = BTreeMap::new();
    for (idx, patchset) in state.patchsets.iter().enumerate() {
        if sha_to_idx.contains_key(patchset.head.as_str()) {
            latest_by_head.insert(patchset.head.as_str(), idx);
        }
    }
    let mut live_indices: Vec<usize> = latest_by_head.into_values().collect();
    live_indices.sort_unstable();
    let mut ancestor_cache: BTreeMap<usize, Vec<bool>> = BTreeMap::new();
    let mut owner_ps: Option<usize> = None;
    for ps_idx in &live_indices {
        if let Some(mask) = ancestors_of(&state.patchsets[*ps_idx].head) {
            if owner_ps.is_none() && mask[target_idx] {
                owner_ps = Some(*ps_idx);
            }
            ancestor_cache.insert(*ps_idx, mask);
        }
    }
    for meta in state.contribution_role_meta.values() {
        if let Some(after_idx) = meta.after_patchset {
            if let std::collections::btree_map::Entry::Vacant(entry) =
                ancestor_cache.entry(after_idx)
            {
                if let Some(patchset) = state.patchsets.get(after_idx) {
                    if let Some(mask) = ancestors_of(&patchset.head) {
                        entry.insert(mask);
                    }
                }
            }
        }
    }

    let is_after = |after_ps: Option<usize>| -> bool {
        let Some(after_idx) = after_ps else {
            return true;
        };
        if let Some(mask) = ancestor_cache.get(&after_idx) {
            !mask[target_idx]
        } else {
            owner_ps.is_some_and(|m| state.patchset_origin_index(m) > after_idx)
        }
    };

    let mut baseline = BTreeMap::new();
    if let Some(values) = state.contribution_roles.get("Planned-by") {
        let kept: Vec<String> = values
            .iter()
            .filter(|value| {
                let after_ps = state
                    .contribution_role_meta
                    .get(&("Planned-by".to_string(), (*value).clone()))
                    .and_then(|meta| meta.after_patchset);
                is_after(after_ps)
            })
            .cloned()
            .collect();
        if !kept.is_empty() {
            baseline.insert("Planned-by".to_string(), kept);
        }
    }
    if let Some(values) = state.contribution_roles.get("Orchestrated-by") {
        let eligible: Vec<(&str, Option<usize>)> = values
            .iter()
            .filter_map(|value| {
                let after_ps = state
                    .contribution_role_meta
                    .get(&("Orchestrated-by".to_string(), value.clone()))
                    .and_then(|meta| meta.after_patchset);
                is_after(after_ps).then_some((value.as_str(), after_ps))
            })
            .collect();
        if let Some(latest_phase) = eligible.iter().map(|(_, after_ps)| *after_ps).max() {
            let kept: Vec<String> = eligible
                .into_iter()
                .filter(|(_, after_ps)| *after_ps == latest_phase)
                .map(|(value, _)| value.to_string())
                .collect();
            if !kept.is_empty() {
                baseline.insert("Orchestrated-by".to_string(), kept);
            }
        }
    }

    let implementers =
        owner_ps.map(|idx| crate::trailers::patchset_implementers(state, &state.patchsets[idx]));
    (baseline, implementers)
}

pub(crate) fn print(ctx: &Ctx, reference: &str, commit: Option<&str>, json: bool) -> Result<()> {
    let store = ctx.store()?;
    let (_, mut state) = ctx.load_state(&store, reference)?;
    let declarations = crate::declarations::for_change(&ctx.cwd, &state)?;
    state.set_review_context(declarations.review_context.clone());
    let current_head = if state.is_closed() {
        state.closed_head().map(str::to_string)
    } else {
        gitio::branch_head(&ctx.cwd, &state.branch).ok()
    };
    let target_head = if state.closure.is_some() {
        None
    } else {
        gitio::branch_head(&ctx.cwd, &state.target_branch).ok()
    };
    let merged_tree = match (&current_head, &target_head) {
        (Some(head), Some(target)) => gitio::merge_outcome(&ctx.cwd, target, head)
            .ok()
            .and_then(|merge| merge.tree),
        _ => None,
    };
    let open_prereq_heads = if state.closure.is_some() || state.blocked_by.is_empty() {
        Vec::new()
    } else {
        let states = store.readable_states_shared()?;
        crate::status::open_prerequisite_heads(&ctx.cwd, &state, &states)
    };
    let danger = crate::status::DangerScope::resolve(
        &state,
        &declarations.policy,
        &ctx.cwd,
        current_head.as_deref(),
        crate::status::DangerResolveContext {
            target_head: target_head.as_deref(),
            merged_tree: merged_tree.as_deref(),
            floor: crate::status::DangerFloor {
                open_prerequisite_heads: &open_prereq_heads,
                landing_earlier_heads: &[],
            },
        },
    );
    let review = crate::trailers::ReviewProjection {
        current_head: current_head.as_deref(),
        policy: &declarations.policy,
        danger: &danger,
    };

    let projection = if let Some(commit_rev) = commit {
        let commit_sha = gitio::rev_parse(&ctx.cwd, commit_rev)
            .with_context(|| format!("cannot resolve commit {commit_rev:?}"))?;
        let (range_base, range_head, allowed_commits) = if let Some(closure) = &state.closure {
            let commits = shipped_commits(&ctx.cwd, &state)?;
            let base = closure.range_base().map(str::to_string).or_else(|| {
                state
                    .debt_subject_patchset()
                    .map(|ps| ps.base.clone())
                    .or_else(|| Some(state.base.clone()))
            });
            let head = closure.integrated_commit.clone();
            (base, head, commits)
        } else {
            let head = current_head.clone().ok_or_else(|| {
                anyhow::anyhow!("change branch {} head is unreadable", state.branch)
            })?;
            let base = gitio::merge_base(&ctx.cwd, &state.target_branch, &head)
                .unwrap_or_else(|_| state.base.clone());
            let commits = gitio::range_commits(&ctx.cwd, &base, &head)?;
            (Some(base), Some(head), commits)
        };
        if !allowed_commits.contains(&commit_sha) {
            bail!(
                "commit {} ({}) does not belong to change {}",
                commit_rev,
                &commit_sha[..commit_sha.len().min(8)],
                state.change_id
            );
        }
        let (baseline_roles, commit_implementers) = commit_baseline(
            &ctx.cwd,
            &state,
            &commit_sha,
            range_base.as_deref(),
            range_head.as_deref(),
        );
        crate::trailers::for_commit(
            &state,
            &review,
            &commit_sha,
            &baseline_roles,
            commit_implementers.as_deref(),
        )
    } else {
        let shipped = if !state.role_corrections.is_empty() {
            shipped_commits_best_effort(&ctx.cwd, &state)
        } else {
            None
        };
        crate::trailers::for_change_with_shipped(&state, &review, shipped.as_deref())
    };

    if json {
        println!("{}", serde_json::to_string_pretty(&projection)?);
    } else {
        for line in projection.trailers {
            println!("{line}");
        }
        for note in projection.notes {
            eprintln!("note: {note}");
        }
    }
    Ok(())
}
