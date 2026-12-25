use super::*;

pub(super) struct ConsumePlan {
    file: String,
    topic: String,
    kind: String,
}

pub(crate) fn consume(
    ctx: &Ctx,
    filename: &str,
    outcome: ConsumeOutcome,
    note: Option<&str>,
    decision: Option<&str>,
    drop_questions: bool,
    acknowledge_claim: &[String],
) -> Result<i32> {
    consume_many(
        ctx,
        &[filename.to_string()],
        None,
        outcome,
        note,
        decision,
        drop_questions,
        acknowledge_claim,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn consume_many(
    ctx: &Ctx,
    filenames: &[String],
    kind_filter: Option<&str>,
    outcome: ConsumeOutcome,
    note: Option<&str>,
    decision: Option<&str>,
    drop_questions: bool,
    acknowledge_claim: &[String],
    dry_run: bool,
) -> Result<i32> {
    if filenames.is_empty() {
        bail!("consume requires one or more artifact filenames");
    }
    let mut unique_files: Vec<&str> = Vec::with_capacity(filenames.len());
    for filename in filenames {
        if !unique_files.contains(&filename.as_str()) {
            unique_files.push(filename.as_str());
        }
    }
    if filenames.len() > 1 && kind_filter.is_none() {
        bail!(
            "consuming multiple artifacts ({} selected) requires --kind <KIND> so mixed-kind \
             selections are refused before writing",
            unique_files.len()
        );
    }

    let dir = resolve_dir(&ctx.cwd)?;
    let _transition = (!dry_run)
        .then(|| lock_journal_transition(&dir))
        .transpose()?;
    let events = read_events(&dir)?;

    let mut plans: Vec<ConsumePlan> = Vec::with_capacity(unique_files.len());
    for filename in &unique_files {
        let (topic, kind) = check_artifact_name(ctx, filename)?;
        plans.push(ConsumePlan {
            file: (*filename).to_string(),
            topic,
            kind,
        });
    }

    if let Some(expected_kind) = kind_filter {
        let mismatched: Vec<(&str, &str)> = plans
            .iter()
            .filter(|plan| plan.kind != expected_kind)
            .map(|plan| (plan.file.as_str(), plan.kind.as_str()))
            .collect();
        if !mismatched.is_empty() {
            let listed = mismatched
                .iter()
                .map(|(file, kind)| format!("  {file} ({kind})"))
                .collect::<Vec<_>>()
                .join("\n");
            bail!(
                "--kind {expected_kind} refused {} mismatched artifact{} (nothing written):\n{listed}",
                mismatched.len(),
                if mismatched.len() == 1 { "" } else { "s" },
            );
        }
    }

    let mut decision_filename = None;
    let mut decision_project = None;
    let mut decision_kind = None;
    let mut decision_digest = None;
    let mut decision_project_label = None;
    let mut carried_decision_basis: Option<DecisionBasisRecord> = None;
    if let Some(decision) = decision {
        if !matches!(outcome, ConsumeOutcome::Done) {
            bail!("--decision is valid only with --outcome done");
        }
        if decision.contains(['/', '\\']) {
            bail!("--decision takes an artifact filename, not a path");
        }
        let (project_prefix, artifact) = match decision.split_once("::") {
            Some((project, artifact)) => (Some(project), artifact),
            None => (None, decision),
        };
        let Some((_, _, kind)) = parse_artifact_name(artifact) else {
            bail!("{artifact:?} is not a journal artifact name (<timestamp>-<topic>-<kind>.md)");
        };
        let conclusion_allowed = plans.iter().all(|plan| {
            is_actionable_kind(&plan.kind) && plan.kind != JournalKind::Discussion.as_str()
        });
        if kind != JournalKind::Decision.as_str()
            && !(conclusion_allowed && kind == JournalKind::Conclusion.as_str())
        {
            bail!("{artifact} is a {kind} artifact, not a decision");
        }

        let (decision_dir, other_project, project_label) = match project_prefix {
            Some(prefix) => {
                let project = registered_project(prefix)?;
                let other = project.journal_dir != dir;
                (
                    project.journal_dir.clone(),
                    other.then(|| project.slug.clone()),
                    other.then(|| project.label()),
                )
            }
            None => (dir.clone(), None, None),
        };
        let Some(decision_file) = open_artifact_body_nofollow(&decision_dir, artifact)? else {
            bail!(
                "no such decision artifact {artifact} in {} or its cold archive",
                decision_dir.display()
            );
        };
        let decision_digest_value = body_digest_file(decision_file)?;
        // Carry any structured decision basis from the cited decision onto the
        // consumption event, checking consistency with any consumed discussion.
        let foreign_events;
        let decision_events: &[JournalEvent] = if other_project.is_some() {
            foreign_events = read_events(&decision_dir).unwrap_or_default();
            &foreign_events
        } else {
            &events
        };
        if let Some(mut basis) = decision_events
            .iter()
            .find(|event| {
                event.known() && event.event == "note" && event.file.as_deref() == Some(artifact)
            })
            .and_then(|event| event.decision_basis.clone())
        {
            let decision_amendments = Amendments::collect(decision_events, artifact);
            if let Some(corrected_scope) =
                decision_amendments.field("artifact", "scope", basis.scope.as_deref())
            {
                basis.scope = Some(corrected_scope.to_string());
            }
            if other_project.is_none() {
                if let Some(resolved_file) = basis.resolves.as_deref() {
                    for plan in &plans {
                        if plan.kind == JournalKind::Discussion.as_str()
                            && plan.file != resolved_file
                        {
                            bail!(
                                "cannot consume {} with {artifact}: {artifact} structurally \
                                 resolves {resolved_file}, not {}",
                                plan.file,
                                plan.file
                            );
                        }
                        if plan.file == resolved_file {
                            let check = DecisionBasisArgs {
                                resolves: Some(resolved_file),
                                basis: Some(basis.basis),
                                accepted: basis.accepted_position.as_deref(),
                                rounds: basis.rounds,
                                scope: basis.scope.clone(),
                            };
                            let current =
                                validate_decision_basis_against_journal(&dir, &events, &check)
                                    .with_context(|| {
                                        format!(
                                            "decision {artifact} basis no longer matches {}",
                                            plan.file
                                        )
                                    })?;
                            if basis.accepted_revision.is_some()
                                && current.accepted_revision != basis.accepted_revision
                            {
                                bail!(
                                    "decision {artifact} basis no longer matches {}: accepted \
                                     position {} changed since {artifact} was recorded",
                                    plan.file,
                                    basis.accepted_position.as_deref().unwrap_or("position")
                                );
                            }
                        }
                    }
                }
            }
            carried_decision_basis = Some(basis);
        }
        decision_filename = Some(artifact.to_string());
        decision_project = other_project;
        decision_project_label = project_label;
        decision_kind = Some(kind);
        decision_digest = Some(decision_digest_value);
    }

    // Atomic preflight: validate every selected artifact before writing any
    // consumption event.
    for plan in &plans {
        ensure_storage_settled(&dir, &events, &plan.file)?;
        if artifact_body_path(&dir, &plan.file).is_none() {
            return Err(missing_write_target(&dir, &plan.file));
        }
        if is_consumed(&events, &plan.file) {
            bail!("{} is already consumed (see the journal)", plan.file);
        }
        // An artifact can carry two different things: work to do, and a question
        // to settle. Consumption disposes of the work correctly, and would drop
        // the question into a file no queue lists — a derived view that silently
        // under-reports, which is the failure this whole surface exists to avoid.
        let open = unanswered_questions(&events, &plan.file);
        if !open.is_empty() && !drop_questions {
            bail!(
                "{} holds {} unanswered question{}: {}\n\
                 tip: settle it with `arc journal answer {} --question <id> \
                 --option <choice> --body-file -`, re-file it as its own artifact, \
                 or pass --drop-questions and say in --note where it went",
                plan.file,
                open.len(),
                if open.len() == 1 { "" } else { "s" },
                open.join(", "),
                plan.file,
            );
        }
        ensure_claims_acknowledged(&events, &plan.file, acknowledge_claim, "consume")?;
    }

    if dry_run {
        for plan in &plans {
            println!(
                "would consume: {} ({}) [{}]",
                plan.file,
                plan.kind,
                outcome.as_str()
            );
            if plan.kind == JournalKind::Discussion.as_str() {
                for warning in untested_discussion_in(&dir, &events, &plan.file) {
                    println!("warning: {warning}");
                }
            }
        }
        if let (Some(decision), Some(kind)) =
            (decision_filename.as_deref(), decision_kind.as_deref())
        {
            let project = decision_project_label
                .as_deref()
                .map(|label| format!("{label}::"))
                .unwrap_or_default();
            println!("resolved by: {project}{decision}   ({kind})");
            if let Some(basis) = &carried_decision_basis {
                println!("decision basis: {}", format_carried_basis_summary(basis));
            }
        }
        println!(
            "dry run: would consume {} artifact(s) [{}]; nothing written",
            plans.len(),
            outcome.as_str()
        );
        return Ok(0);
    }

    let now = Utc::now();
    let mut records = Vec::with_capacity(plans.len());
    for plan in &plans {
        let mut event = JournalEvent::base(ctx, now, &plan.topic, "consumed");
        event.file = Some(plan.file.clone());
        event.outcome = Some(outcome.as_str().to_string());
        event.note = note.map(str::to_string);
        event.decision = decision_filename.clone();
        event.decision_project = decision_project.clone();
        event.decision_kind = decision_kind.clone();
        event.decision_digest = decision_digest.clone();
        event.decision_basis = carried_decision_basis.clone();
        records.push(event);
    }
    append_events(ctx, &dir, &records)?;
    for plan in &plans {
        println!("consumed: {} [{}]", plan.file, outcome.as_str());
        // A one-participant discussion is a legitimate way to settle something,
        // and the resolver is already required to be a person or a lead. What the
        // resolver should not do is resolve one without being told which it was:
        // `discussion` renders these two facts, and until now `consume` read
        // neither, so one round by one model was disposed of with exactly the
        // ceremony a reversal survived. Discarding earns the warning too — more
        // so, since nothing at all is kept.
        if plan.kind == JournalKind::Discussion.as_str() {
            for warning in untested_discussion_in(&dir, &events, &plan.file) {
                println!("warning: {warning}");
            }
        }
    }
    if let (Some(decision), Some(kind)) = (decision_filename.as_deref(), decision_kind.as_deref()) {
        let project = decision_project_label
            .as_deref()
            .map(|label| format!("{label}::"))
            .unwrap_or_default();
        println!("resolved by: {project}{decision}   ({kind})");
        if let Some(basis) = &carried_decision_basis {
            println!("decision basis: {}", format_carried_basis_summary(basis));
        }
    }
    Ok(0)
}

pub(super) fn format_carried_basis_summary(basis: &DecisionBasisRecord) -> String {
    let mut parts = vec![basis.basis.as_str().to_string()];
    if let Some(pos) = &basis.accepted_position {
        let rev = basis
            .accepted_revision
            .as_deref()
            .map(|r| r.get(..19).unwrap_or(r))
            .unwrap_or("");
        parts.push(format!("accepted {pos} ({rev})"));
    }
    if let Some(rounds) = basis.rounds {
        parts.push(format!(
            "{rounds} round{}",
            if rounds == 1 { "" } else { "s" }
        ));
    }
    if let Some(scope) = &basis.scope {
        parts.push(format!("scope: {scope}"));
    }
    parts.join(" · ")
}

pub(super) struct ReopenPlan {
    file: String,
    topic: String,
    outcome: String,
    consumption_ids: Vec<Option<String>>,
    archived: bool,
}

/// Read local `begin --from-journal` promotions recorded in the project's
/// ledger, keyed by journal artifact filename. Returns `None` when no ledger is
/// present or readable (e.g. a global journal or non-Git journal).
pub(super) fn local_journal_promotions(
    project: &Path,
    dir: &Path,
) -> Option<HashMap<String, String>> {
    let root = Store::resolve_root(project).ok()?;
    let store = Store::open_at_for(&root, project).ok()??;
    if store.rewrites().is_err() {
        return None;
    }
    let changes = all_changes_in(&store).ok()?;
    let own_dir = canonical_dir(dir);
    let mut map = HashMap::new();
    for change in changes {
        let Some(reference) = change.journal_ref else {
            continue;
        };
        let file = match split_qualified(&reference) {
            Some((prefix, file)) => {
                if canonical_dir(Path::new(prefix)) != own_dir {
                    continue;
                }
                file.to_string()
            }
            None => reference,
        };
        map.entry(file).or_insert(change.change_id);
    }
    Some(map)
}

/// Whether `global_file` exists in the operator global journal and records a
/// `promoted from ...::<filename>` note event, corroborating a project
/// memory's global-promotion consumption against uncorroborated free-text notes.
pub(super) fn global_promotion_corroborated(filename: &str, global_file: &str) -> bool {
    let Ok(global_dir) = config::global_journal_dir() else {
        return false;
    };
    if artifact_body_path(&global_dir, global_file).is_none() {
        return false;
    }
    let Ok(global_events) = read_events(&global_dir) else {
        return false;
    };
    let suffix = format!("::{filename}");
    global_events.iter().any(|event| {
        event.known()
            && event.event == "note"
            && event.file.as_deref() == Some(global_file)
            && event
                .note
                .as_deref()
                .is_some_and(|note| note.starts_with("promoted from ") && note.ends_with(&suffix))
    })
}

/// Whether a legacy `consumed [superseded]` event without `promoted_to_global`
/// matches the structural signature emitted by `journal promote --global`: a
/// project memory whose `promoted to global::<dst>` destination is a bare
/// memory filename carrying the source's topic and the consumption event's own
/// UTC timestamp.
pub(super) fn is_legacy_global_promotion_shape(
    dir: &Path,
    filename: &str,
    event: &JournalEvent,
    global_file: &str,
) -> bool {
    if is_global_dir(dir).unwrap_or(false) || global_file.contains(['/', '\\']) {
        return false;
    }
    let Some((_, src_topic, src_kind)) = parse_artifact_name(filename) else {
        return false;
    };
    if src_kind != JournalKind::Memory.as_str() || event.topic != src_topic {
        return false;
    }
    let Some((dst_stamp, dst_topic, dst_kind)) = parse_artifact_name(global_file) else {
        return false;
    };
    if dst_kind != JournalKind::Memory.as_str() || dst_topic != src_topic {
        return false;
    }
    event
        .timestamp()
        .is_some_and(|ts| ts.format("%Y%m%dT%H%M%SZ").to_string() == dst_stamp)
}

/// Whether `value` has the exact shape `ids::new_change_id` issues
/// (`<valid-slug>-<6 lowercase base32 chars>`), used only as a fallback when
/// no local ledger is readable to corroborate a legacy `change <id>` note.
pub(super) fn is_change_id_shape(value: &str) -> bool {
    let Some((slug, suffix)) = value.rsplit_once('-') else {
        return false;
    };
    suffix.len() == 6
        && suffix.bytes().all(|b| {
            b.is_ascii_digit()
                || matches!(
                    b,
                    b'a'..=b'h' | b'j'..=b'k' | b'm'..=b'n' | b'p'..=b't' | b'v'..=b'z'
                )
        })
        && crate::ids::validate_slug(slug).is_ok()
}

/// Structural handoff evidence on `filename` across the journal's durable
/// history, the project's ledger (when readable), and the global journal.
///
/// Checked across the artifact's full durable evidence rather than only its
/// current standing consumption so an unrelated ordinary consumption (including
/// one imported from another replica) cannot mask an active transition or
/// promotion. Every match is typed or corroborated so free-text `--note`
/// strings such as `"change of plans"` are never mistaken for promotions.
pub(super) fn handoff_evidence(
    dir: &Path,
    events: &[JournalEvent],
    promoted_changes: Option<&HashMap<String, String>>,
    filename: &str,
) -> Option<String> {
    // 1. Typed kind-transition relation (`journal transition`).
    if let Some(transition) = events.iter().rev().find(|event| {
        event.known()
            && event.event == "transition"
            && event.supersedes.as_deref() == Some(filename)
            && event.file.is_some()
    }) {
        let successor = transition.file.as_deref().unwrap_or_default();
        return Some(format!("transitioned to {successor}"));
    }

    // 2. Authoritative local ledger promotion (`begin --from-journal FILE`).
    if let Some(change_id) = promoted_changes.and_then(|map| map.get(filename)) {
        return Some(format!("promoted to change {change_id}"));
    }

    // 3. Typed promotion records (`promoted` or `consumed` carrying a typed
    //    `promotion` or `promoted_to_global` payload) anywhere in the
    //    artifact's log.
    if let Some(promotion) = events.iter().rev().find_map(|event| {
        (event.known()
            && event.file.as_deref() == Some(filename)
            && matches!(event.event.as_str(), "promoted" | "consumed"))
        .then_some(event.promotion.as_ref())
        .flatten()
    }) {
        return Some(format!(
            "promoted to change {} (repository {})",
            promotion.change_id, promotion.repository_id
        ));
    }
    if let Some(global_file) = events.iter().rev().find_map(|event| {
        (event.known()
            && event.event == "consumed"
            && event.file.as_deref() == Some(filename)
            && event.outcome.as_deref() == Some(ConsumeOutcome::Superseded.as_str()))
        .then_some(event.promoted_to_global.as_deref())
        .flatten()
    }) {
        return Some(format!("promoted to global::{global_file}"));
    }

    // 4. Corroborated legacy/global handoff consumptions in the artifact's log.
    for event in events.iter().rev() {
        if !event.known()
            || event.event != "consumed"
            || event.file.as_deref() != Some(filename)
            || event.outcome.as_deref() != Some(ConsumeOutcome::Superseded.as_str())
        {
            continue;
        }
        let Some(note) = event.note.as_deref() else {
            continue;
        };
        if let Some(successor) = note.strip_prefix("transitioned to ").map(str::trim) {
            if parse_artifact_name(successor).is_some()
                && artifact_body_path(dir, successor)
                    .and_then(|path| artifact_supersedes(&path))
                    .as_deref()
                    == Some(filename)
            {
                return Some(format!("transitioned to {successor}"));
            }
        }
        if let Some(global_file) = note.strip_prefix("promoted to global::") {
            if !global_file.contains(['/', '\\'])
                && parse_artifact_name(global_file)
                    .is_some_and(|(_, _, kind)| kind == JournalKind::Memory.as_str())
                && (global_promotion_corroborated(filename, global_file)
                    || is_legacy_global_promotion_shape(dir, filename, event, global_file))
            {
                return Some(format!("promoted to global::{global_file}"));
            }
        }
        if promoted_changes.is_none() {
            if let Some(change_id) = note.strip_prefix("change ").map(str::trim) {
                if is_change_id_shape(change_id) {
                    return Some(format!("promoted to change {change_id}"));
                }
            }
        }
    }

    None
}

pub(super) fn non_consumed_state(
    dir: &Path,
    events: &[JournalEvent],
    filename: &str,
    kind: &str,
    archived: bool,
) -> &'static str {
    if pending_transition(dir, events, filename) {
        return "pending transition";
    }
    if archived {
        if artifact_resolution(events, filename).0.as_deref() == Some("unresolved") {
            return "archived, unresolved";
        }
        return "archived";
    }
    let parked = is_parked(events, filename, kind);
    let previously_reopened = events
        .iter()
        .rev()
        .filter(|event| event.file.as_deref() == Some(filename) && event.known())
        .find(|event| matches!(event.event.as_str(), "consumed" | "reopened"))
        .is_some_and(|event| event.event == "reopened");
    match (parked, is_actionable_kind(kind), previously_reopened) {
        (true, _, true) => "parked (already reopened)",
        (true, _, false) => "parked",
        (false, true, true) => "open (already reopened)",
        (false, true, false) => "open",
        (false, false, true) => "live (already reopened)",
        (false, false, false) => "live",
    }
}

pub(super) fn reopen(
    ctx: &Ctx,
    files: &[String],
    session: Option<&str>,
    since: Option<&str>,
    until: Option<&str>,
    reason: &str,
    dry_run: bool,
) -> Result<i32> {
    let reason = reason.trim();
    if reason.is_empty() {
        bail!("--reason must not be empty");
    }
    let has_files = !files.is_empty();
    let has_window = session.is_some() || since.is_some() || until.is_some();
    if has_files && has_window {
        bail!("pass artifact filenames or --session with --since, not both");
    }
    if !has_files && !has_window {
        bail!("reopen requires one or more artifact filenames, or --session with --since");
    }
    let window = if has_window {
        let Some(session) = session else {
            bail!("--since and --until require --session");
        };
        let session = session.trim();
        if session.is_empty() {
            bail!("--session must not be empty");
        }
        let Some(since_raw) = since else {
            bail!("--session requires --since to bound the consumption window");
        };
        let since_ts =
            parse_since(since_raw).with_context(|| format!("invalid --since {since_raw:?}"))?;
        let until_ts = until
            .map(|raw| parse_since(raw).with_context(|| format!("invalid --until {raw:?}")))
            .transpose()?;
        if let Some(until_ts) = until_ts {
            if until_ts < since_ts {
                bail!(
                    "--until ({}) is earlier than --since ({since_raw})",
                    until.unwrap_or_default()
                );
            }
        }
        Some((session.to_string(), since_ts, until_ts))
    } else {
        None
    };

    let resolution = resolve(&ctx.cwd)?;
    let dir = resolution.directory;
    let project = resolution.anchor.as_deref().unwrap_or(&ctx.cwd);
    let _transition = (!dry_run)
        .then(|| lock_journal_transition(&dir))
        .transpose()?;
    let events = read_events(&dir)?;
    let promoted_changes = if is_global_dir(&dir)? {
        None
    } else {
        local_journal_promotions(project, &dir)
    };

    let mut plans: Vec<ReopenPlan> = Vec::new();
    let mut skipped_handoffs: Vec<(String, String)> = Vec::new();
    let mut skipped_concurrent: Vec<(String, usize)> = Vec::new();
    if let Some((target_session, since_ts, until_ts)) = &window {
        let mut active_by_file: HashMap<&str, Vec<ActiveConsumption<'_>>> = HashMap::new();
        for (index, event) in events.iter().enumerate() {
            if !event.known() {
                continue;
            }
            let Some(file) = event.file.as_deref() else {
                continue;
            };
            if parse_artifact_name(file).is_none() {
                continue;
            }
            match event.event.as_str() {
                "consumed" if is_valid_consumption_event(event) => {
                    let id = event.consumption_id();
                    let list = active_by_file.entry(file).or_default();
                    if let Some(existing) = list
                        .iter_mut()
                        .find(|entry| entry.id.is_some() && entry.id == id)
                    {
                        existing.index = index;
                        existing.event = event;
                    } else {
                        list.push(ActiveConsumption { index, id, event });
                    }
                }
                "reopened" => {
                    if let Some(list) = active_by_file.get_mut(file) {
                        match event.reopens.as_deref() {
                            Some(target) => {
                                list.retain(|entry| entry.id.as_deref() != Some(target))
                            }
                            None => list.clear(),
                        }
                    }
                }
                _ => {}
            }
        }
        let matches_window = |entry: &ActiveConsumption<'_>| {
            entry.event.session() == Some(target_session.as_str())
                && entry
                    .event
                    .timestamp()
                    .is_some_and(|ts| ts >= *since_ts && until_ts.is_none_or(|until| ts <= until))
        };
        let mut candidates: Vec<(usize, &str, Vec<ActiveConsumption<'_>>)> = active_by_file
            .into_iter()
            .filter_map(|(file, active)| {
                if active.is_empty() || relocation(&events, file).is_some() {
                    return None;
                }
                // Only artifacts whose standing consumption belongs to the
                // requested session and window are eligible.
                let standing = select_standing_consumption(&active)?;
                if !matches_window(standing) {
                    return None;
                }
                let standing_index = standing.index;
                Some((standing_index, file, active))
            })
            .collect();
        candidates.sort_by_key(|(index, _, _)| *index);
        for (_, file, active) in candidates {
            if let Some(handoff) = handoff_evidence(&dir, &events, promoted_changes.as_ref(), file)
            {
                skipped_handoffs.push((file.to_string(), handoff));
                continue;
            }
            let outside = active.iter().filter(|entry| !matches_window(entry)).count();
            if outside > 0 {
                skipped_concurrent.push((file.to_string(), outside));
                continue;
            }
            let (topic, _) = check_artifact_name(ctx, file)?;
            ensure_storage_settled(&dir, &events, file)?;
            let Some(path) = artifact_body_path(&dir, file) else {
                return Err(missing_write_target(&dir, file));
            };
            let standing_outcome = select_standing_consumption(&active)
                .and_then(|entry| entry.event.outcome.clone())
                .unwrap_or_default();
            plans.push(ReopenPlan {
                file: file.to_string(),
                topic,
                outcome: standing_outcome,
                consumption_ids: active.into_iter().map(|entry| entry.id).collect(),
                archived: !dir.join(file).is_file() && path.is_file(),
            });
        }
    } else {
        for filename in files {
            if plans.iter().any(|plan| plan.file == *filename) {
                continue;
            }
            let (topic, kind) = check_artifact_name(ctx, filename)?;
            if let Some(refusal) = relocated_refusal(&dir, filename) {
                return Err(refusal);
            }
            ensure_storage_settled(&dir, &events, filename)?;
            let Some(path) = artifact_body_path(&dir, filename) else {
                return Err(missing_write_target(&dir, filename));
            };
            let archived = !dir.join(filename).is_file() && path.is_file();
            let active = active_consumptions(&events, filename);
            let Some(standing) = select_standing_consumption(&active).map(|entry| entry.event)
            else {
                let state = non_consumed_state(&dir, &events, filename, &kind, archived);
                bail!("{filename} is not consumed (current state: {state})");
            };
            if let Some(handoff) =
                handoff_evidence(&dir, &events, promoted_changes.as_ref(), filename)
            {
                bail!("cannot reopen {filename}: consumption is a structural handoff ({handoff})");
            }
            plans.push(ReopenPlan {
                file: filename.clone(),
                topic,
                outcome: standing.outcome.clone().unwrap_or_default(),
                consumption_ids: active.into_iter().map(|entry| entry.id).collect(),
                archived,
            });
        }
    }

    for (file, handoff) in &skipped_handoffs {
        eprintln!("skipped handoff: {file} ({handoff})");
    }
    for (file, outside) in &skipped_concurrent {
        eprintln!(
            "skipped concurrent: {file} ({outside} active consumption(s) outside the requested session/window would keep it consumed; reopen explicitly by filename to clear all)"
        );
    }

    if plans.is_empty() {
        if let Some((target_session, _, _)) = &window {
            println!(
                "no currently consumed artifacts matched session {target_session} in the requested window"
            );
        }
        if dry_run {
            println!("dry run: nothing written");
        }
        return Ok(0);
    }

    let detail = |plan: &ReopenPlan| -> String {
        let count = if plan.consumption_ids.len() > 1 {
            format!("; {} concurrent consumptions", plan.consumption_ids.len())
        } else {
            String::new()
        };
        let suffix = if plan.archived { " (cold archive)" } else { "" };
        format!("[was {}{count}]{suffix}", plan.outcome)
    };

    if dry_run {
        for plan in &plans {
            println!("would reopen: {} {}", plan.file, detail(plan));
        }
        println!(
            "dry run: would reopen {} artifact(s); nothing written",
            plans.len()
        );
        return Ok(0);
    }

    let now = Utc::now();
    let mut records: Vec<JournalEvent> = Vec::new();
    for plan in &plans {
        for consumption_id in &plan.consumption_ids {
            let mut event = JournalEvent::base(ctx, now, &plan.topic, "reopened");
            event.file = Some(plan.file.clone());
            event.note = Some(reason.to_string());
            event.reopens = consumption_id.clone();
            records.push(event);
        }
    }
    append_events(ctx, &dir, &records)?;
    for plan in &plans {
        println!("reopened: {} {}", plan.file, detail(plan));
        if plan.archived {
            eprintln!(
                "note: {} is in the cold archive; run `arc journal unarchive {}` to restore it to hot storage",
                plan.file, plan.file
            );
        }
    }
    Ok(0)
}

pub(super) fn park_reason(reason: Option<&str>) -> Result<Option<String>> {
    let Some(reason) = reason else {
        return Ok(None);
    };
    if reason.contains(['\n', '\r']) {
        bail!("--reason must be a single line");
    }
    let trimmed = reason.trim();
    if trimmed.is_empty() {
        bail!("--reason must not be empty");
    }
    Ok(Some(trimmed.to_string()))
}

pub(super) fn park(ctx: &Ctx, filename: &str, reason: Option<&str>, dry_run: bool) -> Result<i32> {
    let (topic, kind) = check_artifact_name(ctx, filename)?;
    let reason = park_reason(reason)?;
    if !is_actionable_kind(&kind) {
        bail!(
            "{filename} is a {kind} artifact, not an actionable item ({}|{}|{}|{})",
            PRIMARY_ACTIONABLE_KINDS.join("|"),
            LATER_KIND,
            FEATURE_REQUEST_KIND,
            FEEDBACK_KIND
        );
    }
    let dir = resolve_dir(&ctx.cwd)?;
    let _transition = (!dry_run)
        .then(|| lock_journal_transition(&dir))
        .transpose()?;
    let events = read_events(&dir)?;
    if let Some(refusal) = relocated_refusal(&dir, filename) {
        return Err(refusal);
    }
    ensure_storage_settled(&dir, &events, filename)?;
    if let Some(outcome) = consumption(&events, filename) {
        bail!("{filename} is consumed [{outcome}] and cannot be parked");
    }
    if !dir.join(filename).is_file() {
        if archive_dir(&dir).join(filename).is_file() {
            bail!("{filename} is archived; `arc journal unarchive {filename}` before parking it");
        }
        return Err(missing_write_target(&dir, filename));
    }
    refuse_pending_successor(&dir, &events, filename)?;
    if let Some(existing) = park_info(&events, filename, &kind) {
        let detail = match existing.reason.as_deref() {
            Some(note) => format!(" ({}: {note})", existing.park_id),
            None => format!(" ({})", existing.park_id),
        };
        bail!("{filename} is already parked{detail}");
    }
    if dry_run {
        match reason.as_deref() {
            Some(note) => println!("would park: {filename} ({note})"),
            None => println!("would park: {filename}"),
        }
        println!("dry run: nothing written");
        return Ok(0);
    }
    let park_id = new_park_id();
    let mut event = JournalEvent::base(ctx, Utc::now(), &topic, "parked");
    event.file = Some(filename.to_string());
    event.park_id = Some(park_id.clone());
    event.note = reason;
    append_event(ctx, &dir, &event)?;
    println!("parked: {filename} ({park_id})");
    Ok(0)
}

pub(super) fn unpark(
    ctx: &Ctx,
    filename: &str,
    reason: Option<&str>,
    park_id: Option<&str>,
    dry_run: bool,
) -> Result<i32> {
    let (topic, kind) = check_artifact_name(ctx, filename)?;
    let reason = park_reason(reason)?;
    if let Some(id) = park_id {
        if !valid_unparks_target(id) {
            bail!("invalid --park-id {id:?}");
        }
    }
    let dir = resolve_dir(&ctx.cwd)?;
    let _transition = (!dry_run)
        .then(|| lock_journal_transition(&dir))
        .transpose()?;
    let events = read_events(&dir)?;
    if let Some(refusal) = relocated_refusal(&dir, filename) {
        return Err(refusal);
    }
    ensure_storage_settled(&dir, &events, filename)?;
    if let Some(outcome) = consumption(&events, filename) {
        bail!(
            "{filename} is consumed [{outcome}] and cannot be unparked; \
             use `arc journal reopen` to reverse a consumption"
        );
    }
    if !dir.join(filename).is_file() {
        if archive_dir(&dir).join(filename).is_file() {
            bail!("{filename} is archived; `arc journal unarchive {filename}` before unparking it");
        }
        return Err(missing_write_target(&dir, filename));
    }
    refuse_pending_successor(&dir, &events, filename)?;
    if !is_actionable_kind(&kind) {
        bail!(
            "{filename} is a {kind} artifact, not an actionable item ({}|{}|{}|{})",
            PRIMARY_ACTIONABLE_KINDS.join("|"),
            LATER_KIND,
            FEATURE_REQUEST_KIND,
            FEEDBACK_KIND
        );
    }
    let active = active_parks(&events, filename, &kind);
    if active.is_empty() {
        bail!("{filename} is not parked");
    }
    let targets: Vec<String> = if let Some(expected_id) = park_id {
        if !active.iter().any(|entry| entry.id == expected_id) {
            let current = active
                .iter()
                .map(|entry| entry.id.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            bail!("stale --park-id {expected_id} for {filename}: active park state is {current}");
        }
        vec![expected_id.to_string()]
    } else {
        active.iter().map(|entry| entry.id.clone()).collect()
    };
    let home_tier = effective_tier(&kind, false);
    if dry_run {
        println!(
            "would unpark: {filename} -> {home_tier} (reversing {})",
            targets.join(", ")
        );
        println!("dry run: nothing written");
        return Ok(0);
    }
    let now = Utc::now();
    let mut records = Vec::with_capacity(targets.len());
    for target in &targets {
        let mut event = JournalEvent::base(ctx, now, &topic, "unparked");
        event.file = Some(filename.to_string());
        event.unparks = Some(target.clone());
        event.note = reason.clone();
        records.push(event);
    }
    append_events(ctx, &dir, &records)?;
    println!("unparked: {filename} -> {home_tier}");
    Ok(0)
}

pub(super) fn archive(
    ctx: &Ctx,
    filename: Option<&str>,
    consumed: bool,
    older_than_days: Option<u64>,
    note: Option<&str>,
    unresolved: bool,
    acknowledge_claim: &[String],
) -> Result<i32> {
    let hot = resolve_dir(&ctx.cwd)?;
    let _transition = lock_journal_transition(&hot)?;
    if consumed {
        let events = read_events(&hot)?;
        let mut names = sorted_artifact_names(&hot)?;
        names.extend(
            events
                .iter()
                .filter(|e| e.event == "storage-intent")
                .filter_map(|e| e.file.clone()),
        );
        names.sort();
        names.dedup();
        let pinned = pins::pinned_files(&events);
        for name in names {
            let Some((stamp, _, kind)) = parse_artifact_name(&name) else {
                continue;
            };
            if (is_actionable_kind(&kind) || kind == "memory")
                && is_consumed(&events, &name)
                && older_than_days.is_none_or(|days| timestamp_older_than(&stamp, days))
                && (hot.join(&name).is_file() || pending_storage(&events, &name).is_some())
            {
                if pinned.contains(&name) && pending_storage(&events, &name).is_none() {
                    eprintln!("kept, pinned: {name}");
                    continue;
                }
                archive_one(ctx, &hot, &name, note, acknowledge_claim, false)?;
                println!("{name}");
            }
        }
    } else {
        let filename = filename.context("archive requires a filename or --consumed")?;
        archive_one(ctx, &hot, filename, note, acknowledge_claim, unresolved)?;
        println!("{filename}");
    }
    Ok(0)
}

pub(super) fn unarchive(ctx: &Ctx, filename: &str) -> Result<i32> {
    let (topic, _) = check_artifact_name(ctx, filename)?;
    let hot = resolve_dir(&ctx.cwd)?;
    let _transition = lock_journal_transition(&hot)?;
    let events = read_events(&hot)?;
    require_stored(&hot, &events, filename)?;
    move_artifact(ctx, &hot, &events, filename, "unarchive", None, None)?;
    let mut event = JournalEvent::base(ctx, Utc::now(), &topic, "unarchived");
    event.file = Some(filename.to_string());
    append_event(ctx, &hot, &event)?;
    // Restoration does not alter resolution or revive a claim.
    println!("unarchived: {filename} ({topic})");
    Ok(0)
}
