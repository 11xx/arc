use super::*;

pub(super) fn live_memories(dir: &Path) -> Result<Vec<ArtifactEntry>> {
    let journal = read_events(dir)?;
    live_memories_from(dir, &journal)
}

pub(super) fn live_memories_from(
    dir: &Path,
    journal: &[JournalEvent],
) -> Result<Vec<ArtifactEntry>> {
    let index = FileIndex::new(journal);
    let mut names = Vec::new();
    if dir.is_dir() {
        for entry in
            std::fs::read_dir(dir).with_context(|| format!("cannot read {}", dir.display()))?
        {
            let name = entry?.file_name().to_string_lossy().to_string();
            if parse_artifact_name(&name).is_some_and(|(_, _, kind)| kind == "memory")
                && !is_consumed(index.of(&name), &name)
            {
                names.push(name);
            }
        }
    }
    names.sort();
    names.reverse();
    Ok(names
        .into_iter()
        .filter_map(|name| {
            let (timestamp, topic, _) = parse_artifact_name(&name)?;
            let related = index.of(&name);
            let (resolution, resolution_basis) = artifact_resolution(related, &name);
            let (last_position_at, has_archived_positions) = position_metadata(related, &name);
            Some(ArtifactEntry {
                filed_at: filed_at_of(&timestamp),
                timestamp_status: TimestampStatus::classify(&timestamp).as_str(),
                heading: amended_heading(related, dir, &name),
                file: name,
                timestamp,
                topic,
                kind: None,
                age_seconds: None,
                lane: None,
                change: None,
                verification: None,
                amendments: None,
                sources: None,
                claims: Vec::new(),
                availability: None,
                claim_history: None,
                storage: "hot".to_string(),
                resolution,
                resolution_basis,
                last_position_at,
                has_archived_positions,
                questions: Vec::new(),
                promotions: None,
                promotion_state: None,
                concluded_by: None,
                feedback_key: None,
                route: None,
                parked: None,
                facts: InventoryFacts::default(),
            })
        })
        .collect())
}

pub(super) fn render_memories(memories: &[ArtifactEntry]) {
    println!("memory:");
    if memories.is_empty() {
        println!("  (none)");
    }
    for memory in memories {
        println!(
            "  {}  {}",
            memory.file,
            memory.heading.as_deref().unwrap_or("")
        );
    }
}

/// A prepared promotion fixes the destination and event bytes before publication.
/// Retries validate both bodies and finish the same relation without duplicating it.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MemoryPromotion {
    pub(super) global: PathBuf,
    pub(super) body: String,
    pub(super) promoted: JournalEvent,
    pub(super) consumed: JournalEvent,
}

pub(super) fn promotion_event_recorded(
    events: &[JournalEvent],
    event: &JournalEvent,
) -> Result<bool> {
    let expected = serde_json::to_value(event)?;
    for recorded in events {
        if serde_json::to_value(recorded)? == expected {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn promote_memory(ctx: &Ctx, filename: &str) -> Result<i32> {
    let (topic, kind) = check_artifact_name(ctx, filename)?;
    if kind != "memory" {
        bail!("journal promote accepts only project memories");
    }
    let project = resolve_dir(&ctx.cwd)?;
    let global = config::global_journal_dir()?;
    if is_global_dir(&project)? {
        bail!("promotion needs a project memory, not a global memory");
    }
    // Both guarded locks precede intent, artifact, and event publication.
    let intent = promotion_intent(&project, filename);
    if intent.try_exists()? {
        recover_memory_promotion(&project, filename)?;
        let events = read_events(&project)?;
        let successor = events
            .iter()
            .rev()
            .find_map(|event| {
                (event.event == "consumed" && event.file.as_deref() == Some(filename))
                    .then(|| event.note.as_deref()?.strip_prefix("promoted to global::"))
                    .flatten()
            })
            .context("recovered promotion has no consumption record")?;
        println!("{}", global.join(successor).display());
        return Ok(0);
    }
    let (_source_lock, _destination_lock) = lock_two_journal_transitions(&project, &global)?;
    let events = read_events(&project)?;
    if !open_artifact_claims(&events, filename).is_empty() {
        bail!("{filename} carries open claims; release each with `arc claim {filename} --release --outcome paused|abandoned|expired` before promotion");
    }
    if !unanswered_questions(&events, filename).is_empty() {
        bail!("cannot promote a memory with unanswered questions");
    }
    let global_ctx = ctx.with_cwd(global.clone());
    ensure_bound(&global_ctx, &global)?;
    read_events(&global)?;
    let anchor = resolve(&ctx.cwd)?.anchor.unwrap_or_else(|| ctx.cwd.clone());
    let source = format!("{}::{filename}", config::path_slug(&anchor));
    let pending: MemoryPromotion = if intent.try_exists()? {
        serde_json::from_slice(&std::fs::read(&intent)?)
            .context("cannot read pending memory promotion")?
    } else {
        let (_, path, _, _) = open_artifact(ctx, filename)?;
        let body = std::fs::read_to_string(&path)?;
        let now = Utc::now();
        let stamp = now.format("%Y%m%dT%H%M%SZ");
        let successor = allocate_artifact_name(&global, &format!("{stamp}-{topic}-memory.md"))?;
        let mut promoted = JournalEvent::base(&global_ctx, now, &topic, "note");
        promoted.file = Some(successor.clone());
        promoted.note = Some(format!("promoted from {source}"));
        let mut consumed = JournalEvent::base(ctx, now, &topic, "consumed");
        consumed.file = Some(filename.to_string());
        consumed.outcome = Some("superseded".to_string());
        consumed.note = Some(format!("promoted to global::{successor}"));
        consumed.promoted_to_global = Some(successor.clone());
        let pending = MemoryPromotion {
            global: global.clone(),
            body,
            promoted,
            consumed,
        };
        publish_exchange_file(&intent, &serde_json::to_vec(&pending)?)?;
        pending
    };
    let successor = pending
        .promoted
        .file
        .as_deref()
        .context("pending promotion has no destination")?;
    if pending.global != global
        || successor.contains(['/', '\\'])
        || !parse_artifact_name(successor).is_some_and(|(_, t, k)| t == topic && k == "memory")
        || pending.promoted.event != "note"
        || pending.promoted.topic != topic
        || pending.promoted.note.as_deref() != Some(&format!("promoted from {source}"))
        || pending.consumed.event != "consumed"
        || pending.consumed.topic != topic
        || pending.consumed.file.as_deref() != Some(filename)
        || pending.consumed.outcome.as_deref() != Some("superseded")
        || pending.consumed.note.as_deref() != Some(&format!("promoted to global::{successor}"))
        || pending
            .consumed
            .promoted_to_global
            .as_deref()
            .is_some_and(|dest| dest != successor)
    {
        bail!("pending memory promotion does not match this source and global journal; recovery refuses");
    }
    ensure_storage_settled(&project, &events, filename)?;
    if std::fs::read_to_string(project.join(filename))? != pending.body {
        bail!("source body changed after promotion preparation; recovery refuses");
    }
    let retired = promotion_event_recorded(&events, &pending.consumed)?;
    if is_consumed(&events, filename) && !retired {
        bail!("source was consumed outside the pending promotion; recovery refuses");
    }
    let (_source_events, _destination_events) =
        lock_two_journal_files_for_exchange(&project, &global, JOURNAL_EVENTS_LOCK, "events")?;
    stage_memory_promotion(&project, filename, &pending)?;
    finish_exchange_transaction(&global)?;
    println!("{}", global.join(successor).display());
    Ok(0)
}

pub(super) fn global_memories() -> Result<Vec<ArtifactEntry>> {
    let dir = config::global_journal_dir()?;
    ensure_exchange_settled(&dir)?;
    if dir.try_exists()? && !dir.is_dir() {
        bail!("global journal {} is not a directory", dir.display());
    }
    let mut memories = live_memories(&dir)?;
    let now = Utc::now();
    for memory in &mut memories {
        memory.heading = memory
            .heading
            .as_deref()
            .map(|heading| heading.trim_start_matches('#').trim().to_string());
        memory.age_seconds = memory
            .filed_at
            .as_deref()
            .and_then(|stamp| DateTime::parse_from_rfc3339(stamp).ok())
            .map(|stamp| (now - stamp.with_timezone(&Utc)).num_seconds().max(0) as u64);
    }
    Ok(memories)
}

pub(super) fn render_global_memories(memories: &[ArtifactEntry]) {
    println!("global memory (read with `arc journal show --global <file>`):");
    if memories.is_empty() {
        println!("  (none)");
    }
    for memory in memories {
        let age = memory
            .age_seconds
            .map(|seconds| format!("{}d", seconds / 86400))
            .unwrap_or_else(|| "unknown age".to_string());
        println!(
            "  {}  {}  ({age})",
            memory.file,
            memory.heading.as_deref().unwrap_or("")
        );
    }
}

pub(crate) fn catchup_view(ctx: &Ctx, limit: usize, json: bool, archived: bool) -> Result<i32> {
    catchup(ctx, limit, json, archived)
}

pub(super) fn catchup(ctx: &Ctx, limit: usize, json: bool, archived: bool) -> Result<i32> {
    let resolution = resolve(&ctx.cwd)?;
    let hot_dir = resolution.directory;
    let project = resolution.anchor.as_deref().unwrap_or(&ctx.cwd);
    let dir = if archived {
        archive_dir(&hot_dir)
    } else {
        hot_dir.clone()
    };
    let now = Utc::now();

    let (files, claims, journal_tail, lanes, memories, pins, workbenches) =
        if let Some(cached_view) =
            try_catchup_from_cache(ctx, &hot_dir, project, limit, archived, now)
        {
            cached_view
        } else {
            let report = project_inventory_bounded_with_states(
                ctx,
                &hot_dir,
                project,
                None,
                archived,
                None,
                true,
                Some(limit),
                None,
                archived,
            )?;
            let journal = report.events;
            let files = report.items;
            let claims: Vec<_> = files
                .iter()
                .flat_map(|f| f.claims.iter().cloned())
                .collect();
            let journal_tail = journal_tail_from(&journal, limit)?;
            let lanes = lanes_from_journal(&journal, now);
            let memories = if archived {
                Vec::new()
            } else {
                live_memories_from(&hot_dir, &journal)?
            };
            let pins = if archived {
                Vec::new()
            } else {
                pins::pin_rows_from(&hot_dir, &journal)?
            };
            let workbenches = if archived {
                Vec::new()
            } else {
                workbench::open_rows_in(&hot_dir, &journal)
            };
            (
                files,
                claims,
                journal_tail,
                lanes,
                memories,
                pins,
                workbenches,
            )
        };

    if json {
        let out = Catchup {
            schema: "arc-journal-catchup/9",
            dir: dir.display().to_string(),
            lanes,
            claims,
            pins,
            workbenches,
            memories,
            files,
            journal_tail,
        };
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        crate::context::render_build_warning(project);
        if !pins.is_empty() {
            pins::render_pins(&pins, now);
        }
        render_lanes(&lanes, now);
        workbench::render_catchup(&workbenches, false);
        render_catchup_claims(&claims, now);
        if !archived {
            render_memories(&memories);
        }
        print_dir_header(&dir);
        println!("artifacts (newest first):");
        if files.is_empty() {
            println!("  (none)");
        }
        for f in &files {
            println!("  {}  {}", f.file, f.heading.as_deref().unwrap_or(""));
        }
        println!("journal tail:");
        if journal_tail.is_empty() {
            println!("  (none)");
        }
        for line in &journal_tail {
            println!("  {line}");
        }
    }
    Ok(0)
}
