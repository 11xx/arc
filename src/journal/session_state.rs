use super::*;

/// Write a handoff, optionally with its mechanical half derived rather than
/// transcribed. The derivation runs before the body is read: with
/// `--body-file -` a caller standing outside a repository would otherwise
/// wait on stdin for a write that cannot happen.
///
/// A named checkpoint is resolved first too, so a name this repository does
/// not record refuses before anything is written.
#[allow(clippy::too_many_arguments)]
pub(super) fn handoff(
    ctx: &Ctx,
    write: KindWrite,
    derive: bool,
    checkpoint: Option<&str>,
    release_claims: bool,
    scan_ledger: bool,
    related_projects: &[String],
    include_delegates: bool,
) -> Result<i32> {
    let checkpoint = checkpoint
        .map(|name| crate::commands::checkpoint_handoff_line(&ctx.cwd, name))
        .transpose()?;
    let (state, link) = if derive {
        let (state, link) = derived_state(ctx, Utc::now(), related_projects, include_delegates)?;
        (Some(state), link)
    } else {
        (None, None)
    };
    let prelude = match (state, checkpoint) {
        (Some(state), Some(line)) => Some(format!("{state}\n{line}")),
        (state, line) => state.or(line),
    };
    let code = note(
        ctx,
        JournalKind::Handoff,
        &write,
        prelude.as_deref(),
        None,
        link,
    )?;
    if code == 0 && release_claims {
        release_session_claims(ctx, scan_ledger)?;
    }
    Ok(code)
}

/// Release every live claim held by the acting session across open ledger
/// changes (when a repository ledger exists and `scan_ledger` is true) and
/// unconsumed journal artifacts (recording `outcome = "paused"`).
pub(super) fn release_session_claims(ctx: &Ctx, scan_ledger: bool) -> Result<()> {
    let (caller_harness, caller_session) = identity(ctx);
    let caller_actor = claim_actor(ctx);
    if caller_harness.is_none() && caller_session.is_none() && caller_actor.is_none() {
        println!("released claims: none");
        return Ok(());
    }
    let owns = |owner: &ClaimIdentity| -> bool {
        if let (Some(harness), Some(session)) =
            (caller_harness.as_deref(), caller_session.as_deref())
        {
            owner.harness == harness && owner.session == session
        } else {
            caller_actor
                .as_deref()
                .is_some_and(|actor| owner.actor == actor)
        }
    };
    let now = Utc::now();
    let mut released: Vec<String> = Vec::new();

    if scan_ledger {
        if let Ok(root) = Store::resolve_root(&ctx.cwd) {
            if let Ok(Some(store)) = Store::open_at_for(&root, &ctx.cwd) {
                if let Ok(states) = store.readable_states() {
                    let mut candidate_ids: Vec<(String, String)> = states
                        .values()
                        .filter(|state| !state.is_closed())
                        .filter_map(|state| {
                            let claim = state.claim.as_ref()?;
                            let timing = state::claim_timing_at(claim, now);
                            (timing.active && owns(&claim.owner))
                                .then(|| (state.change_id.clone(), claim.claim_id.clone()))
                        })
                        .collect();
                    candidate_ids.sort_by(|a, b| a.0.cmp(&b.0));
                    for (change_id, expected_claim_id) in candidate_ids {
                        let _transition = store.lock_transition(&change_id)?;
                        let state = store.state(&change_id)?;
                        if state.is_closed() {
                            continue;
                        }
                        let Some(existing) = state.claim.as_ref() else {
                            continue;
                        };
                        if existing.claim_id != expected_claim_id
                            || !state::claim_timing_at(existing, now).active
                            || !owns(&existing.owner)
                        {
                            continue;
                        }
                        let mut event = ctx.event_at(
                            &store,
                            &change_id,
                            now,
                            crate::model::Payload::ClaimReleased {
                                claim_id: existing.claim_id.clone(),
                            },
                        )?;
                        event.actor = existing.owner.actor.clone();
                        event.harness = Some(existing.owner.harness.clone());
                        event.session = Some(existing.owner.session.clone());
                        store.append_local_event(&mut event)?;
                        released.push(change_id);
                    }
                }
            }
        }
    }

    if let Ok(dir) = resolve_dir(&ctx.cwd) {
        if dir.is_dir() {
            let _lock = lock_journal_transition(&dir)?;
            let events = read_events(&dir)?;
            let consumed = consumed_files(&events);
            let mut claimed_files: BTreeMap<String, String> = BTreeMap::new();
            for event in &events {
                if event.event == "claim-set" {
                    if let Some(file) = event.file.as_deref() {
                        if !consumed.contains(file) {
                            claimed_files
                                .entry(file.to_string())
                                .or_insert_with(|| event.topic.clone());
                        }
                    }
                }
            }
            for (file, fallback_topic) in claimed_files {
                let open = open_artifact_claims(&events, &file);
                let Some(mine) = open.iter().rev().find(|claim| {
                    state::claim_timing_at(&claim.state, now).active && owns(&claim.state.owner)
                }) else {
                    continue;
                };
                let topic = parse_artifact_name(&file)
                    .map(|(_, topic, _)| topic)
                    .unwrap_or(fallback_topic);
                let mut event = JournalEvent::base(ctx, now, &topic, "claim-released");
                event.file = Some(file.clone());
                event.claim_id = Some(mine.state.claim_id.clone());
                event.outcome = Some("paused".to_string());
                append_event(ctx, &dir, &event)?;
                released.push(file);
            }
        }
    }

    if released.is_empty() {
        println!("released claims: none");
    } else {
        for item in released {
            println!("released claim: {item}");
        }
    }
    Ok(())
}

/// The mechanical half of a handoff, read from the repository at the moment
/// of writing. Branch, head, distance from the target, worktree, change,
/// queue depth and installed build are all derivable, and transcribing them
/// by hand is most of what makes a handoff expensive enough to skip; deriving
/// them leaves a session spending its effort on what it learned.
///
/// A fact this repository cannot answer renders as `unknown` rather than
/// being dropped, because an absent line is indistinguishable from a fact
/// nobody thought to record. The section is Markdown to be scanned, one fact
/// per line, and nothing here is meant to be parsed back.
pub(super) fn derived_child_changes_markdown(
    cwd: &Path,
    current_branch: &str,
    states: &BTreeMap<String, ChangeState>,
    now: DateTime<Utc>,
) -> Option<String> {
    let mut children: Vec<&ChangeState> = states
        .values()
        .filter(|state| state.closure.is_none() && state.target_branch == current_branch)
        .collect();
    if children.is_empty() {
        return None;
    }
    children.sort_by(|a, b| a.change_id.cmp(&b.change_id));
    let mut out = format!("\n### Child changes targeting {current_branch}\n\n");
    out.push_str("| Change | Branch | Worktree | Ahead/Behind | Tree | Claim |\n");
    out.push_str("| --- | --- | --- | --- | --- | --- |\n");
    for state in children {
        let ahead_behind = match (
            gitio::ahead_count(cwd, current_branch, &state.branch).ok(),
            gitio::ahead_count(cwd, &state.branch, current_branch).ok(),
        ) {
            (Some(ahead), Some(behind)) => format!("+{ahead}/-{behind}"),
            _ => "unknown".to_string(),
        };
        let (wt_display, tree_display) = match state.worktree.as_deref() {
            Some(wt) if Path::new(wt).is_dir() => {
                let tree = match gitio::is_clean(Path::new(wt)) {
                    Ok(true) => "clean",
                    Ok(false) => "dirty",
                    Err(_) => "unknown",
                };
                (wt.to_string(), tree)
            }
            Some(wt) => (wt.to_string(), "missing"),
            None => ("none".to_string(), "none"),
        };
        let claim = claim_label(state, now);
        out.push_str(&format!(
            "| `{}` | `{}` | `{}` | {} | {} | {} |\n",
            state.change_id, state.branch, wt_display, ahead_behind, tree_display, claim
        ));
    }
    Some(out)
}

pub(super) fn derived_related_projects_markdown(
    worktree: &Path,
    related_projects: &[String],
    current_t3_link: Option<&str>,
) -> Option<String> {
    if related_projects.is_empty() && current_t3_link.is_none() {
        return None;
    }
    let current_root = config::resolved(worktree);
    let parent = current_root.parent()?;
    let cfg = config::load().ok()?;
    let mut gaps = Vec::new();
    let discovery = crate::registry::scoped_journal_projects(&cfg, Some(parent), &mut gaps).ok()?;

    let mut matched_explicit: BTreeSet<String> = BTreeSet::new();
    let mut rows: Vec<(bool, String, String)> = Vec::new();
    for project in discovery.projects {
        if !project.reachable || project.retired.is_some() {
            continue;
        }
        let Some(anchor) = project.anchor.as_deref() else {
            continue;
        };
        if !config::admits_path(&current_root, anchor) {
            continue;
        }
        let resolved_anchor = config::resolved(anchor);
        if resolved_anchor == current_root || resolved_anchor.parent() != Some(parent) {
            continue;
        }
        let label = project.label();
        let anchor_name = anchor
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        let explicit_hit = related_projects.iter().find(|req| {
            let trimmed = req.trim();
            !trimmed.is_empty()
                && (trimmed == label
                    || trimmed == anchor_name
                    || config::resolved(Path::new(trimmed)) == resolved_anchor)
        });
        if let Some(req) = explicit_hit {
            matched_explicit.insert(req.trim().to_string());
        }

        let mut open_changes = 0usize;
        let mut thread_open_changes = 0usize;
        if let Some(ledger_root) =
            crate::commands::messaging::sibling_ledger_root_no_spawn(&cfg, anchor)
        {
            if config::admits_path(&current_root, &ledger_root) {
                if let Ok(Some(sibling_store)) = Store::open_at_for(&ledger_root, anchor) {
                    if let Ok((sibling_states, _)) =
                        sibling_store.readable_orientation_states_with_warnings_shared()
                    {
                        for state in sibling_states.values().filter(|s| s.closure.is_none()) {
                            open_changes += 1;
                            if current_t3_link.is_some_and(|link| {
                                crate::commands::messaging::change_matches_exact_link(state, link)
                            }) {
                                thread_open_changes += 1;
                            }
                        }
                    }
                }
            }
        }
        let thread_handoffs = current_t3_link
            .map(|link| unconsumed_thread_handoffs_in(&project.journal_dir, link))
            .unwrap_or_default();

        let is_thread_match = thread_open_changes > 0 || !thread_handoffs.is_empty();
        if explicit_hit.is_none() && !is_thread_match {
            continue;
        }

        let mut parts = vec![format!(
            "{open_changes} open {}",
            if open_changes == 1 {
                "change"
            } else {
                "changes"
            }
        )];
        if thread_open_changes > 0 {
            parts.push(format!("{thread_open_changes} in this thread"));
        }
        if let Some((latest_handoff, _)) = thread_handoffs.first() {
            parts.push(format!("unconsumed handoff: `{latest_handoff}`"));
        }
        let line = format!("- `{label}` (`{}`): {}", anchor.display(), parts.join(", "));
        rows.push((is_thread_match, label, line));
    }

    for req in related_projects {
        let trimmed = req.trim();
        if !trimmed.is_empty() && !matched_explicit.contains(trimmed) {
            rows.push((
                false,
                trimmed.to_string(),
                format!("- `{trimmed}`: not found among reachable sibling projects"),
            ));
        }
    }

    if rows.is_empty() {
        return None;
    }
    rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let mut out = String::from("\n### Related projects\n\n");
    for (_, _, line) in rows {
        out.push_str(&line);
        out.push('\n');
    }
    Some(out)
}

pub(super) fn derived_state(
    ctx: &Ctx,
    now: DateTime<Utc>,
    related_projects: &[String],
    include_delegates: bool,
) -> Result<(String, Option<handoffs::Link>)> {
    let cwd = ctx.cwd.as_path();
    let worktree = gitio::toplevel(cwd).map_err(|_| {
        anyhow::anyhow!(
            "--derive reads repository state; {} is not inside a Git repository",
            cwd.display()
        )
    })?;

    let subject = crate::context::startup::handoff_subject(cwd, &worktree);
    let change = subject.as_ref().map(|(_, state)| state);
    let current_branch = gitio::current_branch(cwd).ok().flatten();
    let head = gitio::head_if_present(cwd)
        .ok()
        .flatten()
        .filter(|h| gitio::is_full_object_id(h));
    let target = change.map(|state| state.target_branch.clone());
    let (ahead, behind) = match &target {
        Some(target) => (
            gitio::ahead_count(cwd, target, "HEAD").ok(),
            gitio::ahead_count(cwd, "HEAD", target).ok(),
        ),
        None => (None, None),
    };
    let repository = gitio::primary_worktree(cwd).ok();
    let tree = match gitio::is_clean(cwd) {
        Ok(true) => Some("clean".to_string()),
        Ok(false) => Some("dirty".to_string()),
        Err(_) => None,
    };
    let open_items = journal_queue_depth(ctx);
    let local_states: BTreeMap<String, ChangeState> = Store::resolve_root(cwd)
        .ok()
        .and_then(|root| Store::open_at_for(&root, cwd).ok().flatten())
        .and_then(|store| store.readable_states().ok())
        .unwrap_or_default();

    let mut section = format!(
        "## State (derived at {})\n\n",
        now.to_rfc3339_opts(SecondsFormat::Secs, true)
    );
    let mut fact = |label: &str, value: Option<String>| {
        section.push_str(&format!(
            "- {label}: {}\n",
            value.unwrap_or_else(|| "unknown".to_string())
        ));
    };
    fact(
        "repository",
        repository.as_ref().map(|path| path.display().to_string()),
    );
    fact("branch", current_branch.clone());
    fact(
        "head",
        head.as_deref().map(|head| short_revision(head).to_string()),
    );
    fact("target", target);
    fact("ahead", ahead.map(|count| count.to_string()));
    fact("behind", behind.map(|count| count.to_string()));
    fact("tree", tree);
    fact("worktree", Some(worktree.display().to_string()));
    fact("change", change.map(|state| state.change_id.clone()));
    fact("stage", change.map(stage_label));
    fact("claim", change.map(|state| claim_label(state, now)));
    fact("open journal items", open_items.map(|n| n.to_string()));
    fact("installed Arc build", installed_build());
    fact(
        "primary repository head",
        repository
            .as_deref()
            .and_then(|primary| gitio::head_if_present(primary).ok().flatten())
            .map(|head| short_revision(&head).to_string()),
    );
    if let Some(state) = change {
        if let Ok(dir) = resolve_dir(cwd) {
            if let Ok(events) = read_events(&dir) {
                let mut candidates: Vec<&str> = Vec::new();
                if let Some(raw) = state.journal_ref.as_deref() {
                    candidates.push(raw);
                }
                if let Some(raw) = state.latest_brief().and_then(|b| b.plan_ref.as_deref()) {
                    candidates.push(raw);
                }
                if let Some(patchset) = state.latest_patchset() {
                    for link in &patchset.journal_refs {
                        candidates.push(&link.file);
                    }
                }
                if let Some(basis) = candidates
                    .into_iter()
                    .filter_map(|raw| match split_qualified(raw) {
                        Some((project, file)) => (Path::new(project) == dir).then_some(file),
                        None => Some(raw),
                    })
                    .find_map(|file| artifact_decision_basis_view(&dir, &events, file))
                {
                    for line in format_decision_basis_lines(&basis) {
                        section.push_str(&format!("- {line}\n"));
                    }
                }
            }
        }
    }

    if let Some(branch) = current_branch.as_deref() {
        if let Some(table) = derived_child_changes_markdown(cwd, branch, &local_states, now) {
            section.push_str(&table);
        }
    }

    let current_t3_link = crate::host::t3::current_t3_session_link(ctx.session_link.as_deref());
    if let Some(related) =
        derived_related_projects_markdown(&worktree, related_projects, current_t3_link.as_deref())
    {
        section.push_str(&related);
    }

    if include_delegates || current_t3_link.is_some() {
        let (caller_harness, caller_session) = identity(ctx);
        if let Some((thread_id, active, omitted)) = crate::host::t3::active_delegates_for_handoff(
            ctx.session_link.as_deref(),
            caller_harness.as_deref(),
            caller_session.as_deref(),
            &local_states,
        ) {
            section.push_str("\n### Active delegates (advisory)\n\n");
            section.push_str(&format!(
                "Non-authoritative host projection (`basis: t3-projection`, `authoritative: false`, thread `{thread_id}`). Active or undelivered delegates only:\n\n"
            ));
            for delegate in &active {
                section.push_str(&format!("- {}\n", delegate.compact_line()));
            }
            if omitted > 0 {
                section.push_str(&format!("- (+{omitted} more active delegates)\n"));
            }
        }
    }

    let link = subject.map(|(repository_id, state)| handoffs::Link {
        repository_id,
        change_id: state.change_id,
        observed_head: head,
    });
    Ok((section, link))
}

/// Unconsumed, non-archived, non-relocated handoff files in `dir` recorded on
/// `current_link`, sorted newest first with their display headings.
pub(crate) fn unconsumed_thread_handoffs_in(
    dir: &Path,
    current_link: &str,
) -> Vec<(String, Option<String>)> {
    let Ok(events) = read_events(dir) else {
        return Vec::new();
    };
    let consumed = consumed_files(&events);
    let (archived, relocated) = archived_and_relocated_files(&events);
    let mut matched = BTreeSet::new();
    for event in &events {
        if !event.known() {
            continue;
        }
        let Some(file) = event.file.as_deref() else {
            continue;
        };
        let Some((_, _, kind)) = parse_artifact_name(file) else {
            continue;
        };
        if kind != JournalKind::Handoff.as_str() {
            continue;
        }
        if consumed.contains(file)
            || archived.contains(file)
            || relocated.contains(file)
            || !dir.join(file).is_file()
        {
            continue;
        }
        if event
            .session_link
            .as_deref()
            .is_some_and(|raw| crate::host::t3::exact_session_link_matches(raw, current_link))
        {
            matched.insert(file.to_string());
        }
    }
    let mut out: Vec<(String, Option<String>)> = matched
        .into_iter()
        .rev()
        .map(|file| {
            let heading = amended_heading(&events, dir, &file);
            (file, heading)
        })
        .collect();
    out.sort_by(|a, b| b.0.cmp(&a.0));
    out
}

/// Unconsumed handoffs in the project journal resolved from `cwd` that match
/// `current_link`, sorted newest first.
pub(crate) fn unconsumed_thread_handoffs(
    cwd: &Path,
    current_link: &str,
) -> Vec<(String, Option<String>)> {
    let Ok(dir) = resolve_dir(cwd) else {
        return Vec::new();
    };
    unconsumed_thread_handoffs_in(&dir, current_link)
}

/// How far a change has got, named the way every other view names it: the
/// stage its claim is progressing through, or `open` before any claim has
/// declared one.
pub(crate) fn stage_label(state: &ChangeState) -> String {
    match state
        .claim
        .as_ref()
        .and_then(|claim| claim.progress.as_ref())
    {
        Some(progress) => format!("{:?}", progress.stage).to_lowercase(),
        None => "open".to_string(),
    }
}

/// Who holds the change and whether that hold still counts, so a successor
/// knows whether it may pick the work up or must wait for a release.
pub(super) fn claim_label(state: &ChangeState, now: DateTime<Utc>) -> String {
    let Some(claim) = state.claim.as_ref() else {
        return "none".to_string();
    };
    let timing = state::claim_timing_at(claim, now);
    let standing = match (timing.active, timing.stale) {
        (false, _) => "expired",
        (true, true) => "stale",
        (true, false) => "active",
    };
    format!(
        "{} via {} ({standing})",
        claim.owner.actor, claim.owner.harness
    )
}

/// How many actionable items the journal queue is carrying, which says how
/// much a successor is walking into beyond this artifact.
pub(super) fn journal_queue_depth(ctx: &Ctx) -> Option<usize> {
    let (open, _, _) = collect_open(ctx, None, false).ok()?.tier_counts();
    Some(open)
}

/// The Arc executable on PATH can have a different revision from either checkout.
pub(super) fn installed_build() -> Option<String> {
    #[allow(
        clippy::disallowed_methods,
        reason = "Arc reads the installed executable version as operator metadata."
    )]
    crate::child_command::command("arc")
        .arg("--version")
        .counted_output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| {
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .map(str::trim)
                .collect::<Vec<_>>()
                .join(" ")
        })
        .filter(|text| !text.is_empty())
}
