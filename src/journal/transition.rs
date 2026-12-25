use super::*;

pub(super) fn journal_tail_from(events: &[JournalEvent], limit: usize) -> Result<Vec<String>> {
    let lines: Vec<String> = events
        .iter()
        .filter(|event| event.known())
        .map(render_event)
        .collect();
    let start = lines.len().saturating_sub(limit);
    Ok(lines[start..].to_vec())
}

/// Verify a journal artifact exists and is an open, unconsumed actionable
/// item suitable to open a change from. Errors otherwise.
pub fn require_open_actionable(ctx: &Ctx, reference: &str) -> Result<String> {
    let location = locate_artifact(ctx, reference)?;
    let filename = location.file.as_str();
    let Some((_, _, kind)) = parse_artifact_name(filename) else {
        bail!("{filename:?} is not a journal artifact name (<timestamp>-<topic>-<kind>.md)");
    };
    if !is_actionable_kind(&kind) {
        bail!(
            "{filename} is a {kind} artifact, not an actionable item ({}|{}|{}|{})",
            PRIMARY_ACTIONABLE_KINDS.join("|"),
            LATER_KIND,
            FEATURE_REQUEST_KIND,
            FEEDBACK_KIND
        );
    }
    let dir = &location.hot;
    ensure_storage_settled(dir, &read_events(dir)?, filename)?;
    if !dir.join(filename).is_file() {
        return Err(missing_artifact(&location, &dir.display().to_string()));
    }
    let events = read_events(dir)?;
    refuse_pending_successor(dir, &events, filename)?;
    if is_consumed(&events, filename) {
        bail!("{filename} is already consumed (see the journal)");
    }
    // Promotion consumes the source as superseded, which never claims a
    // question was settled — and the artifact's body travels onto the change
    // as its seed brief, so the question goes with the work. That is why this
    // warns where `consume` refuses: `consume` claims disposal, promotion does
    // not. Either way the ids are named, because the artifact leaves the open
    // queue in both.
    let open = unanswered_questions(&events, filename);
    if !open.is_empty() {
        eprintln!(
            "warning: {filename} holds {} unanswered question{} ({}) that this change does not \
             settle; re-file it as its own artifact or it leaves the open queue undecided",
            open.len(),
            if open.len() == 1 { "" } else { "s" },
            open.join(", ")
        );
    }
    Ok(kind)
}

/// Whether two `--from-journal` references resolve to the exact same journal
/// directory and artifact filename.
pub(crate) fn same_artifact_reference(ctx: &Ctx, left: &str, right: &str) -> Result<bool> {
    let left = locate_artifact(ctx, left)?;
    let right = locate_artifact(ctx, right)?;
    let canonical = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    Ok(canonical(&left.hot) == canonical(&right.hot) && left.file == right.file)
}

/// Whether `reference` names an open, unconsumed, live actionable artifact in
/// its journal (without printing unanswered-question warnings).
pub(crate) fn reference_is_open_actionable(ctx: &Ctx, reference: &str) -> Result<bool> {
    let location = locate_artifact(ctx, reference)?;
    let filename = location.file.as_str();
    let Some((_, _, kind)) = parse_artifact_name(filename) else {
        return Ok(false);
    };
    if !is_actionable_kind(&kind) {
        return Ok(false);
    }
    let dir = &location.hot;
    let events = read_events(dir)?;
    if !dir.join(filename).is_file()
        || pending_transition(dir, &events, filename)
        || is_consumed(&events, filename)
    {
        return Ok(false);
    }
    Ok(true)
}

/// The kinds a transition may produce. A transition retires one live
/// workflow artifact and opens its successor; a `decision` is how a
/// discussion *ends*, not what it becomes, and a `note`/`memory`/`review`
/// are records rather than work — so the matrix admits exactly the
/// actionable kinds plus the record kinds a proposal turns into.
pub(super) fn transition_allowed_target(kind: JournalKind) -> bool {
    matches!(
        kind,
        JournalKind::Todo
            | JournalKind::Plan
            | JournalKind::Handoff
            | JournalKind::Later
            | JournalKind::FeatureRequest
            | JournalKind::Discussion
    )
}

pub(super) fn artifact_supersedes(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let source = text.lines().next()?.strip_prefix("supersedes: ")?.trim();
    parse_artifact_name(source).map(|_| source.to_string())
}

pub(super) fn find_transition_artifact(
    dir: &Path,
    topic: &str,
    target_kind: &str,
    source: &str,
) -> Result<Option<String>> {
    let mut found = None;
    for name in sorted_artifact_names(dir)? {
        let Some((_, artifact_topic, artifact_kind)) = parse_artifact_name(&name) else {
            continue;
        };
        if artifact_topic != topic
            || artifact_kind != target_kind
            || artifact_supersedes(&dir.join(&name)).as_deref() != Some(source)
        {
            continue;
        }
        if found.is_some() {
            bail!(
                "multiple {} successors supersede {}; repair the journal before retrying",
                target_kind,
                source
            );
        }
        found = Some(name);
    }
    Ok(found)
}

pub(super) fn write_successor(path: &Path, contents: &str) -> Result<()> {
    publish_exclusive_body(path, contents.as_bytes())?;
    verify_successor(path, contents)
}

pub(super) fn transition_body_path(dir: &Path, successor: &str) -> PathBuf {
    dir.join(".transitions").join(successor)
}

pub(super) fn verify_successor(path: &Path, contents: &str) -> Result<()> {
    if !std::fs::read(path)?.starts_with(contents.as_bytes()) {
        bail!("transition successor {} does not match its complete prepared body; preserve it and supply the original body and title when retrying a legacy transition", path.display());
    }
    File::open(path)?.sync_all()?;
    File::open(path.parent().context("successor has no parent")?)?.sync_all()?;
    Ok(())
}

pub(super) fn cleanup_transition_body(dir: &Path, successor: &str) -> Result<()> {
    let path = transition_body_path(dir, successor);
    if path.try_exists()? {
        std::fs::remove_file(&path)?;
        File::open(path.parent().context("prepared successor has no parent")?)?.sync_all()?;
    }
    Ok(())
}

pub(super) fn append_transition_retirement(
    ctx: &Ctx,
    dir: &Path,
    topic: &str,
    source: &str,
    successor: &str,
) -> Result<()> {
    let mut consumed = JournalEvent::base(ctx, Utc::now(), topic, "consumed");
    consumed.file = Some(source.to_string());
    consumed.outcome = Some(ConsumeOutcome::Superseded.as_str().to_string());
    consumed.note = Some(format!("transitioned to {successor}"));
    append_event(ctx, dir, &consumed)
}

/// Stage a complete body, record the relation, publish the successor, and retire
/// the source. A pending relation retains its prepared bytes for a retry;
/// publication verifies the whole body before the source can leave its queue.
#[allow(clippy::too_many_arguments)]
pub(super) fn transition(
    ctx: &Ctx,
    filename: &str,
    to: JournalKind,
    body_file: Option<&str>,
    title: Option<&str>,
    reason: Option<&str>,
    dry_run: bool,
    acknowledge_claim: &[String],
    planned_by: &[String],
    no_planner: bool,
) -> Result<i32> {
    if (!planned_by.is_empty() || no_planner) && to != JournalKind::Plan {
        bail!("--planned-by and --no-planner require a plan target");
    }
    if !transition_allowed_target(to) {
        bail!(
            "--to {} is not a transition target; a decision is how a discussion ends, \
             not what it becomes, and note/memory/review are records rather than work",
            to.as_str()
        );
    }
    refuse_foreign_write(filename)?;
    if filename.contains(['/', '\\']) {
        bail!("transition takes an artifact filename inside the journal dir, not a path");
    }
    let Some((_, topic, from_kind)) = parse_artifact_name(filename) else {
        bail!("{filename:?} is not a journal artifact name (<timestamp>-<topic>-<kind>.md)");
    };
    if !is_actionable_kind(&from_kind) {
        bail!(
            "{filename} is a {from_kind} artifact, not an actionable item ({})",
            PRIMARY_ACTIONABLE_KINDS
                .iter()
                .copied()
                .chain(std::iter::once(LATER_KIND))
                .chain(std::iter::once(FEATURE_REQUEST_KIND))
                .chain(std::iter::once(FEEDBACK_KIND))
                .collect::<Vec<_>>()
                .join("|")
        );
    }
    if from_kind == to.as_str() {
        bail!("{} is already a {} artifact", filename, from_kind);
    }
    let supplied_body = body_file.map(read_body_verbatim).transpose()?;
    let dir = resolve_dir(&ctx.cwd)?;
    let _transition = if dry_run {
        None
    } else {
        Some(lock_journal_transition(&dir)?)
    };
    let source_path = dir.join(filename);
    if !source_path.is_file() {
        return Err(missing_write_target(&dir, filename));
    }
    let events = read_events(&dir)?;
    refuse_pending_successor(&dir, &events, filename)?;
    if is_consumed(&events, filename) {
        bail!("{filename} is already consumed (see the journal)");
    }
    // An unanswered question is not settled by a kind change. It remains
    // attached to the consumed source, where the answer operation can still
    // append its settlement and keep the original provenance visible.
    let open = unanswered_questions(&events, filename);
    if !open.is_empty() && !dry_run {
        eprintln!(
            "warning: {filename} holds {} unanswered question{} ({}) that the successor \
             does not settle; it remains answerable on the consumed source",
            open.len(),
            if open.len() == 1 { "" } else { "s" },
            open.join(", ")
        );
    }

    // The successor's body: the caller's body when given, otherwise the
    // source's own body under a heading that names what changed. A same-second
    // sibling of the same topic and kind derives the same name, so the name is
    // allocated against both stores before anything refers to it.
    let now = Utc::now();
    let stamp = now.format("%Y%m%dT%H%M%SZ").to_string();
    let derived_name = format!("{stamp}-{topic}-{}.md", to.as_str());
    let successor_name = allocate_artifact_name(&dir, &derived_name)?;
    let successor_path = dir.join(&successor_name);
    let source_bytes = std::fs::read(&source_path)
        .with_context(|| format!("cannot read {}", source_path.display()))?;
    let inherited = String::from_utf8_lossy(&source_bytes).into_owned();
    let body = match supplied_body {
        Some(body) => body,
        None => {
            let heading = format!(
                "\nTransitioned from `{filename}`: kind {} → {}.",
                from_kind,
                to.as_str()
            );
            format!("{inherited}{heading}\n")
        }
    };
    let mut contents = headed(&topic, title, None, &body)?;
    let planners = if to == JournalKind::Plan {
        let metadata = planner_metadata(
            &body,
            if body_file.is_some() { &[] } else { &events },
            filename,
        );
        if !no_planner && metadata.status == "malformed" {
            bail!("malformed planner metadata; correct it with `arc journal correct {filename} --target artifact --field planners`, or pass --no-planner");
        }
        let mut planners = if no_planner {
            Vec::new()
        } else {
            metadata.planners
        };
        for raw in planned_by {
            planners.push(planner_from_value(
                &serde_json::from_str(raw)
                    .with_context(|| format!("invalid --planned-by JSON: {raw}"))?,
            )?);
        }
        planners.sort_by(|a, b| a.key().cmp(&b.key()));
        planners.dedup();
        ensure_fresh_planners(
            &planners,
            ctx.session.as_deref(),
            &format!(
                "omit the field, correct an inherited planner with `arc journal correct \
                 {filename} --target artifact --field planners`, or pass --no-planner"
            ),
        )?;
        if no_planner || !planned_by.is_empty() || !planners.is_empty() {
            contents = apply_planner_headers(&contents, &planners);
        }
        Some(planners)
    } else {
        None
    };
    let supersession = format!("supersedes: {filename}\n\n",);
    if dry_run {
        println!("successor: {}", successor_path.display());
        println!("first lines:");
        for line in format!(
            "{supersession}{}",
            contents.lines().next().unwrap_or_default()
        )
        .lines()
        {
            println!("  {line}");
        }
        println!(
            "effects: write {} · transition event {} → {} · consume {} [superseded]",
            successor_path.display(),
            from_kind,
            to.as_str(),
            filename
        );
        return Ok(0);
    }
    let events = read_events(&dir)?;
    ensure_storage_settled(&dir, &events, filename)?;
    refuse_pending_successor(&dir, &events, filename)?;
    if is_consumed(&events, filename) {
        bail!("{filename} is already consumed (see the journal)");
    }
    ensure_claims_acknowledged(&events, filename, acknowledge_claim, "transition")?;

    if let Some(existing) = events
        .iter()
        .rev()
        .find(|event| event.event == "transition" && event.supersedes.as_deref() == Some(filename))
    {
        let successor = existing
            .file
            .as_deref()
            .context("transition event has no successor filename")?;
        let Some((_, existing_topic, existing_kind)) = parse_artifact_name(successor) else {
            bail!("transition event names malformed successor {successor}");
        };
        if existing_topic != topic || existing_kind != to.as_str() {
            bail!(
                "{filename} already has a transition to {successor}; retry that transition instead"
            );
        }
        // The successor may have been consumed and archived between the
        // interrupted transition and this retry. Resolving it across both
        // stores is what stops the retry recreating a hot duplicate that
        // shadows the real one.
        let prepared = match std::fs::read_to_string(transition_body_path(&dir, successor)) {
            Ok(body) => body,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                format!("{supersession}{contents}")
            }
            Err(error) => return Err(error.into()),
        };
        if prepared.lines().next() != Some(&format!("supersedes: {filename}")) {
            bail!("prepared successor does not match its source; recovery refuses");
        }
        match artifact_body_path(&dir, successor) {
            Some(path) if artifact_supersedes(&path).as_deref() != Some(filename) => bail!(
                "transition successor {} exists without the supersedes link to {}",
                path.display(),
                filename
            ),
            Some(path) => verify_successor(&path, &prepared)?,
            None => write_successor(&dir.join(successor), &prepared)?,
        }
        append_transition_retirement(ctx, &dir, &topic, filename, successor)?;
        cleanup_transition_body(&dir, successor)?;
        println!(
            "completed transition: {filename} → {successor} ({} superseded)",
            from_kind
        );
        return Ok(0);
    }

    let successor_name = match find_transition_artifact(&dir, &topic, to.as_str(), filename)? {
        Some(found) => found,
        // Allocated again under the transition lock, so a name taken between
        // the first derivation and the lock cannot be written over.
        None => allocate_artifact_name(&dir, &derived_name)?,
    };
    let successor_path = dir.join(&successor_name);
    let prepared = format!("{supersession}{contents}");
    if successor_path.try_exists()? {
        verify_successor(&successor_path, &prepared)?;
    }
    let prepared_path = transition_body_path(&dir, &successor_name);
    std::fs::create_dir_all(
        prepared_path
            .parent()
            .context("prepared successor has no parent")?,
    )?;
    File::open(&dir)?.sync_all()?;
    publish_exclusive_body(&prepared_path, prepared.as_bytes())?;

    // The relation is the durable intent. If the next write is interrupted,
    // the journal doctor can name it and a retry can finish it without
    // inventing another successor.
    let mut event = JournalEvent::base(ctx, now, &topic, "transition");
    event.planners = planners;
    event.file = Some(successor_name.clone());
    event.supersedes = Some(filename.to_string());
    event.note = reason.map(str::to_string);
    append_event(ctx, &dir, &event)?;
    if !successor_path.exists() {
        write_successor(&successor_path, &prepared)?;
    }
    append_transition_retirement(ctx, &dir, &topic, filename, &successor_name)?;
    cleanup_transition_body(&dir, &successor_name)?;
    println!(
        "transitioned: {filename} → {successor_name} ({} superseded)",
        from_kind
    );
    Ok(0)
}

/// Append a journal `consumed` event marking an artifact superseded by the
/// change opened from it, in the journal that holds the artifact. The artifact
/// file itself is never edited. For an artifact another project's journal
/// holds, `promotion` names the change, and the event carries it.
pub fn consume_superseded_by_change(
    ctx: &Ctx,
    reference: &str,
    change_id: &str,
    promotion: Option<&ForeignPromotion>,
    _transition: &JournalTransitionLock,
) -> Result<()> {
    let location = locate_artifact(ctx, reference)?;
    let filename = location.file.as_str();
    let Some((_, topic, _)) = parse_artifact_name(filename) else {
        bail!("{filename:?} is not a journal artifact name");
    };
    let dir = &location.hot;
    let events = read_events(dir)?;
    if is_consumed(&events, filename) {
        bail!("{filename} is already consumed (see the journal)");
    }
    let now = Utc::now();
    // Opening a change is the invoker saying where their own work on the
    // artifact went, so their claim closes with the outcome that names it.
    // Anybody else's claim is ended by the change opening and carries no
    // outcome: nothing here knows how their work stopped, and guessing would
    // credit them with a decision they never made.
    let owner = caller_claim_identity(ctx);
    if let Some(mine) = open_artifact_claims(&events, filename)
        .into_iter()
        .rev()
        .find(|claim| Some(&claim.state.owner) == owner.as_ref())
    {
        let mut event = JournalEvent::base(ctx, now, &topic, "claim-released");
        event.file = Some(filename.to_string());
        event.claim_id = Some(mine.state.claim_id.clone());
        event.outcome = Some("promoted".to_string());
        event.note = Some(format!("change {change_id}"));
        append_located_event(ctx, &location, &event)?;
    }
    let mut event = JournalEvent::base(ctx, now, &topic, "consumed");
    event.file = Some(filename.to_string());
    event.outcome = Some("superseded".to_string());
    if location.foreign {
        if let Some(promotion) = promotion {
            event.note = Some(format!(
                "change {change_id} in repository {}",
                promotion.repository_id
            ));
            event.promotion = Some(promotion.clone());
        } else {
            event.note = Some(format!("change {change_id}"));
        }
    } else {
        event.note = Some(format!("change {change_id}"));
        if let Some(promotion) = promotion {
            // Strip local filesystem anchor from same-project consumption
            // events so exported journal bundles never leak local paths.
            let mut local_promotion = promotion.clone();
            local_promotion.anchor = None;
            event.promotion = Some(local_promotion);
        }
    }
    append_located_event(ctx, &location, &event)
}

/// Record in the journal that holds an artifact that a change in another
/// project took it up. The owning journal's ledger has no record of that
/// change, so this event is how its inventory, open queue, and workspace
/// report learn of the promotion. The event names the invoking identity like
/// any other; the promoting project is named by `promotion`, and the owning
/// journal's binding is left as it is.
pub(crate) fn record_foreign_promotion(
    ctx: &Ctx,
    reference: &str,
    promotion: &ForeignPromotion,
) -> Result<()> {
    let location = locate_artifact(ctx, reference)?;
    if !location.foreign {
        return Ok(());
    }
    let Some((_, topic, _)) = parse_artifact_name(&location.file) else {
        bail!("{:?} is not a journal artifact name", location.file);
    };
    let mut event = JournalEvent::base(ctx, Utc::now(), &topic, "promoted");
    event.file = Some(location.file.clone());
    event.promotion = Some(promotion.clone());
    append_located_event(ctx, &location, &event)
}

/// The promoting side of a cross-project promotion: this project's ledger
/// and checkout, naming `change_id`.
pub(crate) fn promotion_from(
    ctx: &Ctx,
    store: &Store,
    change_id: &str,
    basis: &str,
) -> ForeignPromotion {
    let anchor = resolve(&ctx.cwd)
        .ok()
        .and_then(|resolution| resolution.anchor)
        .or_else(|| {
            std::fs::canonicalize(&ctx.cwd)
                .ok()
                .and_then(|cwd| repo_root(&cwd).ok())
        });
    ForeignPromotion {
        repository_id: store.repository_id.clone(),
        change_id: change_id.to_string(),
        anchor: anchor.map(|path| path.display().to_string()),
        basis: basis.to_string(),
        slice: None,
        brief_event_id: None,
    }
}

/// Append to the journal a location names. The caller's own journal records
/// its project binding on first write; another project's journal is never
/// bound to the caller.
pub(super) fn append_located_event(
    ctx: &Ctx,
    location: &ArtifactLocation,
    event: &JournalEvent,
) -> Result<()> {
    if location.foreign {
        write_event(&location.hot, event)
    } else {
        append_event(ctx, &location.hot, event)
    }
}

/// Best-effort lifecycle narration into the advisory journal. Does nothing
/// unless `[journal] auto_log` is set. A write failure, or a configuration
/// that cannot be loaded, is a warning, never a propagated error: the
/// authoritative ledger transition already succeeded.
pub fn auto_log(ctx: &Ctx, topic: &str, message: &str) {
    if !valid_topic(topic) {
        return;
    }
    match auto_log_enabled(config::load().map(|cfg| cfg.journal_auto_log)) {
        Ok(true) => {}
        Ok(false) => return,
        Err(warning) => {
            eprintln!("{warning}");
            return;
        }
    }
    if let Err(error) = try_auto_log(ctx, topic, message) {
        eprintln!("warning: journal auto-log failed: {error:#}");
    }
}

/// Whether `[journal] auto_log` is on, or the warning that says why it is
/// off when the configuration that holds it could not be loaded.
pub(super) fn auto_log_enabled(setting: Result<bool>) -> std::result::Result<bool, String> {
    setting.map_err(|error| {
        format!("warning: journal auto-log is off: cannot load the arc configuration: {error:#}")
    })
}

pub(super) fn try_auto_log(ctx: &Ctx, topic: &str, message: &str) -> Result<()> {
    let dir = resolve_dir(&ctx.cwd)?;
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("cannot create journal dir {}", dir.display()))?;
    append_journal(&dir, ctx, Utc::now(), topic, message, None)
}
