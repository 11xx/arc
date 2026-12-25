use super::*;

/// Add a position to a live artifact and emit a typed `position` event.
/// The Markdown block and the event are the two halves of the design: the
/// block is for people and structural stance parsing; the event supplies the
/// stable position ID, activity time, identity, and reply edge. Advisory and
/// fail-open like every journal write — the block is appended even if the
/// identity is only partially known, and the file stays hand-writable.
#[allow(clippy::too_many_arguments)]
pub(super) fn position(
    ctx: &Ctx,
    filename: &str,
    reference: Option<&str>,
    body_file: Option<&str>,
    stance: Option<PositionStance>,
    accepts: Option<&str>,
    question: Option<&str>,
    option: Option<&str>,
    archived: bool,
    attach: &[PathBuf],
) -> Result<i32> {
    // A branch needs both halves: which question, and which of its answers.
    // Refusing here keeps a half-declared branch out of the log, where it
    // would render as a position arguing under nothing.
    let branch = match (question, option) {
        (Some(question), Some(option)) => Some((question.to_string(), option.to_string())),
        (None, None) => None,
        (Some(_), None) => bail!("--question needs --option: name the branch this position argues"),
        (None, Some(_)) => {
            bail!("--option needs --question: name the question the branch belongs to")
        }
    };
    if let Some(target_id) = accepts {
        if !valid_position_id(target_id) {
            bail!("{target_id:?} is not a valid position ID (expected `pos-<id>`)");
        }
        match stance {
            Some(PositionStance::Amend) => {
                bail!(
                    "cannot combine --accepts with --stance amend; conditional acceptance is an \
                     amendment (`--stance amend --ref {target_id}`) without --accepts"
                );
            }
            Some(PositionStance::Against) => {
                bail!(
                    "cannot combine --accepts with --stance against; accepting {target_id} \
                     contradicts arguing against it"
                );
            }
            Some(PositionStance::For) | None => {}
        }
    }
    // Refuse a malformed name or a branch on a non-discussion before the body
    // is read: with `--body-file -` the read waits on stdin, and a caller who
    // mistyped the filename would wait with it rather than being told.
    let (_, kind) = check_artifact_name(ctx, filename)?;
    if branch.is_some() && kind != JournalKind::Discussion.as_str() {
        bail!("{filename} is a {kind}, not a discussion");
    }
    open_position_target(ctx, filename, archived)?;
    let dir_preview = resolve_dir(&ctx.cwd)?;
    let scanner = privacy_scanner_for_journal(ctx, &dir_preview);
    let loaded_attachments = attachments::load_sources(attach, &scanner)?;
    // Body reads hold no transition lock; the target is checked again under it.
    let body = match body_file {
        Some(source) => read_body_verbatim(source)?,
        None => String::new(),
    };
    if let Some(requested) = stance {
        if let Some(body_stance) = opening_position_stance(&body) {
            let body_label = if body_stance.is_empty() {
                "<empty>"
            } else {
                body_stance.as_str()
            };
            if body_stance == requested.as_str() {
                bail!(
                    "body already opens with stance {body_label}; --stance {} would emit a duplicate stance line",
                    requested.as_str()
                );
            }
            bail!(
                "body opens with stance {body_label}, but --stance {} requests a different stance",
                requested.as_str()
            );
        }
    }
    if let Some(target_id) = accepts {
        if let Some(body_stance) = opening_position_stance(&body) {
            if body_stance == PositionStance::Amend.as_str() {
                bail!(
                    "cannot combine --accepts with opening `Position: amend`; conditional \
                     acceptance is an amendment (`--stance amend --ref {target_id}`) without --accepts"
                );
            }
            if body_stance == PositionStance::Against.as_str() {
                bail!(
                    "cannot combine --accepts with opening `Position: against`; accepting \
                     {target_id} contradicts arguing against it"
                );
            }
        }
    }

    // Positions ride an open discussion in the hot directory; a cold archived
    // artifact is a closed record, not an append target.
    let dir = resolve_dir(&ctx.cwd)?;
    let _transition = lock_journal_transition(&dir)?;
    let (dir, path, topic, _kind, storage) = open_position_target(ctx, filename, archived)?;
    let existing = read_events(&dir)?;
    let artifact_text = read_to_string_nofollow(&path)?;
    let resolved = resolve_artifact_entries(&dir, &existing, filename, Some(&artifact_text));
    let amendments = resolved.effective_amendments(&existing, filename);
    // A branch naming a question that was never posed, or an option it never
    // offered, is an orphan: it renders under nothing and silently drops out of
    // every branch count. Refuse it rather than record it.
    if let Some((question, option)) = &branch {
        let (_, unrecorded_answers) =
            unrecorded_question_blocks(&artifact_text, &existing, filename);
        if unrecorded_answers.iter().any(|id| id == question) {
            bail!(
                "{question} has a visible answer block with no typed event; repair the journal before extending its branches"
            );
        }
        let Some(posed) = existing.iter().find(|event| {
            event.known()
                && event.event == "question"
                && event.file.as_deref() == Some(filename)
                && event.question_id.as_deref() == Some(question.as_str())
        }) else {
            bail!("no question {question} on {filename}");
        };
        let offered = posed.options.clone().unwrap_or_default();
        if !offered.iter().any(|value| value == option) {
            bail!(
                "{option:?} is not one of the options {question} offered ({})",
                offered.join(", ")
            );
        }
        if amendments.answer_stands(question)
            && existing.iter().any(|event| {
                event.event == "answer"
                    && event.file.as_deref() == Some(filename)
                    && event.question_id.as_deref() == Some(question.as_str())
            })
        {
            bail!("{question} is already answered; its branches are closed");
        }
    }

    let now = Utc::now();
    let prospective = JournalEvent::base(ctx, now, &topic, "position");
    let caller_party = position_party(&prospective, &amendments);
    let effective_new_stance = stance
        .map(|s| s.as_str().to_string())
        .or_else(|| opening_position_stance(&body));

    // Refuse contradictory amendment of a position the same participant already
    // holds a standing exact acceptance of.
    if effective_new_stance.as_deref() == Some(PositionStance::Amend.as_str()) {
        if let (Some(ref_id), Some(party)) = (
            reference.filter(|r| valid_position_id(r)),
            caller_party.as_deref(),
        ) {
            if let Some(target_event) = resolved.position_event(ref_id) {
                let target_rev = resolved.position_block_body(ref_id).and_then(|block_body| {
                    position_revision(target_event, block_body, &amendments, &existing, filename)
                        .ok()
                });
                if let Some(current_rev) = target_rev {
                    let already_accepted = resolved
                        .position_events_indexed()
                        .into_iter()
                        .map(|(_, event)| event)
                        .any(|event| {
                            !amendments.position_retracted(event)
                                && event.accepts.as_deref() == Some(ref_id)
                                && event.accepts_revision.as_deref() == Some(current_rev.as_str())
                                && position_party(event, &amendments).as_deref() == Some(party)
                        });
                    if already_accepted {
                        bail!(
                            "{party} already holds a standing acceptance of {ref_id}; retract that \
                             acceptance before amending {ref_id}"
                        );
                    }
                }
            }
        }
    }

    let accepts_revision = if let Some(target_id) = accepts {
        let Some(party) = caller_party.as_deref() else {
            bail!(
                "--accepts requires an established participant identity \
                 (--actor, --model, --on-behalf-of, or harness/session)"
            );
        };
        let Some(target_event) = resolved.position_event(target_id) else {
            if let Some(foreign) = existing.iter().find(|event| {
                event.known()
                    && event.event == "position"
                    && event.file.as_deref() != Some(filename)
                    && event.position_id.as_deref() == Some(target_id)
            }) {
                let other_file = foreign.file.as_deref().unwrap_or("<unknown>");
                bail!(
                    "{target_id} belongs to {other_file}, not {filename}; cannot accept a \
                     position from another discussion"
                );
            }
            bail!("no recorded position {target_id} on {filename}");
        };
        if amendments.is_retracted(target_id) {
            bail!("position {target_id} on {filename} was retracted and cannot be accepted");
        }
        if let Some(orig) = target_event.accepts.as_deref() {
            bail!("position {target_id} is itself an acceptance of {orig}; accept {orig} directly");
        }
        if let Some((q, opt)) = &branch {
            if target_event.question_id.as_deref() == Some(q.as_str())
                && amendments.position_branch(target_event).as_deref() != Some(opt.as_str())
            {
                bail!(
                    "cannot accept {target_id} under {q}={opt}; {target_id} argues a different branch"
                );
            }
        }
        if let Some(ref_val) = reference.filter(|r| valid_position_id(r) && *r != target_id) {
            if !resolved.has_position(ref_val) {
                if let Some(foreign) = existing.iter().find(|event| {
                    event.known()
                        && event.event == "position"
                        && event.file.as_deref() != Some(filename)
                        && event.position_id.as_deref() == Some(ref_val)
                }) {
                    let other_file = foreign.file.as_deref().unwrap_or("<unknown>");
                    bail!("{ref_val} belongs to {other_file}, not {filename}");
                }
                bail!("no recorded position {ref_val} on {filename}");
            }
        }
        let target_party = position_party(target_event, &amendments);
        if target_party.as_deref() == Some(party) {
            bail!("cannot accept your own position {target_id} ({party})");
        }
        let Some(target_block_body) = resolved.position_block_body(target_id) else {
            bail!(
                "position {target_id} on {filename} has no matching body block; cannot bind \
                 acceptance to an exact revision"
            );
        };
        let target_rev = position_revision(
            target_event,
            target_block_body,
            &amendments,
            &existing,
            filename,
        )?;
        let duplicate = resolved
            .position_events_indexed()
            .into_iter()
            .map(|(_, event)| event)
            .any(|event| {
                !amendments.position_retracted(event)
                    && event.accepts.as_deref() == Some(target_id)
                    && event.accepts_revision.as_deref() == Some(target_rev.as_str())
                    && position_party(event, &amendments).as_deref() == Some(party)
            });
        if duplicate {
            bail!("{party} already accepted {target_id} at its current revision ({target_rev})");
        }
        Some(target_rev)
    } else {
        None
    };

    let ts = now.to_rfc3339_opts(SecondsFormat::Secs, true);
    let position_id = format!("pos-{}", ulid::Ulid::new().to_string().to_ascii_lowercase());
    // The heading is tool-computed so the position timestamp is never authored
    // by hand. The model, when known, is the primary attribution — the whole
    // reason positions carry `### Position <id> (<model> via <harness>, <ts>)`.
    // When no model was established, keep the proven actor or harness/session
    // and any bounded unavailable cause visible rather than emitting a bare
    // timestamp.
    let under = match &branch {
        Some((question, option)) => format!(" under {question}={option}"),
        None => String::new(),
    };
    let accepts_suffix = match accepts {
        Some(target_id) => format!(" accepts {target_id}"),
        None => String::new(),
    };
    let local_roots = [dir.clone(), archive_dir(&dir)];
    let heading = format!(
        "### Position {position_id} ({}){under}{accepts_suffix}{}",
        heading_stamp(
            Some(position_heading_who(&prospective, ctx, &local_roots)),
            &ts,
        ),
        if archived { " [archived]" } else { "" }
    );
    let body = attachments::append_markdown_references(&body, &loaded_attachments);
    let position_body = match (stance, accepts) {
        (Some(stance), _) if body.trim().is_empty() => format!("Position: {}", stance.as_str()),
        (Some(stance), _) => format!("Position: {}\n{body}", stance.as_str()),
        (None, Some(target_id)) if body.trim().is_empty() => format!("Accepts: {target_id}"),
        (None, _) => body,
    };
    let block = format!("\n{heading}\n\n{}\n", position_body.trim_end_matches('\n'));
    let basis = crate::journal_exchange::body_digest(&artifact_text);
    let mut contents = String::with_capacity(artifact_text.len() + block.len());
    contents.push_str(&artifact_text);
    contents.push_str(&block);

    let mut event = prospective;
    event.file = Some(filename.to_string());
    event.position_id = Some(position_id);
    event.reference = reference
        .map(str::to_string)
        .or_else(|| accepts.map(str::to_string));
    event.stance = stance.map(|stance| stance.as_str().to_string());
    event.accepts = accepts.map(str::to_string);
    event.accepts_revision = accepts_revision;
    event.storage_at_write = Some(storage.to_string());
    event.attachments = loaded_attachments
        .iter()
        .map(attachments::ValidatedAttachment::reference)
        .collect();
    if let Some((question, option)) = branch {
        event.question_id = Some(question);
        event.option = Some(option);
    }
    commit_body_and_event_in(
        ctx,
        &dir,
        filename,
        Some(basis),
        contents,
        &event,
        &loaded_attachments,
        archived,
    )?;
    for att in &loaded_attachments {
        eprintln!(
            "attached: {} ({}, {} bytes)",
            att.id.rel_path(),
            att.id.format.media_type(),
            att.bytes.len()
        );
    }
    println!("{}", path.display());
    Ok(0)
}

/// The canonical payload excludes the generated heading, target, source
/// metadata and writer. Final line feeds are normalized by block_bytes.
pub(super) fn evidence_payload_digest(
    title: Option<&str>,
    body: &str,
    attachments: &[attachments::AttachmentRef],
) -> Result<String> {
    let payload = serde_json::to_string(&(title, body.trim_end_matches('\n'), attachments))?;
    Ok(crate::journal_exchange::body_digest(&payload))
}

/// Only a keyed receipt reserves an exclusive binding on exchange. Historical
/// associations without a payload remain readable even when they overlap.
pub(super) fn check_evidence_keys<'a>(
    events: impl IntoIterator<Item = &'a JournalEvent>,
) -> Result<()> {
    let mut keys = HashMap::new();
    let mut ids = HashMap::new();
    for event in events {
        let keyed = event.evidence_payload_digest.is_some();
        if let Some(id) = &event.evidence_id {
            if let Some(previous) = ids.insert(id, keyed) {
                if previous || keyed {
                    bail!("ambiguous evidence receipt {id}");
                }
            }
        }
        if let (Some(source), Some(key)) = (&event.source, &event.item_key) {
            if let Some(previous) = keys.insert((source.origin(), key), event) {
                if keyed || previous.evidence_payload_digest.is_some() {
                    bail!(
                        "conflicting source item {key:?} on {} and {}",
                        item_label(previous),
                        item_label(event)
                    );
                }
            }
        }
    }
    Ok(())
}

/// A receipt must still identify one published block. Exchange section
/// validation also accounts for a recorded redaction of that block.
pub(super) fn check_evidence_blocks(body: &str, events: &[JournalEvent], file: &str) -> Result<()> {
    check_evidence_blocks_in(None, body, events, file)
}

pub(super) fn check_evidence_blocks_in(
    dir: Option<&Path>,
    body: &str,
    events: &[JournalEvent],
    file: &str,
) -> Result<()> {
    if !events
        .iter()
        .any(|e| e.file.as_deref() == Some(file) && e.evidence_payload_digest.is_some())
    {
        return Ok(());
    }
    if let Some(dir) = dir {
        let resolved = resolve_artifact_entries(dir, events, file, Some(body));
        return check_evidence_blocks_with_resolved(body, events, file, &resolved);
    }
    let own: Vec<_> = events
        .iter()
        .filter(|e| e.file.as_deref() == Some(file))
        .cloned()
        .collect();
    for block in artifact_entry_blocks(body, &own, file) {
        if block.kind == "evidence"
            && !block.id.as_ref().is_some_and(|id| {
                own.iter().any(|event| {
                    event.event == "evidence" && event.evidence_id.as_ref() == Some(id)
                })
            })
        {
            bail!("cannot verify evidence on {file}: unrecorded evidence block; run `arc journal doctor`");
        }
    }
    crate::journal_exchange::sections(body, &own)
        .with_context(|| format!("cannot verify evidence on {file}"))?;
    Ok(())
}

pub(super) fn check_evidence_blocks_with_resolved(
    body: &str,
    events: &[JournalEvent],
    file: &str,
    resolved: &ResolvedArtifactEntries<'_>,
) -> Result<()> {
    if !events
        .iter()
        .any(|e| e.file.as_deref() == Some(file) && e.evidence_payload_digest.is_some())
    {
        return Ok(());
    }
    for entry in &resolved.blocks {
        if entry.block.kind == "evidence" && entry.event.is_none() {
            bail!("cannot verify evidence on {file}: unrecorded evidence block; run `arc journal doctor`");
        }
    }
    let own: Vec<_> = events
        .iter()
        .filter(|e| e.file.as_deref() == Some(file))
        .cloned()
        .collect();
    crate::journal_exchange::sections(body, &own)
        .with_context(|| format!("cannot verify evidence on {file}"))?;
    Ok(())
}

/// Append evidence to a live artifact of any kind and emit a typed `evidence`
/// event. The block adds to what an item says without replacing it, which is
/// what makes it the way to extend a live todo, feature request, or plan
/// rather than filing a successor. It carries no stance and no reply edge, so
/// it never enters a stance tally; the event supplies the stable id, the
/// activity time, and the writer.
pub(super) fn evidence(
    ctx: &Ctx,
    (mut relation, submission): (Option<relations::Link>, Option<deployment::Submission>),
    declared: &SourceArgs,
    filename: &str,
    body_file: Option<&str>,
    title: Option<&str>,
    attach: &[PathBuf],
) -> Result<i32> {
    let (source, item_key) = declared_source(declared)?;
    let title = title.map(block_title).transpose()?;
    check_artifact_name(ctx, filename)?;
    let dir = resolve_dir(&ctx.cwd)?;
    let key = source.as_ref().zip(item_key.as_deref());
    // Recover a prepared append before looking up the original target. A
    // filing without a payload answers even when stdin is unavailable.
    if let Some((origin, key)) = key {
        let _transition = lock_journal_transition(&dir)?;
        let events = read_events_strict_in(&dir)?.unwrap_or_default();
        if let Some(existing) = recorded_item(&events, origin, key) {
            if existing.evidence_payload_digest.is_none() {
                check_evidence_keys(&events)?;
                println!("{}", existing_item(&events, existing));
                return Ok(0);
            }
        } else {
            open_artifact(ctx, filename)?;
        }
    } else {
        open_artifact(ctx, filename)?;
    }
    let scanner = privacy_scanner_for_journal(ctx, &dir);
    let mut loaded_attachments = attachments::load_sources(attach, &scanner)?;
    if key.is_some() {
        // A retry may read the same image from a different host or filename.
        // Only generated labels are positional. Authored Markdown stays verbatim.
        for (index, image) in loaded_attachments.iter_mut().enumerate() {
            image.alt = format!("Attached image {}", index + 1);
        }
    }
    let attachments: Vec<_> = loaded_attachments
        .iter()
        .map(attachments::ValidatedAttachment::reference)
        .collect();
    let raw_body = match body_file {
        Some(source) => read_body_verbatim(source)?,
        None => String::new(),
    };
    let body = attachments::append_markdown_references(&raw_body, &loaded_attachments);
    if body.trim().is_empty() {
        bail!("evidence needs a body or --attach: say what was found");
    }

    let _transition = lock_journal_transition(&dir)?;
    let typed = relation.is_some() || submission.is_some();
    let recorded = if key.is_some() || typed {
        read_events_strict_in(&dir)?.unwrap_or_default()
    } else {
        read_events(&dir)?
    };
    let mut deployment = None;
    let payload = if let Some(submission) = submission {
        let receipt = deployment::Receipt {
            submission,
            content_digest: evidence_payload_digest(title.as_deref(), &body, &attachments)?,
        };
        let digest = receipt.payload_digest()?;
        deployment = Some(Box::new(receipt));
        Some(digest)
    } else if let Some(link) = &mut relation {
        link.content_digest = evidence_payload_digest(title.as_deref(), &body, &attachments)?;
        Some(link.payload_digest()?)
    } else if key.is_some() {
        Some(evidence_payload_digest(
            title.as_deref(),
            &body,
            &attachments,
        )?)
    } else {
        None
    };
    if let Some((origin, key)) = key {
        if let Some(existing) = recorded_item(&recorded, origin, key) {
            check_evidence_keys(&recorded)?;
            let summary = existing_item(&recorded, existing);
            if let Some(previous) = &existing.evidence_payload_digest {
                if Some(previous) != payload.as_ref() {
                    bail!("conflicting evidence payload for item {key:?}; {summary}");
                }
                let file = existing
                    .file
                    .as_deref()
                    .context("evidence without an artifact")?;
                ensure_storage_settled(&dir, &recorded, file)?;
                let handle = open_artifact_body_nofollow(&dir, file)?
                    .with_context(|| format!("missing evidence body; {summary}"))?;
                check_evidence_blocks_in(
                    Some(&dir),
                    &std::io::read_to_string(handle)?,
                    &recorded,
                    file,
                )?;
            }
            println!("{summary}");
            return Ok(0);
        }
    }
    if typed {
        check_evidence_keys(&recorded)?;
    }
    let (_, path, topic, _kind) = open_artifact(ctx, filename)?;
    let mut scan = EntryScan::after_recorded(&recorded, filename);
    for line in body.lines() {
        if !quoted_entry_line(line, &mut scan, &recorded, filename) {
            if is_position_heading(line) {
                bail!("evidence cannot contain a structural position heading; quote the example or use journal position");
            }
            if payload.is_some() && entry_heading_token(line).is_some() {
                bail!(
                    "keyed evidence cannot contain a structural entry heading; quote the example"
                );
            }
        }
    }
    let now = Utc::now();
    let ts = now.to_rfc3339_opts(SecondsFormat::Secs, true);
    let evidence_id = format!("evd-{}", ulid::Ulid::new().to_string().to_ascii_lowercase());
    let (harness, _) = identity(ctx);
    let heading = format!(
        "### Evidence {evidence_id} ({}){}",
        heading_stamp(attribution(ctx, harness.as_deref()), &ts),
        title
            .as_deref()
            .map(|title| format!(": {title}"))
            .unwrap_or_default()
    );
    let mut event = JournalEvent::base(ctx, now, &topic, "evidence");
    event.file = Some(filename.to_string());
    event.title = title;
    event.evidence_id = Some(evidence_id.clone());
    event.storage_at_write = Some("hot".to_string());
    event.attachments = attachments;
    event.source = source;
    event.item_key = item_key;
    event.evidence_payload_digest = payload;
    event.relation = relation;
    event.deployment = deployment;
    let mut contents =
        std::io::read_to_string(workbench::open_journal_file(&dir, false, filename)?)?;
    let basis = crate::journal_exchange::body_digest(&contents);
    let block = block_bytes(&heading, &body);
    contents.push_str(&block);
    if event.evidence_payload_digest.is_some() {
        event.digest = Some(crate::journal_exchange::body_digest(&block));
        if event.relation.is_some() {
            event.relation_scope = Some(crate::journal_exchange::body_digest(&contents));
        }
        if typed && !event.known() {
            bail!("typed evidence requires a declared actor or harness and session and valid metadata at or before recording");
        }
        let mut events = recorded;
        events.push(event.clone());
        check_evidence_blocks_in(Some(&dir), &contents, &events, filename)?;
    }
    commit_body_and_event(
        ctx,
        &dir,
        filename,
        Some(basis),
        contents,
        &event,
        &loaded_attachments,
    )?;
    for att in &loaded_attachments {
        eprintln!(
            "attached: {} ({}, {} bytes)",
            att.id.rel_path(),
            att.id.format.media_type(),
            att.bytes.len()
        );
    }
    if event.item_key.is_some() || typed {
        println!("recorded: {filename} [open] {evidence_id}");
    } else {
        println!("{}", path.display());
    }
    Ok(0)
}

/// An appended block's title: one line, since it shares the heading line
/// whose ID every reader keys on.
pub(super) fn block_title(title: &str) -> Result<String> {
    if title.contains(['\n', '\r']) {
        bail!("--title must be a single line");
    }
    let trimmed = title.trim();
    if trimmed.is_empty() {
        bail!("--title must name the block, or be omitted");
    }
    Ok(trimmed.to_string())
}

/// The syntactic half of the artifact preflight, separable because it writes
/// nothing: a caller who mistyped a name learns so before a body is read from
/// stdin. A path to a journal artifact's file is refused naming the reference
/// that resolves it.
pub(super) fn check_artifact_name(ctx: &Ctx, filename: &str) -> Result<(String, String)> {
    refuse_foreign_write(filename)?;
    if filename.contains(['/', '\\']) {
        let spelled = reference_for_path(&ctx.cwd, filename);
        if let Some(spelled) = &spelled {
            refuse_foreign_write(spelled)?;
        }
        return Err(path_refusal(filename, spelled.as_deref()));
    }
    let Some((_, topic, kind)) = parse_artifact_name(filename) else {
        bail!("{filename:?} is not a journal artifact name (<timestamp>-<topic>-<kind>.md)");
    };
    Ok((topic, kind))
}

/// Preflight for `journal position`: validates the target and, when refused
/// because the discussion is already closed or consumed, returns an error that
/// states the position was not lost and prints a runnable command to keep it as
/// evidence on the consuming decision / successor (or a successor discussion).
pub(super) fn open_position_target(
    ctx: &Ctx,
    filename: &str,
    archived: bool,
) -> Result<(PathBuf, PathBuf, String, String, &'static str)> {
    let (topic, kind) = check_artifact_name(ctx, filename)?;
    let dir = resolve_dir(&ctx.cwd)?;
    let events = read_events(&dir)?;
    ensure_storage_settled(&dir, &events, filename)?;
    let is_global = is_global_dir(&dir).unwrap_or(false);
    let hot_path = dir.join(filename);
    let cold_path = archive_dir(&dir).join(filename);

    if archived {
        if kind != JournalKind::Discussion.as_str() {
            bail!("{filename} is a {kind}, not a discussion");
        }
        if !cold_path.is_file() {
            if artifact_body_path(&dir, filename).is_none() {
                return Err(missing_write_target(&dir, filename));
            }
            bail!(
                "no archived artifact {filename} in {}",
                archive_dir(&dir).display()
            );
        }
        if is_consumed(&events, filename) {
            return Err(closed_position_refusal(
                &dir, &events, filename, &topic, is_global, true,
            ));
        }
        if artifact_resolution(&events, filename).0.as_deref() != Some("unresolved") {
            let global_flag = if is_global { "--global " } else { "" };
            bail!(
                "cold discussion resolution is unknown; your position was not lost — classify it \
                 with `arc journal {global_flag}archive {filename} --unresolved --note <reason>` \
                 or keep it by opening a successor discussion:\n  \
                 arc journal {global_flag}note {topic}-late-position --kind discussion --body-file -"
            );
        }
        return Ok((dir, cold_path, topic, kind, "archived"));
    }

    if hot_path.is_file() {
        if is_consumed(&events, filename) {
            return Err(closed_position_refusal(
                &dir, &events, filename, &topic, is_global, false,
            ));
        }
        return Ok((dir, hot_path, topic, kind, "hot"));
    }

    if cold_path.is_file() {
        if is_consumed(&events, filename) {
            return Err(closed_position_refusal(
                &dir, &events, filename, &topic, is_global, true,
            ));
        }
        if kind == JournalKind::Discussion.as_str() {
            let global_flag = if is_global { "--global " } else { "" };
            if artifact_resolution(&events, filename).0.as_deref() == Some("unresolved") {
                bail!(
                    "cannot append to archived discussion {filename} without --archived; your \
                     position was not lost — append to the archived unresolved discussion with:\n  \
                     arc journal {global_flag}position --archived {filename} --body-file -"
                );
            }
            return Err(closed_position_refusal(
                &dir, &events, filename, &topic, is_global, true,
            ));
        }
    }

    Err(missing_write_target(&dir, filename))
}

/// Build a refusal for a late position targeting a closed or consumed artifact,
/// stating explicitly that the position is not lost and printing a runnable
/// command that keeps it as evidence on the consuming decision / successor (or
/// opens a successor discussion when no open target exists).
pub(super) fn closed_position_refusal(
    dir: &Path,
    events: &[JournalEvent],
    filename: &str,
    topic: &str,
    is_global: bool,
    archived: bool,
) -> anyhow::Error {
    let global_flag = if is_global { "--global " } else { "" };
    let state_word = if archived {
        "consumed archived artifact"
    } else {
        "consumed artifact"
    };
    let open_decision = standing_consumption(events, filename)
        .filter(|event| event.decision_project.is_none())
        .and_then(|event| event.decision.as_deref())
        .filter(|decision| dir.join(decision).is_file() && !is_consumed(events, decision));
    let resolving_decision = open_decision.or_else(|| {
        events
            .iter()
            .rev()
            .filter(|event| event.known() && event.event == "note")
            .find(|event| {
                event
                    .decision_basis
                    .as_ref()
                    .and_then(|basis| basis.resolves.as_deref())
                    == Some(filename)
            })
            .and_then(|event| event.file.as_deref())
            .filter(|decision| dir.join(decision).is_file() && !is_consumed(events, decision))
    });
    if let Some(decision) = resolving_decision {
        return anyhow::anyhow!(
            "cannot append to {state_word} {filename}; your position was not lost — keep it as \
             evidence on the consuming decision (or amend the record with `journal correct` or \
             `journal retract`):\n  \
             arc journal {global_flag}evidence {decision} --title \"Late position on {filename}\" --body-file -"
        );
    }
    let open_successor = events
        .iter()
        .rev()
        .find(|event| {
            event.known()
                && event.event == "transition"
                && event.supersedes.as_deref() == Some(filename)
                && event
                    .file
                    .as_deref()
                    .is_some_and(|succ| dir.join(succ).is_file() && !is_consumed(events, succ))
        })
        .and_then(|event| event.file.as_deref());
    if let Some(successor) = open_successor {
        return anyhow::anyhow!(
            "cannot append to {state_word} {filename}; your position was not lost — keep it as \
             evidence on the successor (or amend the record with `journal correct` or \
             `journal retract`):\n  \
             arc journal {global_flag}evidence {successor} --title \"Late position on {filename}\" --body-file -"
        );
    }
    anyhow::anyhow!(
        "cannot append to {state_word} {filename}; your position was not lost — keep it by \
         opening a successor discussion (or amend the record with `journal correct` or \
         `journal retract`):\n  \
         arc journal {global_flag}note {topic}-late-position --kind discussion --body-file -"
    )
}

/// Shared preflight for an operation on an open artifact: the filename is a
/// name, the artifact exists, and it has not been consumed. A consumed
/// artifact is a closed record, so a later operation must not edit its history.
pub(super) fn open_artifact(
    ctx: &Ctx,
    filename: &str,
) -> Result<(PathBuf, PathBuf, String, String)> {
    let (topic, kind) = check_artifact_name(ctx, filename)?;
    let dir = resolve_dir(&ctx.cwd)?;
    ensure_storage_settled(&dir, &read_events(&dir)?, filename)?;
    let path = dir.join(filename);
    if !path.is_file() {
        return Err(missing_write_target(&dir, filename));
    }
    if is_consumed(&read_events(&dir)?, filename) {
        let successor = if kind == JournalKind::Discussion.as_str() {
            "open a successor discussion".to_string()
        } else {
            format!("file a successor {kind}")
        };
        bail!(
            "cannot append to consumed artifact {filename}; {successor}, \
             or amend the record with `journal correct` or `journal retract`"
        );
    }
    Ok((dir, path, topic, kind))
}

/// Shared preflight for appending to an open discussion, including the
/// discussion-only kind check.
pub(super) fn open_discussion(ctx: &Ctx, filename: &str) -> Result<(PathBuf, PathBuf, String)> {
    let (dir, path, topic, kind) = open_artifact(ctx, filename)?;
    if kind != JournalKind::Discussion.as_str() {
        bail!("{filename} is a {kind}, not a discussion");
    }
    Ok((dir, path, topic))
}

/// Open a discussion for settling a question that was already posed. A
/// consumed artifact is closed to new work, positions, and questions, but its
/// unanswered question remains a live obligation and may receive its one
/// settlement block.
///
/// The cold archive is searched after the hot journal, because consumption is
/// what makes an artifact archivable: an open question outlives its source,
/// and the source it outlives is exactly the kind that has already moved.
pub(super) fn open_discussion_for_answer(
    ctx: &Ctx,
    filename: &str,
) -> Result<(PathBuf, PathBuf, String)> {
    let (topic, kind) = check_artifact_name(ctx, filename)?;
    if kind != JournalKind::Discussion.as_str() {
        bail!("{filename} is a {kind}, not a discussion");
    }
    let hot = resolve_dir(&ctx.cwd)?;
    ensure_storage_settled(&hot, &read_events(&hot)?, filename)?;
    // The events stay in the hot journal, so the answer is recorded there
    // whichever directory holds the body it is appended to.
    let Some(path) = artifact_body_path(&hot, filename) else {
        return Err(missing_write_target(&hot, filename));
    };
    Ok((hot, path, topic))
}

/// Record that an open artifact was checked against the source the checker
/// was standing in. An unborn or otherwise headless checkout still gets the
/// verification fact; it simply has no revision to compare later.
///
/// The revision is the head of the checkout that was read. From the primary
/// checkout that is the project anchor. From a fork's worktree it is the
/// fork's own head, recorded with the scope that names it, because a fork
/// carries commits the anchor does not: stamping the anchor there would
/// credit the check to code nobody opened.
pub(super) fn verified(ctx: &Ctx, filename: &str, note: Option<&str>) -> Result<i32> {
    let resolution = resolve(&ctx.cwd)?;
    let dir = resolution.directory.clone();
    let _transition = lock_journal_transition(&dir)?;
    let (dir, _path, topic, _kind) = open_artifact(ctx, filename)?;
    let fork = crate::commands::fork::current(&ctx.cwd).ok().flatten();
    let (verified_revision, verified_scope) = match &fork {
        Some(fork) => (
            gitio::head_if_present(&fork.worktree)?,
            Some(format!("fork:{}", fork.slug)),
        ),
        None => (
            match resolution.anchor.as_deref() {
                Some(anchor) => gitio::head_if_present(anchor)?,
                None => None,
            },
            None,
        ),
    };
    let mut event = JournalEvent::base(ctx, Utc::now(), &topic, "verified");
    event.file = Some(filename.to_string());
    event.verified_revision = verified_revision;
    event.verified_scope = verified_scope;
    event.note = note.map(str::to_string);
    append_event(ctx, &dir, &event)?;
    println!(
        "verified: {filename}{}{}",
        event
            .verified_revision
            .as_deref()
            .map(|revision| format!(" at {revision}"))
            .unwrap_or_default(),
        fork.map(|fork| format!(" in fork {}", fork.slug))
            .unwrap_or_default()
    );
    Ok(0)
}

/// The exact bytes a block adds to an artifact. Kept apart from the write so
/// a caller that must record what it appended digests the same text the file
/// received rather than a reconstruction of it.
pub(super) fn block_bytes(heading: &str, body: &str) -> String {
    format!("\n{heading}\n\n{}\n", body.trim_end_matches('\n'))
}
