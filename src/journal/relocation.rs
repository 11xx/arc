use super::*;

/// What a relocation was told to accept instead of refusing.
pub(super) struct RelocationAcknowledgements<'a> {
    pub(super) claims: &'a [String],
    pub(super) transition: bool,
    pub(super) questions: bool,
}

/// One artifact a relocation moves, checked before anything moves.
pub(super) struct RelocationPlan {
    file: String,
    topic: String,
    /// Copies of the body inside the journal: hot, cold, and a prepared
    /// transition copy, whichever exist.
    copies: Vec<PathBuf>,
    digest: String,
    destination: PathBuf,
    /// Whether the destination already holds this body.
    copied: bool,
    /// Whether the tombstone is already recorded: an interrupted relocation.
    recorded: bool,
    claims: Vec<String>,
    /// Content-addressed attachments referenced by this artifact.
    attachments: Vec<attachments::AttachmentId>,
}

pub(super) fn relocate(
    ctx: &Ctx,
    files: &[String],
    to: &str,
    reason: &str,
    accept: RelocationAcknowledgements<'_>,
    dry_run: bool,
) -> Result<i32> {
    if reason.trim().is_empty() {
        bail!("--reason must not be empty");
    }
    let hot = resolve_dir(&ctx.cwd)?;
    let destination = relocation_destination(ctx, &hot, to)?;
    let _transition = (!dry_run)
        .then(|| lock_journal_transition(&hot))
        .transpose()?;
    let events = read_events(&hot)?;
    let mut plans: Vec<RelocationPlan> = Vec::new();
    for file in files {
        if plans.iter().any(|plan| &plan.file == file) {
            continue;
        }
        plans.push(plan_relocation(
            ctx,
            &hot,
            &events,
            file,
            &destination,
            &accept,
        )?);
    }
    for plan in &plans {
        if dry_run {
            println!(
                "would relocate: {} -> {} ({})",
                plan.file,
                plan.destination.display(),
                plan.digest
            );
            continue;
        }
        execute_relocation(ctx, &hot, plan, reason.trim())?;
        println!(
            "relocated: {} -> {} ({})",
            plan.file,
            plan.destination.display(),
            plan.digest
        );
    }
    if dry_run {
        println!("dry run: nothing written");
    }
    Ok(0)
}

/// The absolute destination directory, refused when arc reads anything
/// beneath it.
pub(super) fn relocation_destination(ctx: &Ctx, hot: &Path, to: &str) -> Result<PathBuf> {
    let requested = config::expand_tilde(to)?;
    let requested = if requested.is_absolute() {
        requested
    } else {
        ctx.cwd.join(requested)
    };
    let resolved = resolve_existing_prefix(&requested)?;
    let cfg = config::load()?;
    let mut protected = vec![cfg.ai_home.clone(), hot.to_path_buf(), archive_dir(hot)];
    if let Some(data_root) = &cfg.data_root {
        protected.push(data_root.clone());
    }
    for (_, journal) in crate::registry::known_journals(&cfg)? {
        protected.push(archive_dir(&journal));
        protected.push(journal);
    }
    for root in protected {
        let root = resolve_existing_prefix(&root)?;
        if resolved.starts_with(&root) {
            bail!(
                "{} is inside {}, which arc reads; relocate to a directory outside arc",
                resolved.display(),
                root.display()
            );
        }
    }
    Ok(resolved)
}

/// `path` with its longest existing prefix canonicalized and the rest kept,
/// so a destination not created yet compares like one that exists.
pub(super) fn resolve_existing_prefix(path: &Path) -> Result<PathBuf> {
    let mut existing = path.to_path_buf();
    let mut rest = Vec::new();
    while !existing.exists() {
        let Some(name) = existing.file_name() else {
            break;
        };
        rest.push(name.to_os_string());
        if !existing.pop() {
            break;
        }
    }
    let mut resolved = std::fs::canonicalize(&existing)
        .with_context(|| format!("cannot resolve {}", existing.display()))?;
    for name in rest.into_iter().rev() {
        if name == ".." || name == "." {
            bail!("{} must not climb out with `..`", path.display());
        }
        resolved.push(name);
    }
    Ok(resolved)
}

pub(super) fn plan_relocation(
    ctx: &Ctx,
    hot: &Path,
    events: &[JournalEvent],
    file: &str,
    destination: &Path,
    accept: &RelocationAcknowledgements<'_>,
) -> Result<RelocationPlan> {
    let (topic, _) = check_artifact_name(ctx, file)?;
    let copies: Vec<PathBuf> = [
        hot.join(file),
        archive_dir(hot).join(file),
        transition_body_path(hot, file),
    ]
    .into_iter()
    .filter(|path| path.is_file())
    .collect();
    let target = destination.join(file);
    if let Some(tombstone) = relocation(events, file) {
        let digest = tombstone.storage_digest.clone().unwrap_or_default();
        let recorded = tombstone.storage_destination.as_deref().map(PathBuf::from);
        if copies.is_empty() {
            bail!(
                "{file} was already relocated to {}",
                recorded.as_deref().unwrap_or(&target).display()
            );
        }
        // An interrupted relocation: the tombstone is written and the copy
        // verified, so only the journal's copies remain to remove.
        let recorded = recorded.context("the tombstone names no destination")?;
        if !recorded.is_file() || body_digest(&recorded)? != digest {
            bail!(
                "{file} has a tombstone naming {}, which does not hold its body; restore that copy before finishing the relocation",
                recorded.display()
            );
        }
        let dest_dir = recorded
            .parent()
            .context("recorded relocation destination has no parent")?;
        let recorded_bytes = read_bytes_nofollow(&recorded)?;
        let body_text = String::from_utf8_lossy(&recorded_bytes);
        let planned_attachments =
            attachments::plan_relocation_attachments(hot, events, file, &body_text, dest_dir)?;
        return Ok(RelocationPlan {
            file: file.to_string(),
            topic,
            copies,
            digest,
            destination: recorded,
            copied: true,
            recorded: true,
            claims: Vec::new(),
            attachments: planned_attachments,
        });
    }
    let Some(body) = artifact_body_path(hot, file) else {
        return Err(missing_write_target(hot, file));
    };
    pins::refuse_pinned_move(events, file, "relocate")?;
    let digest = body_digest(&body)?;
    for copy in &copies {
        if copy != &transition_body_path(hot, file) && body_digest(copy)? != digest {
            bail!("conflicting hot and cold bodies for {file}");
        }
    }
    let body_bytes = read_bytes_nofollow(&body)?;
    let body_text = String::from_utf8_lossy(&body_bytes);
    let planned_attachments =
        attachments::plan_relocation_attachments(hot, events, file, &body_text, destination)?;
    let unfinished = pending_storage(events, file).is_some()
        || pending_transition(hot, events, file)
        || events.iter().any(|event| {
            event.event == "transition"
                && event.supersedes.as_deref() == Some(file)
                && !event.creates_artifact(hot, events)
        });
    if unfinished && !accept.transition {
        bail!(
            "{file} has an unfinished transition or storage move; finish it first (journal doctor names it), or pass --acknowledge-transition to leave it unfinished"
        );
    }
    ensure_claims_acknowledged(events, file, accept.claims, "relocate")?;
    let questions = unanswered_questions(events, file);
    if !questions.is_empty() && !accept.questions {
        bail!(
            "{file} holds {} unanswered question{} ({}); pass --drop-questions to leave {} undecided",
            questions.len(),
            if questions.len() == 1 { "" } else { "s" },
            questions.join(", "),
            if questions.len() == 1 { "it" } else { "them" }
        );
    }
    let copied = match std::fs::symlink_metadata(&target) {
        Ok(_) if body_digest(&target).ok().as_deref() == Some(digest.as_str()) => true,
        Ok(_) => bail!(
            "{} already exists with a different body; nothing was relocated",
            target.display()
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => {
            return Err(error).with_context(|| format!("cannot inspect {}", target.display()))
        }
    };
    Ok(RelocationPlan {
        file: file.to_string(),
        topic,
        copies,
        digest,
        destination: target,
        copied,
        recorded: false,
        claims: open_artifact_claims(events, file)
            .into_iter()
            .map(|claim| claim.state.claim_id)
            .collect(),
        attachments: planned_attachments,
    })
}

/// Copy, verify, record, then remove: an interruption at any step leaves
/// the body in the journal or a tombstone naming a verified copy, and a
/// rerun finishes from there.
pub(super) fn execute_relocation(
    ctx: &Ctx,
    hot: &Path,
    plan: &RelocationPlan,
    reason: &str,
) -> Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
    let directory = plan
        .destination
        .parent()
        .context("destination has no parent")?;
    if !plan.copied {
        if !directory.is_dir() {
            std::fs::create_dir_all(directory)
                .with_context(|| format!("cannot create {}", directory.display()))?;
            std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))?;
        }
        let source = plan.copies.first().context("no copy to relocate")?;
        let body = std::fs::read(source)?;
        let staged = directory.join(format!(".{}.{}.relocating", plan.file, ulid::Ulid::new()));
        let mut out = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&staged)
            .with_context(|| format!("cannot write {}", staged.display()))?;
        out.write_all(&body)?;
        out.sync_all()?;
        drop(out);
        let linked = std::fs::hard_link(&staged, &plan.destination);
        std::fs::remove_file(&staged)?;
        linked.with_context(|| format!("cannot create {}", plan.destination.display()))?;
        File::open(directory)?.sync_all()?;
    }
    if body_digest(&plan.destination)? != plan.digest {
        bail!(
            "{} does not match {}'s digest; nothing was removed",
            plan.destination.display(),
            plan.file
        );
    }
    attachments::copy_relocation_attachments(hot, directory, &plan.attachments)?;
    if !plan.recorded {
        let mut event = JournalEvent::base(ctx, Utc::now(), &plan.topic, "relocated");
        event.file = Some(plan.file.clone());
        event.note = Some(reason.to_string());
        event.storage_source = plan.copies.first().map(|path| path.display().to_string());
        event.storage_destination = Some(plan.destination.display().to_string());
        event.storage_digest = Some(plan.digest.clone());
        event.storage_claims = plan.claims.clone();
        append_event(ctx, hot, &event)?;
    }
    for copy in &plan.copies {
        std::fs::remove_file(copy).with_context(|| format!("cannot remove {}", copy.display()))?;
        File::open(copy.parent().context("copy has no parent")?)?.sync_all()?;
    }
    if !plan.attachments.is_empty() {
        let events = read_events(hot)?;
        let leaving = BTreeSet::from([plan.file.as_str()]);
        let cold = archive_dir(hot);
        attachments::prune_unreferenced_from_store(
            hot,
            &cold,
            &events,
            &plan.attachments,
            &leaving,
        )?;
        attachments::prune_unreferenced_from_store(
            &cold,
            hot,
            &events,
            &plan.attachments,
            &leaving,
        )?;
    }
    Ok(())
}

/// What a redaction writes: replacement pairs, or a whole new body.
pub(super) enum Rewrite {
    Replace(Vec<(String, String)>),
    Body(String),
}

pub(super) fn redact(
    ctx: &Ctx,
    file: &str,
    rewrite: Rewrite,
    reason: &str,
    dry_run: bool,
) -> Result<i32> {
    if reason.trim().is_empty() {
        bail!("--reason must not be empty");
    }
    let (topic, _) = check_artifact_name(ctx, file)?;
    let hot = resolve_dir(&ctx.cwd)?;
    let _transition = (!dry_run)
        .then(|| lock_journal_transition(&hot))
        .transpose()?;
    let events = read_events(&hot)?;
    if let Some(tombstone) = relocation(&events, file) {
        bail!(
            "{file} was relocated to {}; nothing in this journal holds its body",
            tombstone.storage_destination.as_deref().unwrap_or_default()
        );
    }
    ensure_storage_settled(&hot, &events, file)?;
    if transition_body_path(&hot, file).exists() {
        bail!(
            "{file} has an unfinished transition whose prepared copy would keep the old text; finish the transition first"
        );
    }
    let Some(path) = artifact_body_path(&hot, file) else {
        return Err(missing_write_target(&hot, file));
    };
    let old = read_to_string_nofollow(&path)?;
    let own: Vec<JournalEvent> = events
        .iter()
        .filter(|event| event.file.as_deref() == Some(file))
        .cloned()
        .collect();
    let new = match rewrite {
        Rewrite::Body(body) => body,
        Rewrite::Replace(pairs) => {
            let mut body = old.clone();
            for (index, (from, to)) in pairs.iter().enumerate() {
                if from.is_empty() || !body.contains(from.as_str()) {
                    bail!("replacement {} matches nothing in {file}", index + 1);
                }
                body = body.replace(from.as_str(), to);
            }
            body
        }
    };
    if new == old {
        bail!("the rewrite leaves {file} unchanged");
    }
    let redaction = redaction_of(file, &old, &new, &own)?;
    let mut event = JournalEvent::base(ctx, Utc::now(), &topic, "redacted");
    event.file = Some(file.to_string());
    event.note = Some(reason.trim().to_string());
    event.redaction = Some(redaction.clone());
    let mut after_events = own.clone();
    after_events.push(event.clone());
    let before_ids: Vec<String> = crate::journal_exchange::sections(&old, &own)?
        .into_iter()
        .map(|section| section.id)
        .collect();
    let after_ids: Vec<String> = crate::journal_exchange::sections(&new, &after_events)
        .with_context(|| format!("the rewrite breaks an appended entry of {file}"))?
        .into_iter()
        .map(|section| section.id)
        .collect();
    if before_ids != after_ids {
        bail!("the rewrite changes which entries {file} holds");
    }
    let changed: Vec<&str> = redaction
        .sections
        .iter()
        .map(|section| section.id.as_str())
        .collect();
    if dry_run {
        println!(
            "would redact: {file} ({} -> {}); sections: {}",
            redaction.before,
            redaction.after,
            changed.join(", ")
        );
        println!("dry run: nothing written");
        return Ok(0);
    }
    // A rerun of an interrupted redaction finds its event already recorded.
    let recorded = own
        .iter()
        .rev()
        .find_map(JournalEvent::redaction)
        .is_some_and(|last| last.before == redaction.before && last.after == redaction.after);
    if recorded {
        replace_body(&path, &new)?;
    } else {
        let cold = path == archive_dir(&hot).join(file);
        commit_body_and_event_in(
            ctx,
            &hot,
            file,
            Some(redaction.before.clone()),
            new,
            &event,
            &[],
            cold,
        )?;
    }
    println!(
        "redacted: {file} ({} -> {}); sections: {}",
        redaction.before,
        redaction.after,
        changed.join(", ")
    );
    Ok(0)
}

/// The before and after digests of `old` and `new` and of each section the
/// rewrite changed. Sections are found in `new` by the heading lines of the
/// appended entries `old` holds, in order; a rewrite that loses or reorders
/// one refuses.
pub(super) fn redaction_of(
    file: &str,
    old: &str,
    new: &str,
    events: &[JournalEvent],
) -> Result<crate::journal_exchange::Redaction> {
    use crate::journal_exchange::body_digest as digest;
    let first_line = |text: &str| text.lines().next().map(str::to_string);
    if first_line(old).is_some_and(|line| line.starts_with("supersedes: "))
        && first_line(old) != first_line(new)
    {
        bail!("the rewrite changes the `supersedes:` line of {file}");
    }
    let sections = crate::journal_exchange::sections(old, events)?;
    let mut bounds = vec![0usize];
    let mut cursor = 0usize;
    for section in sections.iter().skip(1) {
        let heading = old[section.start..section.end]
            .trim_start_matches('\n')
            .lines()
            .next()
            .unwrap_or_default();
        let needle = format!("\n{heading}\n");
        let found = new[cursor..]
            .find(&needle)
            .or_else(|| {
                let tail = format!("\n{heading}");
                new[cursor..]
                    .ends_with(&tail)
                    .then(|| new.len() - cursor - tail.len())
            })
            .with_context(|| {
                format!(
                    "the rewrite changes, removes, or reorders the heading of entry {} in {file}",
                    section.id
                )
            })?;
        let start = cursor + found;
        bounds.push(start);
        cursor = start + 1;
    }
    let mut changed = Vec::new();
    for (index, section) in sections.iter().enumerate() {
        let new_start = bounds[index];
        let new_end = bounds.get(index + 1).copied().unwrap_or(new.len());
        let before = &old[section.start..section.end];
        let after = &new[new_start..new_end];
        if before != after {
            changed.push(crate::journal_exchange::RedactedSection {
                id: section.id.clone(),
                before: digest(before),
                after: digest(after),
            });
        }
    }
    Ok(crate::journal_exchange::Redaction {
        before: digest(old),
        after: digest(new),
        sections: changed,
    })
}

/// Replace a body file atomically, keeping its permissions.
pub(super) fn replace_body(path: &Path, body: &str) -> Result<()> {
    publish_exchange_file(path, body.as_bytes())
}

pub(super) fn timestamp_older_than(timestamp: &str, days: u64) -> bool {
    let Some(parsed) = parse_artifact_timestamp(timestamp) else {
        return false;
    };
    let Ok(days) = i64::try_from(days) else {
        return false;
    };
    parsed < Utc::now() - chrono::Duration::days(days)
}

pub(super) fn storage_intent(
    ctx: &Ctx,
    topic: &str,
    operation: &str,
    source: &Path,
    destination: &Path,
    digest: &str,
) -> JournalEvent {
    let mut event = JournalEvent::base(ctx, Utc::now(), topic, "storage-intent");
    event.file = source
        .file_name()
        .map(|name| name.to_string_lossy().to_string());
    event.storage_operation = Some(operation.to_string());
    event.storage_id = Some(format!("storage-{}", ulid::Ulid::new()));
    event.storage_source = Some(source.display().to_string());
    event.storage_destination = Some(destination.display().to_string());
    event.storage_digest = Some(digest.to_string());
    event
}

pub(super) fn storage_completed(ctx: &Ctx, topic: &str, intent: &JournalEvent) -> JournalEvent {
    let mut event = JournalEvent::base(ctx, Utc::now(), topic, "storage-completed");
    event.file = intent.file.clone();
    event.storage_id = intent.storage_id.clone();
    event.storage_claims = intent.storage_claims.clone();
    event.storage_resolution = intent.storage_resolution.clone();
    event.storage_operation = intent.storage_operation.clone();
    event.storage_source = intent.storage_source.clone();
    event.storage_destination = intent.storage_destination.clone();
    event.storage_digest = intent.storage_digest.clone();
    event.outcome = intent.outcome.clone();
    event.note = intent.note.clone();
    event
}

pub(super) fn storage_is_complete(events: &[JournalEvent], intent: &JournalEvent) -> bool {
    let mut reached = false;
    events.iter().any(|done| {
        if std::ptr::eq(done, intent) {
            reached = true;
        }
        reached
            && done.event == "storage-completed"
            && done.storage_id == intent.storage_id
            && done.file == intent.file
            && done.storage_operation == intent.storage_operation
            && done.storage_source == intent.storage_source
            && done.storage_destination == intent.storage_destination
            && done.storage_digest == intent.storage_digest
    })
}

pub(super) fn pending_storage<'a>(
    events: &'a [JournalEvent],
    filename: &str,
) -> Option<&'a JournalEvent> {
    if relocation(events, filename).is_some() {
        return None;
    }
    events.iter().rev().find(|e| {
        e.event == "storage-intent"
            && e.file.as_deref() == Some(filename)
            && !storage_is_complete(events, e)
    })
}

/// Each artifact's events in log order: those naming it as their file or as
/// the artifact they supersede.
pub(super) struct FileIndex {
    pub(super) by_file: HashMap<String, Vec<JournalEvent>>,
}

impl FileIndex {
    pub(super) fn new(events: &[JournalEvent]) -> Self {
        let mut by_file: HashMap<String, Vec<JournalEvent>> = HashMap::new();
        for event in events {
            let file = event.file.as_deref();
            for named in [
                file,
                event
                    .supersedes
                    .as_deref()
                    .filter(|source| Some(*source) != file),
            ]
            .into_iter()
            .flatten()
            {
                by_file
                    .entry(named.to_string())
                    .or_default()
                    .push(event.clone());
            }
        }
        Self { by_file }
    }

    pub(super) fn of(&self, file: &str) -> &[JournalEvent] {
        self.by_file.get(file).map_or(&[], Vec::as_slice)
    }
}

/// The tombstone of an artifact relocated out of this journal.
pub(crate) fn relocation<'a>(events: &'a [JournalEvent], file: &str) -> Option<&'a JournalEvent> {
    events
        .iter()
        .rev()
        .find(|event| event.event == "relocated" && event.file.as_deref() == Some(file))
}

pub(crate) fn ensure_storage_settled(
    hot: &Path,
    events: &[JournalEvent],
    file: &str,
) -> Result<()> {
    if pending_storage(events, file).is_some() {
        bail!("pending storage operation for {file}; retry its archive/unarchive command first");
    }
    if hot.join(file).try_exists()? && archive_dir(hot).join(file).try_exists()? {
        bail!("conflicting hot and cold bodies for {file}");
    }
    Ok(())
}

pub(super) fn open_read_nofollow(path: &Path) -> std::io::Result<File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    Ok(file)
}

pub(super) fn read_bytes_nofollow(path: &Path) -> Result<Vec<u8>> {
    use std::io::Read;
    let mut file = open_read_nofollow(path).map_err(|error| {
        #[cfg(unix)]
        if error.raw_os_error() == Some(libc::ELOOP) {
            return anyhow::anyhow!(
                "{} is a symbolic link; refusing to follow it",
                path.display()
            );
        }
        anyhow::Error::new(error).context(format!("cannot read {}", path.display()))
    })?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .with_context(|| format!("cannot read {}", path.display()))?;
    Ok(bytes)
}

pub(super) fn read_to_string_nofollow(path: &Path) -> Result<String> {
    let bytes = read_bytes_nofollow(path)?;
    String::from_utf8(bytes).with_context(|| format!("cannot read {}", path.display()))
}

pub(super) fn body_digest(path: &Path) -> Result<String> {
    let bytes = read_bytes_nofollow(path)?;
    Ok(format!("sha256:{}", hex::encode(Sha256::digest(&bytes))))
}

/// Digest an already-open regular file handle without re-resolving any path.
pub(crate) fn body_digest_file(mut file: std::fs::File) -> Result<String> {
    use std::io::Read;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        bail!("artifact is not a regular file");
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(format!("sha256:{}", hex::encode(Sha256::digest(&bytes))))
}

/// Open a bare journal artifact body from `hot` or its sibling cold archive
/// without following symlinks in either directory name or the filename.
pub(crate) fn open_artifact_body_nofollow(
    hot: &Path,
    filename: &str,
) -> Result<Option<std::fs::File>> {
    if series::bare_artifact_kind(filename).is_none() {
        return Ok(None);
    }
    let parent_path = hot
        .parent()
        .with_context(|| format!("journal directory {} has no parent", hot.display()))?;
    let hot_name = hot
        .file_name()
        .and_then(|name| name.to_str())
        .with_context(|| format!("journal directory {} has no valid name", hot.display()))?;
    let cold_name = format!("{hot_name}-archive");
    let parent = crate::custody::anchored::Dir::open_root(parent_path)
        .with_context(|| format!("cannot open journal root {}", parent_path.display()))?;
    for dir_name in [hot_name, cold_name.as_str()] {
        let Some(dir) = parent.descend(dir_name, None)? else {
            continue;
        };
        match dir.open_entry(filename) {
            Ok(file) => {
                if !file.metadata()?.is_file() {
                    bail!("artifact {filename} is not a regular file");
                }
                return Ok(Some(file));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) if crate::custody::anchored::Dir::refused_link(&error) => {
                bail!("artifact {filename} is a symlink; refusing to follow it");
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("cannot open artifact {filename} in {dir_name}"));
            }
        }
    }
    Ok(None)
}

/// Validate a bare artifact filename of `expected_kind` inside `hot` or its
/// sibling archive without following symlinks, and digest the open handle.
pub(crate) fn artifact_body_digest_nofollow(
    hot: &Path,
    filename: &str,
    expected_kind: &str,
    flag: &str,
) -> Result<String> {
    let Some(actual) = series::bare_artifact_kind(filename) else {
        bail!(
            "{flag} takes a bare {expected_kind} filename (<timestamp>-<topic>-{expected_kind}.md), not a path"
        );
    };
    if actual != expected_kind {
        bail!("{flag} takes a {expected_kind} artifact; {filename} is a {actual}");
    }
    let Some(file) = open_artifact_body_nofollow(hot, filename)? else {
        bail!(
            "no {expected_kind} {filename} as a regular file in {} or its cold archive",
            hot.display()
        );
    };
    body_digest_file(file)
}

pub(super) fn same_storage_body(source: &Path, destination: &Path) -> Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let a = std::fs::symlink_metadata(source)?;
        let b = std::fs::symlink_metadata(destination)?;
        Ok(a.is_file() && b.is_file() && a.dev() == b.dev() && a.ino() == b.ino())
    }
    #[cfg(not(unix))]
    {
        let _ = (source, destination);
        Ok(false)
    }
}

/// Refuse a storage move of a file that neither store of the journal at `hot`
/// holds and no pending move names, naming each other known journal that
/// holds it.
pub(super) fn require_stored(hot: &Path, events: &[JournalEvent], filename: &str) -> Result<()> {
    if artifact_body_path(hot, filename).is_none() && pending_storage(events, filename).is_none() {
        return Err(missing_write_target(hot, filename));
    }
    Ok(())
}

/// A hard link claims the destination exclusively before unlinking the source.
/// An interrupted link/unlink pair retains the same inode at both paths.
pub(super) fn move_artifact(
    ctx: &Ctx,
    hot: &Path,
    events: &[JournalEvent],
    filename: &str,
    operation: &str,
    outcome: Option<&str>,
    note: Option<&str>,
) -> Result<()> {
    let (topic, _) = check_artifact_name(ctx, filename)?;
    let cold = archive_dir(hot);
    let (source, destination) = if operation == "archive" {
        (hot.join(filename), cold.join(filename))
    } else {
        (cold.join(filename), hot.join(filename))
    };
    let pending = pending_storage(events, filename);
    let intent = if let Some(intent) = pending {
        if intent.storage_operation.as_deref() != Some(operation)
            || intent.storage_source.as_deref() != source.to_str()
            || intent.storage_destination.as_deref() != destination.to_str()
            || intent.outcome.as_deref() != outcome
        {
            bail!(
                "different storage operation pending for {filename}; retry the recorded operation"
            );
        }
        intent.clone()
    } else {
        if !source.try_exists()? {
            if destination.try_exists()?
                && events
                    .iter()
                    .rev()
                    .find(|e| e.file.as_deref() == Some(filename) && e.event == "storage-completed")
                    .is_some_and(|e| {
                        e.storage_operation.as_deref() == Some(operation)
                            && e.outcome.as_deref() == outcome
                    })
            {
                return Ok(());
            }
            bail!("no such artifact in source store: {}", source.display());
        }
        if destination.try_exists()? {
            bail!(
                "storage destination already exists: {}",
                destination.display()
            );
        }
        let mut intent = storage_intent(
            ctx,
            &topic,
            operation,
            &source,
            &destination,
            &body_digest(&source)?,
        );
        intent.outcome = outcome.map(str::to_string);
        intent.note = note.map(str::to_string);
        intent.storage_claims = open_artifact_claims(events, filename)
            .iter()
            .map(|claim| claim.state.claim_id.clone())
            .collect();
        intent.storage_resolution = artifact_resolution(events, filename).0;
        append_event(ctx, hot, &intent)?;
        intent
    };
    let source_exists = source.try_exists()?;
    let destination_exists = destination.try_exists()?;
    if !source_exists && !destination_exists {
        bail!("both storage paths missing for {filename}");
    }
    for path in [&source, &destination] {
        if path.try_exists()?
            && Some(body_digest(path)?).as_deref() != intent.storage_digest.as_deref()
        {
            bail!("storage digest mismatch for {}", path.display());
        }
    }
    if source_exists && destination_exists && !same_storage_body(&source, &destination)? {
        bail!("conflicting storage bodies for {filename}");
    }
    let (source_store, dest_store) = if operation == "archive" {
        (hot, cold.as_path())
    } else {
        (cold.as_path(), hot)
    };
    let body_path = if source_exists { &source } else { &destination };
    let body_text = std::fs::read_to_string(body_path).unwrap_or_default();
    let copied_attachments =
        attachments::copy_for_artifact(source_store, dest_store, &body_text, events, filename)?;
    if source_exists {
        if !destination_exists {
            std::fs::create_dir_all(destination.parent().context("destination has no parent")?)?;
            std::fs::hard_link(&source, &destination)
                .with_context(|| format!("cannot claim destination {}", destination.display()))?;
        }
        std::fs::remove_file(&source)?;
    }
    let leaving = BTreeSet::from([filename]);
    attachments::prune_unreferenced_from_store(
        source_store,
        dest_store,
        events,
        &copied_attachments,
        &leaving,
    )?;
    append_event(ctx, hot, &storage_completed(ctx, &topic, &intent))?;
    Ok(())
}

pub(super) fn archive_one(
    ctx: &Ctx,
    hot: &Path,
    filename: &str,
    note: Option<&str>,
    acknowledge_claim: &[String],
    unresolved: bool,
) -> Result<()> {
    let (_, kind) = check_artifact_name(ctx, filename)?;
    if unresolved && kind != "discussion" {
        bail!("--unresolved is valid only for discussion artifacts");
    }
    let events = read_events(hot)?;
    if pending_storage(&events, filename).is_none() {
        pins::refuse_pinned_move(&events, filename, "archive")?;
    }
    archive_stored(ctx, hot, filename, note, acknowledge_claim, unresolved)
}

/// Move one artifact to the cold archive. `unresolved` shelves an unconsumed
/// artifact of any actionable kind; `archive_one` narrows that to discussions,
/// and a registration's retirement uses it for every kind it shelves.
pub(super) fn archive_stored(
    ctx: &Ctx,
    hot: &Path,
    filename: &str,
    note: Option<&str>,
    acknowledge_claim: &[String],
    unresolved: bool,
) -> Result<()> {
    let (topic, kind) = check_artifact_name(ctx, filename)?;
    let events = read_events(hot)?;
    require_stored(hot, &events, filename)?;
    let consumed = is_consumed(&events, filename);
    if unresolved {
        if note.is_none_or(|v| v.trim().is_empty()) {
            bail!("archive --unresolved requires a nonempty --note");
        }
        if consumed {
            bail!("{filename} is already consumed");
        }
    } else if (is_actionable_kind(&kind) || kind == "memory") && !consumed {
        bail!("{filename} is actionable and must be consumed before it can be archived");
    }
    ensure_claims_acknowledged(&events, filename, acknowledge_claim, "archive")?;
    if unresolved
        && !hot.join(filename).try_exists()?
        && pending_storage(&events, filename).is_none()
    {
        body_digest(&archive_dir(hot).join(filename))?;
        let mut event = JournalEvent::base(ctx, Utc::now(), &topic, "archived");
        event.file = Some(filename.to_string());
        event.outcome = Some("unresolved".to_string());
        event.note = note.map(str::to_string);
        append_event(ctx, hot, &event)?;
        return Ok(());
    }
    move_artifact(
        ctx,
        hot,
        &events,
        filename,
        "archive",
        unresolved.then_some("unresolved"),
        note,
    )?;
    let mut message = format!("archived {filename}");
    if let Some(note) = note {
        message.push_str(&format!(": {note}"));
    }
    append_journal(hot, ctx, Utc::now(), &topic, &message, None)
}
