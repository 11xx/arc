use super::*;

/// The harness and session an invocation declared, each absent when nobody
/// established it. Nothing stands in for a missing one.
pub(super) fn identity(ctx: &Ctx) -> (Option<String>, Option<String>) {
    let established = |value: &Option<String>| value.clone().filter(|value| !value.is_empty());
    (established(&ctx.harness), established(&ctx.session))
}

/// The acting identity when somebody declared one.
///
/// A fallback actor is `git config user.name` — the identity of whoever
/// configured the checkout, not a claim that they acted — so it is left out
/// rather than recorded as a person who did something.
pub(super) fn declared_actor(ctx: &Ctx) -> Option<String> {
    ctx.actor_source
        .declared()
        .then(|| ctx.actor.trim().to_string())
        .filter(|actor| !actor.is_empty())
}

/// How an appended block names who wrote it.
///
/// A model is the primary attribution wherever one is known, because the
/// record exists to say which model argued what. When `--on-behalf-of` names a
/// represented subject, the subject leads and the filer is named beside it
/// without ever pairing the subject's model with the filer's harness. Without
/// a model, a declared actor is a person acting directly and is named as such;
/// with neither, only the harness is known, and with no harness either nobody
/// is named.
pub(super) fn attribution(ctx: &Ctx, harness: Option<&str>) -> Option<String> {
    let resolved = ctx.resolve_model();
    let on_behalf_of = ctx
        .on_behalf_of
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if let Some(subject) = on_behalf_of {
        let parsed = crate::coordinate::ModelSubject::parse(subject);
        let filer_model = if parsed.is_some() {
            ctx.invoker_attribution
                .get()
                .and_then(|invoker| invoker.model.as_deref())
        } else {
            resolved.model.as_deref()
        };
        let filer = if crate::coordinate::model_recorded(filer_model, ctx.session.as_deref()) {
            Some(crate::coordinate::display_model(
                harness,
                filer_model,
                ctx.session.as_deref(),
                crate::coordinate::ModelStyle::Via,
            ))
        } else {
            proven_filer_label(
                declared_actor(ctx).as_deref(),
                harness,
                ctx.session.as_deref(),
            )
        };
        let subject_label = if let Some(parsed) = parsed {
            let subject_session = parsed.session.or(ctx.session.as_deref());
            if crate::coordinate::model_recorded(resolved.model.as_deref(), subject_session) {
                crate::coordinate::display_model(
                    Some(parsed.harness),
                    resolved.model.as_deref(),
                    subject_session,
                    crate::coordinate::ModelStyle::Via,
                )
            } else {
                subject.to_string()
            }
        } else {
            subject.to_string()
        };
        return Some(match filer {
            Some(filer) if filer != subject_label => format!("{subject_label} (filed by {filer})"),
            _ => subject_label,
        });
    }
    match resolved.model.as_deref().filter(|value| !value.is_empty()) {
        Some(model) => Some(crate::coordinate::display_model(
            harness,
            Some(model),
            ctx.session.as_deref(),
            crate::coordinate::ModelStyle::Via,
        )),
        None => declared_actor(ctx).or_else(|| harness.map(str::to_string)),
    }
}

/// The parenthetical of a block heading: who wrote it when that is known, and
/// when.
pub(super) fn heading_stamp(who: Option<String>, ts: &str) -> String {
    match who {
        Some(who) => format!("{who}, {ts}"),
        None => ts.to_string(),
    }
}

pub(super) fn read_body_verbatim(body_file: &str) -> Result<String> {
    if body_file == "-" {
        use std::io::Read;
        let mut buf = String::new();
        std::io::stdin()
            .read_to_string(&mut buf)
            .context("cannot read body from stdin")?;
        Ok(buf)
    } else {
        std::fs::read_to_string(body_file)
            .with_context(|| format!("cannot read body file {body_file}"))
    }
}

/// The text after `Position:` on a line already stripped of block indentation.
pub(super) fn position_stance_text(line: &str) -> Option<&str> {
    line.strip_prefix("Position:")
}

/// What follows `Position:` on the line that states a block's stance.
///
/// A block's stance is its first non-blank line, read the way block syntax
/// reads it: indented code, fenced examples, rules and headings never state
/// one. This is the single reading the tally, `show --json`, and the
/// `--stance` duplicate check all share.
pub(super) fn block_stance_line<'a>(
    content: &'a str,
    events: &[JournalEvent],
    filename: &str,
) -> Option<&'a str> {
    let mut scan = EntryScan::default();
    for line in content.lines() {
        if quoted_entry_line(line, &mut scan, events, filename) {
            return None;
        }
        let Some(trimmed) = markdown_syntax_line(line) else {
            if line.trim().is_empty() {
                continue;
            }
            return None;
        };
        if is_horizontal_rule(trimmed) || trimmed.starts_with('#') {
            return None;
        }
        if trimmed.is_empty() {
            continue;
        }
        return position_stance_text(trimmed);
    }
    None
}

/// The first word of a block's stance line.
pub(super) fn block_stance_word<'a>(
    content: &'a str,
    events: &[JournalEvent],
    filename: &str,
) -> Option<&'a str> {
    block_stance_line(content, events, filename).and_then(|rest| rest.split_whitespace().next())
}

pub(super) fn opening_position_stance(body: &str) -> Option<String> {
    let rest = block_stance_line(body, &[], "")?;
    Some(
        rest.split_whitespace()
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase(),
    )
}

/// The scaffold a kind carries by default, for kinds whose conventions live in
/// a template rather than in the reader's head.
pub(super) fn default_scaffold(kind: JournalKind) -> Option<&'static str> {
    match kind {
        JournalKind::Discussion => Some("discussion"),
        JournalKind::Feedback => Some("feedback"),
        _ => None,
    }
}

pub(super) fn valid_item_key(key: &str) -> bool {
    !key.is_empty() && !key.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// The source coordinate and item key a write declared, refused as a pair.
///
/// Every verb that accepts them resolves them here, so one grammar and one
/// set of refusals stand behind `note`, `log`, and `source-attach` alike.
pub(super) fn declared_source(args: &SourceArgs) -> Result<(Option<SourceRef>, Option<String>)> {
    let source = args.source.as_deref().map(SourceRef::parse).transpose()?;
    let item_key = match args.item_key.as_deref() {
        Some(key) => {
            if source.is_none() {
                bail!("--item-key names an item inside a source; pass --source as well");
            }
            if !valid_item_key(key) {
                bail!("item key {key:?} must be one word with no whitespace");
            }
            Some(key.to_string())
        }
        None => None,
    };
    Ok((source, item_key))
}

/// The event that already recorded this item, if one did.
///
/// Identity is the source's origin and the caller's key together: the same
/// item read out of a different session, or keyed under a different intake
/// item, is a different item, and one origin carries as many items as the
/// caller gives it keys. Events arrive oldest first, so the first match is
/// the one that claimed the key.
pub(super) fn recorded_item<'a>(
    events: &'a [JournalEvent],
    source: &SourceRef,
    item_key: &str,
) -> Option<&'a JournalEvent> {
    events.iter().find(|event| {
        event.item_key.as_deref() == Some(item_key)
            && event
                .source
                .as_ref()
                .is_some_and(|recorded| recorded.origin() == source.origin())
    })
}

/// What a recorded item answers a later scan with.
///
/// `open` is work still queued, `no-action` a judgment that the source needed
/// none, and `consumed:<outcome>` an item an artifact retired, carrying
/// whichever outcome consumption recorded. Every terminal artifact state
/// spells the same way, so a scan tells work still waiting from work already
/// disposed of by the prefix alone, and reads the outcome only when it cares
/// which disposal it was.
pub(super) fn item_disposition(events: &[JournalEvent], anchor: &JournalEvent) -> String {
    let Some(file) = anchor.file.as_deref() else {
        return match anchor.outcome.as_deref() {
            Some(NO_ACTION) => NO_ACTION.to_string(),
            _ => "open".to_string(),
        };
    };
    match consumption(events, file) {
        Some(outcome) => format!("consumed:{outcome}"),
        None => "open".to_string(),
    }
}

/// How the `existing:` line names the entry that already holds an item key: by
/// the artifact when the item produced one, and otherwise by the recorded
/// moment of the log event that stands for it.
pub(super) fn item_label(anchor: &JournalEvent) -> String {
    anchor.file.clone().unwrap_or_else(|| anchor.ts.clone())
}

/// Report an item this source already recorded, if it did.
///
/// A repeated scan of one recording must cost nothing and change nothing, so
/// the answer is the existing entry's disposition and the write is skipped
/// rather than duplicated.
pub(super) fn already_recorded(
    events: &[JournalEvent],
    source: Option<&SourceRef>,
    item_key: Option<&str>,
) -> Option<String> {
    let existing = recorded_item(events, source?, item_key?)?;
    Some(existing_item(events, existing))
}

pub(super) fn existing_item(events: &[JournalEvent], existing: &JournalEvent) -> String {
    format!(
        "existing: {} [{}]{}",
        item_label(existing),
        item_disposition(events, existing),
        existing
            .evidence_id
            .as_deref()
            .map(|id| format!(" {id}"))
            .unwrap_or_default()
    )
}

/// One write, whichever verb named the kind.
pub(crate) fn write_kind(ctx: &Ctx, kind: JournalKind, write: KindWrite) -> Result<i32> {
    note(ctx, kind, &write, None, None, None)
}

pub(super) struct DecisionBasisArgs<'a> {
    pub(super) resolves: Option<&'a str>,
    pub(super) basis: Option<DecisionBasis>,
    pub(super) accepted: Option<&'a str>,
    pub(super) rounds: Option<usize>,
    pub(super) scope: Option<String>,
}

/// Write a decision artifact, optionally binding a typed decision basis
/// structurally validated against a local discussion's recorded convergence
/// and observed rounds.
pub(super) fn decision(
    ctx: &Ctx,
    write: KindWrite,
    resolves: Option<&str>,
    basis: Option<DecisionBasis>,
    accepted: Option<&str>,
    rounds: Option<usize>,
    operative_scope: Option<&str>,
) -> Result<i32> {
    let any_basis_flag = resolves.is_some()
        || basis.is_some()
        || accepted.is_some()
        || rounds.is_some()
        || operative_scope.is_some();
    if !any_basis_flag {
        return note(ctx, JournalKind::Decision, &write, None, None, None);
    }
    if resolves.is_some() && basis.is_none() {
        bail!("--resolves requires --basis agreed|ruling");
    }
    if basis == Some(DecisionBasis::Agreed) && resolves.is_none() {
        bail!(
            "--basis agreed requires --resolves <discussion>: agreement must bind a recorded \
             discussion acceptance"
        );
    }
    if accepted.is_some() && resolves.is_none() {
        bail!("--accepted requires --resolves <discussion>");
    }
    if rounds.is_some() && resolves.is_none() {
        bail!("--rounds requires --resolves <discussion>");
    }
    if operative_scope.is_some() && basis.is_none() {
        bail!("--scope requires --basis agreed|ruling");
    }
    if resolves.is_some() && write.spool {
        bail!("--resolves cannot be combined with --spool; validate against the live journal");
    }
    if let Some(target) = resolves {
        check_artifact_name(ctx, target)?;
    }
    if let Some(pos_id) = accepted {
        if !valid_position_id(pos_id) {
            bail!("{pos_id:?} is not a valid position ID (expected `pos-<id>`)");
        }
    }
    let scope = operative_scope.map(validate_decision_scope).transpose()?;
    let args = DecisionBasisArgs {
        resolves,
        basis,
        accepted,
        rounds,
        scope,
    };
    // Preflight target availability and convergence before waiting on stdin.
    if args.resolves.is_some() {
        let dir = resolve_dir(&ctx.cwd)?;
        let existing = read_events(&dir)?;
        let _ = validate_decision_basis_against_journal(&dir, &existing, &args)?;
    }
    note(ctx, JournalKind::Decision, &write, None, Some(&args), None)
}

/// Validate structured decision basis flags against the live journal's events
/// and target discussion body, returning the exact content-addressed record to
/// store on the decision `note` event.
pub(super) fn validate_decision_basis_against_journal(
    dir: &Path,
    events: &[JournalEvent],
    args: &DecisionBasisArgs<'_>,
) -> Result<DecisionBasisRecord> {
    let basis = args
        .basis
        .context("structured decision basis requires --basis agreed|ruling")?;
    let Some(target_file) = args.resolves else {
        return Ok(DecisionBasisRecord {
            basis,
            resolves: None,
            accepted_position: None,
            accepted_revision: None,
            rounds: None,
            scope: args.scope.clone(),
        });
    };
    ensure_storage_settled(dir, events, target_file)?;
    if let Some(refusal) = relocated_refusal(dir, target_file) {
        return Err(refusal);
    }
    let Some(target_path) = artifact_body_path(dir, target_file) else {
        return Err(missing_write_target(dir, target_file));
    };
    let body = std::fs::read_to_string(&target_path)
        .with_context(|| format!("cannot read {}", target_path.display()))?;
    let resolved = resolve_artifact_entries(dir, events, target_file, Some(&body));
    let amendments = resolved.effective_amendments(events, target_file);
    let indexed_positions = resolved.position_events_indexed();
    let pos_events: Vec<&JournalEvent> =
        indexed_positions.iter().map(|(_, event)| *event).collect();
    let unplaced = resolved.unplaced_positions();
    let convergence = derive_convergence_resolved(
        events,
        target_file,
        &resolved,
        &amendments,
        &indexed_positions,
        unplaced,
    );
    let observed_rounds = standing_observed_rounds(&amendments, &pos_events);

    match basis {
        DecisionBasis::Agreed => {
            let Some(active) = convergence.accepted_position.as_ref() else {
                let hint = convergence
                    .inactive_acceptances
                    .last()
                    .map(|inactive| {
                        format!(
                            " (latest acceptance {} of {} is inactive: {})",
                            inactive.position_id, inactive.accepts, inactive.reason
                        )
                    })
                    .unwrap_or_default();
                bail!(
                    "cannot record --basis agreed for {target_file}: discussion convergence is \
                     `open` with no active recorded acceptance{hint}; use `journal position \
                     --accepts <id>` first or record an explicit `--basis ruling`"
                );
            };
            if let Some(requested_pos) = args.accepted {
                if requested_pos != active.id {
                    let short_rev = active.revision.get(..19).unwrap_or(&active.revision);
                    bail!(
                        "cannot record --basis agreed with --accepted {requested_pos}: standing \
                         acceptance on {target_file} accepts {} ({short_rev})",
                        active.id
                    );
                }
            }
            if let Some(requested_rounds) = args.rounds {
                if requested_rounds != observed_rounds
                    && Some(requested_rounds) != convergence.accepted_round
                {
                    let accepted_detail = convergence
                        .accepted_round
                        .map(|r| format!(" (accepted in round {r})"))
                        .unwrap_or_default();
                    bail!(
                        "--rounds {requested_rounds} contradicts {target_file}: recorded exchange \
                         shows {observed_rounds} round{}{accepted_detail}",
                        if observed_rounds == 1 { "" } else { "s" }
                    );
                }
            }
            let rounds = args
                .rounds
                .or(convergence.accepted_round)
                .or(Some(observed_rounds));
            Ok(DecisionBasisRecord {
                basis: DecisionBasis::Agreed,
                resolves: Some(target_file.to_string()),
                accepted_position: Some(active.id.clone()),
                accepted_revision: Some(active.revision.clone()),
                rounds,
                scope: args.scope.clone(),
            })
        }
        DecisionBasis::Ruling => {
            let (accepted_position, accepted_revision) = if let Some(pos_id) = args.accepted {
                let Some(pos_event) = pos_events
                    .iter()
                    .copied()
                    .find(|event| event.position_id.as_deref() == Some(pos_id))
                else {
                    bail!("{pos_id} is not recorded on {target_file}");
                };
                if amendments.is_retracted(pos_id) {
                    bail!("cannot adopt retracted position {pos_id} on {target_file}");
                }
                if pos_event.accepts.is_some() {
                    bail!(
                        "cannot adopt {pos_id} on {target_file}: it is an acceptance, not a \
                         resolution position"
                    );
                }
                let Some(block_body) = resolved.position_block_body(pos_id) else {
                    bail!(
                        "cannot adopt detached position {pos_id} on {target_file}: no matching \
                         position block"
                    );
                };
                let rev =
                    position_revision(pos_event, block_body, &amendments, events, target_file)?;
                (Some(pos_id.to_string()), Some(rev))
            } else {
                (None, None)
            };
            if let Some(requested_rounds) = args.rounds {
                if requested_rounds != observed_rounds {
                    bail!(
                        "--rounds {requested_rounds} contradicts {target_file}: recorded exchange \
                         shows {observed_rounds} round{}",
                        if observed_rounds == 1 { "" } else { "s" }
                    );
                }
            }
            let rounds = args.rounds.or(Some(observed_rounds));
            Ok(DecisionBasisRecord {
                basis: DecisionBasis::Ruling,
                resolves: Some(target_file.to_string()),
                accepted_position,
                accepted_revision,
                rounds,
                scope: args.scope.clone(),
            })
        }
    }
}

/// Maximum reply depth among standing (non-retracted) typed positions, or 0
/// when no standing typed positions are recorded.
pub(super) fn standing_observed_rounds(
    amendments: &Amendments,
    pos_events: &[&JournalEvent],
) -> usize {
    let positions_by_id: HashMap<&str, usize> = pos_events
        .iter()
        .enumerate()
        .filter_map(|(index, event)| event.position_id.as_deref().map(|id| (id, index)))
        .collect();
    let references = position_references(pos_events, amendments);
    pos_events
        .iter()
        .enumerate()
        .filter(|(_, event)| !amendments.position_retracted(event))
        .map(|(index, _)| position_depth(index, &references, &positions_by_id))
        .max()
        .unwrap_or(0)
}

pub(super) fn privacy_scanner_for_journal(ctx: &Ctx, hot: &Path) -> private_text::Scanner {
    let mut roots = vec![ctx.cwd.clone(), hot.to_path_buf(), archive_dir(hot)];
    roots.extend(config::real_home().ok());
    roots.extend(config::ai_home().ok());
    roots.extend(recorded_anchor(hot).ok().flatten().map(PathBuf::from));
    private_text::Scanner::new(roots)
}

pub(super) fn note(
    ctx: &Ctx,
    kind: JournalKind,
    write: &KindWrite,
    prelude: Option<&str>,
    basis_args: Option<&DecisionBasisArgs<'_>>,
    handoff_link: Option<handoffs::Link>,
) -> Result<i32> {
    let topic = write.topic.as_str();
    let title = write.title.as_deref();
    if !valid_topic(topic) {
        bail!("topic {topic:?} is not kebab-case-safe (use lowercase a-z, 0-9, single hyphens)");
    }
    let (source, item_key) = declared_source(&write.source)?;
    // A discussion carries its own conventions — the stance line the tally is
    // parsed from, the quoting reply form, the resolution vocabulary — so the
    // scaffold that states them is the default rather than something an author
    // has to know exists.
    let scaffold = match (write.scaffold.as_deref(), write.no_scaffold) {
        (Some(name), _) => Some(name),
        (None, true) => None,
        (None, false) => default_scaffold(kind),
    };
    let dir = resolve_dir(&ctx.cwd)?;
    // An item this recording already filed is answered before the body is
    // read: a rescan repeating the same distillation must neither block on a
    // stdin body it will not use nor need one at all.
    if let Some(existing) =
        already_recorded(&read_events(&dir)?, source.as_ref(), item_key.as_deref())
    {
        println!("{existing}");
        return Ok(0);
    }
    // Validate attachments and read the body before touching the filesystem so
    // a bad attachment, source path, or scaffold name leaves nothing written.
    let scanner = privacy_scanner_for_journal(ctx, &dir);
    let loaded_attachments = attachments::load_sources(&write.attach, &scanner)?;
    let template = match scaffold {
        Some(name) => {
            let raw = crate::commands::scaffold::resolve(ctx, name)?;
            crate::commands::scaffold::parse(&raw)
                .with_context(|| format!("invalid scaffold {name:?}"))?
                .body
        }
        None => String::new(),
    };
    let content = match write.body_file.as_deref() {
        Some(source) => read_body_verbatim(source)?,
        None => String::new(),
    };
    let body = attachments::append_markdown_references(
        &scaffolded(&template, &content),
        &loaded_attachments,
    );
    // An artifact with nothing in it is a queue entry that says nothing. A
    // repo-local template may be empty, so the check is on what would be
    // written rather than on which options were passed.
    if body.trim().is_empty() && title.is_none_or(|t| t.trim().is_empty()) {
        bail!("nothing to record: pass --body-file, --attach, --scaffold, or --title");
    }
    let now = Utc::now();
    let stamp = now.format("%Y%m%dT%H%M%SZ").to_string();
    let base_filename = format!("{stamp}-{topic}-{}.md", kind.as_str());

    // A derived prelude sits above the body and is never enough on its own:
    // machine-readable state is the cheap half, and an artifact carrying only
    // that says nothing a successor could not read from the repository.
    let mut contents = headed(topic, title, prelude, &body)?;
    let planners = planners_for_write(ctx, kind, write, &body)?;
    if let Some(planners) = planners.as_ref() {
        contents = apply_planner_headers(&contents, planners);
    }
    let mut event = JournalEvent::base(ctx, now, topic, "note");
    event.file = Some(base_filename.clone());
    event.title = title.map(str::to_string);
    event.source = source;
    event.item_key = item_key;
    event.planners = planners;
    event.handoff_link = handoff_link.filter(|_| !is_global_dir(&dir).unwrap_or(true));
    event.attachments = loaded_attachments
        .iter()
        .map(attachments::ValidatedAttachment::reference)
        .collect();
    if kind == JournalKind::Discussion {
        event.outcome = Some("unresolved".to_string());
    }
    if let Some(args) = basis_args {
        if args.resolves.is_none() {
            event.decision_basis = Some(DecisionBasisRecord {
                basis: args
                    .basis
                    .context("structured decision basis requires --basis agreed|ruling")?,
                resolves: None,
                accepted_position: None,
                accepted_revision: None,
                rounds: None,
                scope: args.scope.clone(),
            });
        }
    }

    let spooled_attachments = || {
        loaded_attachments
            .iter()
            .map(attachments::ValidatedAttachment::to_bundled)
            .collect::<Vec<_>>()
    };
    if write.spool {
        return spool_write(
            ctx,
            &stamp,
            kind.as_str(),
            topic,
            &event,
            Some(&contents),
            spooled_attachments(),
        );
    }
    let _transition = match lock_journal_transition(&dir) {
        Ok(lock) => lock,
        Err(error) if out_of_reach(&error) => {
            return spool_write(
                ctx,
                &stamp,
                kind.as_str(),
                topic,
                &event,
                Some(&contents),
                spooled_attachments(),
            );
        }
        Err(error) => return Err(error),
    };
    // Re-validate decision basis under the journal transition lock so a
    // concurrent edit/retraction/position cannot drift between stdin read and write.
    if let Some(args) = basis_args {
        let locked_events = read_events(&dir)?;
        event.decision_basis = Some(validate_decision_basis_against_journal(
            &dir,
            &locked_events,
            args,
        )?);
    }
    // A concurrent submission can claim the key while the body is read.
    if event.item_key.is_some() {
        if let Some(existing) = already_recorded(
            &read_events(&dir)?,
            event.source.as_ref(),
            event.item_key.as_deref(),
        ) {
            println!("{existing}");
            return Ok(0);
        }
    }
    // Allocate the filename under the transition lock so concurrent same-second
    // writes serialize cleanly onto `-2.md` instead of colliding.
    let filename = allocate_artifact_name(&dir, &base_filename)?;
    let path = dir.join(&filename);
    event.file = Some(filename.clone());
    match commit_body_and_event(
        ctx,
        &dir,
        &filename,
        None,
        contents.clone(),
        &event,
        &loaded_attachments,
    ) {
        Ok(()) => {}
        Err(error) if out_of_reach(&error) && !path.exists() => {
            return spool_write(
                ctx,
                &stamp,
                kind.as_str(),
                topic,
                &event,
                Some(&contents),
                spooled_attachments(),
            );
        }
        Err(error) => return Err(error),
    }
    if kind == JournalKind::Conclusion {
        if let (Ok(events), Ok(names)) = (read_events(&dir), sorted_artifact_names(&dir)) {
            let consumed = consumed_files(&events);
            for plan_file in names {
                let Some((_, plan_topic, plan_kind)) = parse_artifact_name(&plan_file) else {
                    continue;
                };
                if plan_kind == JournalKind::Plan.as_str()
                    && plan_topic == topic
                    && !consumed.contains(plan_file.as_str())
                {
                    eprintln!(
                        "advice: open plan {plan_file} shares topic {topic}; close it with `arc journal consume {plan_file} --outcome done --decision {filename}`"
                    );
                }
            }
        }
    }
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

/// How many artifacts may share one timestamp, topic and kind before a name
/// stops being derivable. Far above any plausible burst, and low enough that a
/// caller looping on a jammed directory fails instead of spinning.
pub(super) const MAX_SAME_NAME_ARTIFACTS: u32 = 1000;

/// The first free name in the series `<stem>.<ext>`, `<stem>-2.<ext>`,
/// `<stem>-3.<ext>`, …, given a predicate saying which names are taken.
pub(super) fn uniquified(name: &str, taken: impl Fn(&str) -> bool) -> Result<String> {
    if !taken(name) {
        return Ok(name.to_string());
    }
    let (stem, extension) = match name.rsplit_once('.') {
        Some((stem, extension)) => (stem, format!(".{extension}")),
        None => (name, String::new()),
    };
    for suffix in 2..=MAX_SAME_NAME_ARTIFACTS {
        let candidate = format!("{stem}-{suffix}{extension}");
        if !taken(&candidate) {
            return Ok(candidate);
        }
    }
    bail!("cannot derive a free name for {name}: {MAX_SAME_NAME_ARTIFACTS} are already taken")
}

/// The name an artifact is filed under, given the name its timestamp, topic
/// and kind derive.
///
/// A timestamp is second-resolution, so two artifacts filed in the same second
/// under one topic and kind derive one name; the second is filed under a
/// numeric suffix. A name counts as taken in either the hot or the cold
/// directory, so an artifact archived between the two writes cannot free its
/// own name for a successor that would then collide with it on archival.
pub(super) fn allocate_artifact_name(hot: &Path, filename: &str) -> Result<String> {
    let cold = archive_dir(hot);
    uniquified(filename, |candidate| {
        hot.join(candidate).exists() || cold.join(candidate).exists()
    })
}

pub(super) fn log_line(
    ctx: &Ctx,
    topic: &str,
    message: &str,
    declared: &SourceArgs,
    outcome: Option<&str>,
    spool: bool,
) -> Result<i32> {
    if !valid_topic(topic) {
        bail!("topic {topic:?} is not kebab-case-safe (use lowercase a-z, 0-9, single hyphens)");
    }
    let (source, item_key) = declared_source(declared)?;
    let dir = resolve_dir(&ctx.cwd)?;
    let now = Utc::now();
    // Free text is always a log event: marker promotion is reserved for the
    // internal consume/archive/lane callers, so a message that happens to
    // begin with "archived " or "consumed " cannot forge a typed event.
    let mut event = JournalEvent::base(ctx, now, topic, "log");
    event.message = Some(message.to_string());
    event.source = source;
    event.item_key = item_key;
    event.outcome = outcome.map(str::to_string);
    let stamp = now.format("%Y%m%dT%H%M%SZ").to_string();
    // A spooled write cannot consult the journal, so the rescan check belongs
    // on the path that reaches it.
    if spool {
        return spool_write(ctx, &stamp, "log", topic, &event, None, Vec::new());
    }
    let written = std::fs::create_dir_all(&dir)
        .with_context(|| format!("cannot create archive dir {}", dir.display()))
        .and_then(|()| {
            let _transition = event
                .item_key
                .as_ref()
                .map(|_| lock_journal_transition(&dir))
                .transpose()?;
            // An item this recording already filed answers for itself rather
            // than being filed twice.
            if let Some(existing) = already_recorded(
                &read_events(&dir)?,
                event.source.as_ref(),
                event.item_key.as_deref(),
            ) {
                println!("{existing}");
                return Ok(());
            }
            // The outbox takes a write this journal cannot, so none stays here.
            bind_before_append(ctx, &dir);
            let events = lock_journal_events(&dir)?;
            commit_events_locked(
                &dir,
                std::slice::from_ref(&event),
                None,
                FailedAppend::WithdrawIntent,
                &events,
            )
        });
    match written {
        Ok(()) => Ok(0),
        Err(error) if out_of_reach(&error) => {
            spool_write(ctx, &stamp, "log", topic, &event, None, Vec::new())
        }
        Err(error) => Err(error),
    }
}
