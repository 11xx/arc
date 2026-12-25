use super::*;

/// Atomically publish one artifact body (new or updated) and its journal
/// event through the recoverable journal transaction under the caller's
/// transition lock and the journal events lock (`transition` -> `events`).
///
/// Acquiring `events.lock`, validating the filename bound, and checking
/// event-log writability before writing the artifact body prevents lock
/// timeouts, unwritable logs, or unpublishable filenames from leaving
/// unrecorded files or stranding `exchange/pending.json`. If commit fails
/// before either the body or `events.jsonl` changes from its baseline, the
/// uncommittable intent is removed under the events lock.
pub(super) fn commit_body_and_event(
    ctx: &Ctx,
    dir: &Path,
    filename: &str,
    existing_body_digest: Option<String>,
    new_body: String,
    event: &JournalEvent,
    images: &[attachments::ValidatedAttachment],
) -> Result<()> {
    let cold = event.storage_at_write.as_deref() == Some("archived");
    commit_body_and_event_in(
        ctx,
        dir,
        filename,
        existing_body_digest,
        new_body,
        event,
        images,
        cold,
    )
}

pub(super) fn staged_attachments(
    images: &[attachments::ValidatedAttachment],
    cold: bool,
) -> Vec<StagedAttachment> {
    let storage = if cold {
        crate::journal_exchange::COLD_STORAGE
    } else {
        crate::journal_exchange::HOT_STORAGE
    };
    images
        .iter()
        .map(|image| StagedAttachment {
            storage: storage.to_string(),
            attachment: image.to_bundled(),
        })
        .collect()
}

pub(super) fn commit_body_and_events(
    ctx: &Ctx,
    dir: &Path,
    filename: &str,
    existing_body_digest: Option<String>,
    new_body: String,
    records: &[JournalEvent],
    images: &[attachments::ValidatedAttachment],
) -> Result<()> {
    commit_body_and_events_staged(
        ctx,
        dir,
        filename,
        existing_body_digest,
        new_body,
        records,
        staged_attachments(images, false),
        false,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn commit_body_and_event_in(
    ctx: &Ctx,
    dir: &Path,
    filename: &str,
    existing_body_digest: Option<String>,
    new_body: String,
    event: &JournalEvent,
    images: &[attachments::ValidatedAttachment],
    cold: bool,
) -> Result<()> {
    commit_body_and_events_staged(
        ctx,
        dir,
        filename,
        existing_body_digest,
        new_body,
        std::slice::from_ref(event),
        staged_attachments(images, cold),
        cold,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn commit_body_and_events_staged(
    ctx: &Ctx,
    dir: &Path,
    filename: &str,
    existing_body_digest: Option<String>,
    new_body: String,
    records: &[JournalEvent],
    attachments: Vec<StagedAttachment>,
    cold: bool,
    spooled: Option<SpooledEntry>,
) -> Result<()> {
    if filename.len() > MAX_ARTIFACT_FILENAME_BYTES {
        bail!(
            "artifact filename is too long ({} bytes; maximum is {MAX_ARTIFACT_FILENAME_BYTES} bytes)",
            filename.len()
        );
    }
    if let Err(error) = ensure_bound(ctx, dir) {
        eprintln!("warning: could not record this journal's project binding: {error:#}");
    }
    let events_lock = lock_journal_events(dir)?;
    let needs_strict_check = records
        .iter()
        .any(|event| event.relation.is_some() || event.deployment.is_some());
    if needs_strict_check {
        let events = read_events_strict_in(dir)?.unwrap_or_default();
        for event in records {
            if let Some(link) = &event.relation {
                link.check_write(ctx, dir, &events)?;
            }
            if let Some(receipt) = &event.deployment {
                receipt.submission.check_write(dir, &events)?;
            }
        }
    }
    publish_body_and_events_locked(
        dir,
        filename,
        existing_body_digest,
        new_body,
        records,
        attachments,
        cold,
        spooled,
        &events_lock,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn publish_body_and_events_locked(
    dir: &Path,
    filename: &str,
    existing_body_digest: Option<String>,
    new_body: String,
    records: &[JournalEvent],
    attachments: Vec<StagedAttachment>,
    cold: bool,
    spooled: Option<SpooledEntry>,
    _events: &JournalTransitionLock,
) -> Result<()> {
    if filename.len() > MAX_ARTIFACT_FILENAME_BYTES {
        bail!(
            "artifact filename is too long ({} bytes; maximum is {MAX_ARTIFACT_FILENAME_BYTES} bytes)",
            filename.len()
        );
    }
    std::fs::create_dir_all(dir)
        .with_context(|| format!("cannot create archive dir {}", dir.display()))?;
    let path = if cold {
        archive_dir(dir).join(filename)
    } else {
        dir.join(filename)
    };
    if existing_body_digest.is_none() && path.exists() {
        bail!(
            "cannot create {} (an artifact with this second's timestamp already exists)",
            path.display()
        );
    }
    writable_event_log(dir)?;
    let delta = prepare_events_delta(dir, records)?;

    let artifact = crate::journal_exchange::BundledArtifact {
        file: filename.to_string(),
        storage: if cold {
            crate::journal_exchange::COLD_STORAGE
        } else {
            crate::journal_exchange::HOT_STORAGE
        }
        .to_string(),
        digest: crate::journal_exchange::body_digest(&new_body),
        body: new_body,
        events: Vec::new(),
    };
    let pending = ExchangeTransaction {
        bodies: vec![artifact],
        body_bases: Some(vec![existing_body_digest.clone()]),
        attachments,
        events: String::new(),
        events_basis: None,
        events_delta: Some(delta.clone()),
        receipt: None,
        promotion: None,
        spooled,
    };
    let pending_path = exchange_pending_path(dir);
    publish_exchange_file(&pending_path, &serde_json::to_vec(&pending)?)?;
    match finish_exchange_transaction(dir) {
        Ok(()) => Ok(()),
        Err(error) => {
            // If neither the body nor events.jsonl moved off its baseline,
            // nothing durable was published yet: discard the uncommittable
            // intent so it cannot strand subsequent journal writes.
            let log_unchanged = log_matches_delta_basis(dir, &delta);
            let body_unchanged = match &existing_body_digest {
                None => !path.exists(),
                Some(expected) => body_digest(&path).ok().as_deref() == Some(expected.as_str()),
            };
            if log_unchanged && body_unchanged && pending_path.try_exists().unwrap_or(false) {
                let _ = std::fs::remove_file(&pending_path);
                if let Some(parent) = pending_path.parent() {
                    let _ = File::open(parent).and_then(|dir_file| dir_file.sync_all());
                }
            }
            Err(error)
        }
    }
}

pub(super) fn append_journal(
    dir: &Path,
    ctx: &Ctx,
    now: chrono::DateTime<Utc>,
    topic: &str,
    message: &str,
    filename: Option<&str>,
) -> Result<()> {
    let mut event = JournalEvent::base(ctx, now, topic, "log");
    if let Some(name) = filename {
        event.event = "note".to_string();
        event.file = Some(name.to_string());
        if !message.starts_with("wrote ") {
            event.title = Some(message.to_string());
        }
    } else if let Some((file, rest)) = message
        .strip_prefix("consumed ")
        .and_then(|rest| rest.split_once(" ["))
    {
        if let Some((outcome, note)) = rest.split_once(']') {
            event.event = "consumed".to_string();
            event.file = Some(file.to_string());
            event.outcome = Some(outcome.to_string());
            event.note = parse_optional_text(note).flatten();
        } else {
            event.message = Some(message.to_string());
        }
    } else if let Some(rest) = message.strip_prefix("archived ") {
        let (file, note) = rest
            .split_once(": ")
            .map_or((rest, None), |(f, n)| (f, Some(n)));
        event.event = "archived".to_string();
        event.file = Some(file.to_string());
        event.note = note.map(str::to_string);
    } else if let Some(marker) = parse_lane_marker(message) {
        match marker {
            LaneMarker::Opened { ttl, scope, status } => {
                event.event = "lane-opened".to_string();
                event.ttl_seconds = Some(ttl);
                event.scope = Some(scope);
                event.status = status;
            }
            LaneMarker::Renewed { ttl, status } => {
                event.event = "lane-renewed".to_string();
                event.ttl_seconds = ttl;
                event.status = status;
            }
            LaneMarker::Closed { outcome, note } => {
                event.event = "lane-closed".to_string();
                event.outcome = Some(outcome);
                event.note = note;
            }
        }
    } else {
        event.message = Some(message.to_string());
    }
    append_event(ctx, dir, &event)
}

pub(super) fn append_event(ctx: &Ctx, dir: &Path, event: &JournalEvent) -> Result<()> {
    append_events(ctx, dir, std::slice::from_ref(event))
}

/// Append several journal events atomically as one recoverable journal
/// transaction under `dir`'s event log lock.
pub(super) fn append_events(ctx: &Ctx, dir: &Path, records: &[JournalEvent]) -> Result<()> {
    if records.is_empty() {
        return Ok(());
    }
    bind_before_append(ctx, dir);
    write_events(dir, records)
}

pub(super) fn bind_before_append(ctx: &Ctx, dir: &Path) {
    if let Err(error) = ensure_bound(ctx, dir) {
        eprintln!("warning: could not record this journal's project binding: {error:#}");
    }
}

pub(super) fn write_event(dir: &Path, event: &JournalEvent) -> Result<()> {
    write_events(dir, std::slice::from_ref(event))
}

pub(super) fn write_events(dir: &Path, records: &[JournalEvent]) -> Result<()> {
    let events = lock_journal_events(dir)?;
    write_events_locked(dir, records, &events)
}

pub(super) fn write_events_locked(
    dir: &Path,
    records: &[JournalEvent],
    events: &JournalTransitionLock,
) -> Result<()> {
    commit_events_locked(dir, records, None, FailedAppend::KeepIntent, events)
}

/// What an append that could not touch the log leaves behind.
pub(super) enum FailedAppend {
    /// The intent holds the whole write, and the next journal write
    /// completes it.
    KeepIntent,
    /// The caller still holds the write in an outbox entry, or puts it in
    /// one, so an intent here would file it a second time.
    WithdrawIntent,
}

pub(super) fn commit_events_locked(
    dir: &Path,
    records: &[JournalEvent],
    spooled: Option<SpooledEntry>,
    on_failure: FailedAppend,
    _events: &JournalTransitionLock,
) -> Result<()> {
    let delta = prepare_events_delta(dir, records)?;
    let pending = ExchangeTransaction {
        bodies: Vec::new(),
        body_bases: Some(Vec::new()),
        attachments: Vec::new(),
        events: String::new(),
        events_basis: None,
        events_delta: Some(delta.clone()),
        receipt: None,
        promotion: None,
        spooled,
    };
    let pending_path = exchange_pending_path(dir);
    publish_exchange_file(&pending_path, &serde_json::to_vec(&pending)?)?;
    let result = finish_exchange_transaction(dir);
    forget_projection(dir);
    if result.is_err()
        && matches!(on_failure, FailedAppend::WithdrawIntent)
        && log_matches_delta_basis(dir, &delta)
    {
        cleanup_exchange_transaction(&pending_path, None, |_| Ok(()))?;
    }
    result
}
