use super::*;

/// A position or evidence section in the artifact's Markdown.
pub(super) struct ArtifactEntryBlock<'a> {
    pub(super) kind: &'static str,
    pub(super) id: Option<String>,
    heading: &'a str,
    body: &'a str,
}

pub(super) fn entry_heading(line: &str) -> Option<(&'static str, Option<String>)> {
    let line = markdown_syntax_line(line)?;
    for (kind, heading, valid) in [
        (
            "position",
            "### Position",
            valid_position_id as fn(&str) -> bool,
        ),
        (
            "evidence",
            "### Evidence",
            valid_evidence_id as fn(&str) -> bool,
        ),
    ] {
        if let Some(rest) = line.strip_prefix(heading) {
            if rest.is_empty() || rest.starts_with(char::is_whitespace) {
                let id = rest.split_whitespace().next().filter(|id| valid(id));
                return Some((kind, id.map(str::to_string)));
            }
        }
    }
    None
}

/// Quoted examples are prose; recorded entry markers terminate an open fence.
pub(super) fn artifact_entry_blocks<'a>(
    body: &'a str,
    events: &[JournalEvent],
    filename: &str,
) -> Vec<ArtifactEntryBlock<'a>> {
    let mut blocks = Vec::new();
    let mut open: Option<(&str, Option<String>, &str, usize)> = None;
    let mut scan = EntryScan::default();
    let mut offset = 0;
    for line in body.split_inclusive('\n') {
        let heading = entry_heading(line);
        let start = offset;
        offset += line.len();
        if quoted_entry_line(line, &mut scan, events, filename) {
            continue;
        }
        let trimmed = markdown_syntax_line(line).unwrap_or("");
        let boundary = heading.is_some()
            || [
                "### Question",
                "### Answer",
                "### Correction",
                "### Retraction",
                "### Work checkpoint",
            ]
            .iter()
            .any(|prefix| {
                trimmed
                    .strip_prefix(prefix)
                    .is_some_and(|rest| rest.starts_with(char::is_whitespace))
            });
        if boundary {
            if let Some((kind, id, heading, content)) = open.take() {
                blocks.push(ArtifactEntryBlock {
                    kind,
                    id,
                    heading,
                    body: entry_body(&body[content..start]),
                });
            }
        }
        if let Some((kind, id)) = heading {
            open = Some((kind, id, line.trim_end(), offset));
        }
    }
    if let Some((kind, id, heading, content)) = open {
        blocks.push(ArtifactEntryBlock {
            kind,
            id,
            heading,
            body: entry_body(&body[content..]),
        });
    }
    blocks
}

/// An entry's text without its leading blank lines or trailing whitespace;
/// indentation on the first line is content.
pub(super) fn entry_body(text: &str) -> &str {
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        if !line.trim().is_empty() {
            break;
        }
        start += line.len();
    }
    text[start..].trim_end()
}

pub(super) fn entry_id(event: &JournalEvent) -> Option<&str> {
    match event.event.as_str() {
        "position" => event.position_id.as_deref(),
        "evidence" => event.evidence_id.as_deref(),
        _ => None,
    }
}

/// One verified completed transition step walking backward from a successor to
/// its immediate predecessor.
pub(super) struct VerifiedTransitionStep {
    source: String,
    source_body: String,
    footer: String,
}

/// One position or evidence block parsed from an artifact's Markdown, paired
/// with its verified provenance event (direct on this artifact, or inherited
/// verbatim through a verified completed transition chain).
pub(super) struct ResolvedEntryBlock<'a> {
    pub(super) block: ArtifactEntryBlock<'a>,
    canonical_body: &'a str,
    pub(super) event: Option<&'a JournalEvent>,
    event_index: Option<usize>,
    /// Files along the verified chain from the entry's recording artifact up to
    /// (and including) the inspected artifact, when inherited.
    lineage_files: Vec<String>,
}

/// Shared entry-block provenance for `journal doctor`, `journal show`, and
/// `journal discussion`.
pub(super) struct ResolvedArtifactEntries<'a> {
    pub(super) blocks: Vec<ResolvedEntryBlock<'a>>,
    /// Direct `position` and `evidence` events recorded on the inspected
    /// artifact whose IDs have no matching block in its Markdown.
    detached_events: Vec<(usize, &'a JournalEvent)>,
}

impl<'a> ResolvedArtifactEntries<'a> {
    /// Effective amendments for `filename`: all amendments recorded on
    /// `filename`, plus entry-scoped amendments recorded along the verified
    /// lineage of each verified inherited entry.
    pub(super) fn effective_amendments(
        &self,
        events: &[JournalEvent],
        filename: &str,
    ) -> Amendments {
        let mut inherited_lineage: HashMap<&str, &[String]> = HashMap::new();
        for entry in &self.blocks {
            if entry.event.is_some() && !entry.lineage_files.is_empty() {
                if let Some(id) = entry.block.id.as_deref() {
                    inherited_lineage.insert(id, entry.lineage_files.as_slice());
                }
            }
        }
        if inherited_lineage.is_empty() {
            return Amendments::collect(events, filename);
        }
        let mut amendments = Amendments::default();
        for event in events {
            let Some(file) = event.file.as_deref() else {
                continue;
            };
            if file == filename {
                amendments.observe(event);
            } else if event.known() && matches!(event.event.as_str(), "correction" | "retraction") {
                if let Some(target) = event.target.as_deref() {
                    if inherited_lineage
                        .get(target)
                        .is_some_and(|files| files.iter().any(|name| name == file))
                    {
                        amendments.observe(event);
                    }
                }
            }
        }
        amendments
    }

    /// Every verified position event for this artifact (direct, inherited, or
    /// detached direct), in ledger append order.
    pub(super) fn position_events_indexed(&self) -> Vec<(usize, &'a JournalEvent)> {
        let mut indexed: Vec<(usize, &'a JournalEvent)> = self
            .blocks
            .iter()
            .filter(|entry| entry.block.kind == "position")
            .filter_map(|entry| entry.event_index.zip(entry.event))
            .chain(
                self.detached_events
                    .iter()
                    .copied()
                    .filter(|(_, event)| event.event == "position"),
            )
            .collect();
        indexed.sort_by_key(|(idx, _)| *idx);
        indexed.dedup_by_key(|(idx, _)| *idx);
        indexed
    }

    pub(super) fn unplaced_positions(&self) -> usize {
        self.blocks
            .iter()
            .filter(|entry| entry.block.kind == "position" && entry.event.is_none())
            .count()
    }

    pub(super) fn detached_positions(&self) -> usize {
        self.detached_events
            .iter()
            .filter(|(_, event)| event.event == "position")
            .count()
    }

    pub(super) fn position_event(&self, id: &str) -> Option<&'a JournalEvent> {
        self.blocks
            .iter()
            .find(|entry| entry.block.kind == "position" && entry.block.id.as_deref() == Some(id))
            .and_then(|entry| entry.event)
            .or_else(|| {
                self.detached_events
                    .iter()
                    .find(|(_, event)| {
                        event.event == "position" && event.position_id.as_deref() == Some(id)
                    })
                    .map(|(_, event)| *event)
            })
    }

    pub(super) fn has_position(&self, id: &str) -> bool {
        self.position_event(id).is_some()
    }

    pub(super) fn position_block_body(&self, id: &str) -> Option<&'a str> {
        self.blocks
            .iter()
            .find(|entry| entry.block.kind == "position" && entry.block.id.as_deref() == Some(id))
            .map(|entry| entry.canonical_body)
    }

    pub(super) fn position_blocks(
        &self,
        events: &[JournalEvent],
        filename: &str,
    ) -> Vec<PositionBlock> {
        self.blocks
            .iter()
            .filter(|entry| entry.block.kind == "position")
            .map(|entry| PositionBlock {
                id: entry.block.id.clone(),
                stance: block_stance_word(entry.canonical_body, events, filename)
                    .map_or(BlockStance::Unstated, parse_block_stance),
            })
            .collect()
    }
}

/// Strip one exact trailing transition footer line generated by `journal
/// transition` without `--body-file`.
pub(super) fn strip_trailing_footer<'a>(body: &'a str, footer: &str) -> &'a str {
    if body == footer {
        return "";
    }
    if let Some(prefix) = body.strip_suffix(footer) {
        if prefix.ends_with('\n') {
            return prefix.trim_end();
        }
    }
    body
}

/// Strip verified transition footers in reverse transition order (newest edge
/// first), at most once per edge.
pub(super) fn strip_chain_footers<'a>(
    mut body: &'a str,
    steps: &[VerifiedTransitionStep],
) -> &'a str {
    for step in steps {
        body = strip_trailing_footer(body, &step.footer);
    }
    body
}

/// Verify that `successor` was created by a single, completed, published kind
/// transition from an existing local predecessor (hot or cold), and read that
/// predecessor's body.
pub(super) fn verified_transition_step(
    dir: &Path,
    events: &[JournalEvent],
    successor: &str,
) -> Option<VerifiedTransitionStep> {
    let mut matching = events.iter().filter(|event| {
        event.known() && event.event == "transition" && event.file.as_deref() == Some(successor)
    });
    let event = matching.next()?;
    if matching.next().is_some() {
        return None;
    }
    let source = event.supersedes.as_deref()?;
    if source == successor
        || series::bare_artifact_kind(source).is_none()
        || series::bare_artifact_kind(successor).is_none()
    {
        return None;
    }
    if events
        .iter()
        .filter(|e| e.known() && e.event == "transition" && e.supersedes.as_deref() == Some(source))
        .count()
        != 1
    {
        return None;
    }
    if relocation(events, successor).is_some()
        || relocation(events, source).is_some()
        || !transition_paths_local(dir, successor)
        || ensure_storage_settled(dir, events, successor).is_err()
        || ensure_storage_settled(dir, events, source).is_err()
        || !event.creates_artifact(dir, events)
    {
        return None;
    }
    let expected_note = format!("transitioned to {successor}");
    let retired = active_consumptions(events, source).iter().any(|c| {
        c.event.outcome.as_deref() == Some(ConsumeOutcome::Superseded.as_str())
            && c.event.note.as_deref() == Some(expected_note.as_str())
    });
    if !retired {
        return None;
    }
    let source_path = artifact_body_path(dir, source)?;
    let source_body = std::fs::read_to_string(&source_path).ok()?;
    let (_, _, from_kind) = parse_artifact_name(source)?;
    let (_, _, to_kind) = parse_artifact_name(successor)?;
    let footer = format!("Transitioned from `{source}`: kind {from_kind} → {to_kind}.");
    Some(VerifiedTransitionStep {
        source: source.to_string(),
        source_body,
        footer,
    })
}

/// Walk verified completed transitions backward from `filename`, nearest
/// predecessor first.
pub(super) fn verified_transition_predecessors(
    dir: &Path,
    events: &[JournalEvent],
    filename: &str,
) -> Vec<VerifiedTransitionStep> {
    let mut steps = Vec::new();
    let mut visited = HashSet::from([filename.to_string()]);
    let mut current = filename.to_string();
    while let Some(step) = verified_transition_step(dir, events, &current) {
        if !visited.insert(step.source.clone()) {
            break;
        }
        current = step.source.clone();
        steps.push(step);
    }
    steps
}

/// Resolve direct position and evidence blocks on `filename` without walking
/// transition predecessors.
pub(super) fn resolve_direct_artifact_entries<'a>(
    events: &'a [JournalEvent],
    filename: &str,
    body: Option<&'a str>,
) -> ResolvedArtifactEntries<'a> {
    let direct_events: Vec<(usize, &'a JournalEvent)> = events
        .iter()
        .enumerate()
        .filter(|(_, event)| {
            event.known()
                && event.file.as_deref() == Some(filename)
                && matches!(event.event.as_str(), "position" | "evidence")
        })
        .collect();
    let raw_blocks = body
        .map(|text| artifact_entry_blocks(text, events, filename))
        .unwrap_or_default();

    let mut blocks: Vec<ResolvedEntryBlock<'a>> = Vec::with_capacity(raw_blocks.len());
    for block in raw_blocks {
        let direct = block.id.as_deref().and_then(|id| {
            direct_events
                .iter()
                .copied()
                .find(|(_, event)| event.event == block.kind && entry_id(event) == Some(id))
        });
        let canonical_body = block.body;
        blocks.push(ResolvedEntryBlock {
            block,
            canonical_body,
            event: direct.map(|(_, event)| event),
            event_index: direct.map(|(idx, _)| idx),
            lineage_files: Vec::new(),
        });
    }

    let detached_events = direct_events
        .into_iter()
        .filter(|(_, event)| {
            !blocks.iter().any(|entry| {
                entry.block.kind == event.event
                    && entry.block.id.is_some()
                    && entry.block.id.as_deref() == entry_id(event)
            })
        })
        .collect();

    ResolvedArtifactEntries {
        blocks,
        detached_events,
    }
}

/// Resolve every position and evidence block on `filename` to its verified
/// direct event or, when preserved verbatim across completed transitions, its
/// originating predecessor event.
pub(super) fn resolve_artifact_entries<'a>(
    dir: &Path,
    events: &'a [JournalEvent],
    filename: &str,
    body: Option<&'a str>,
) -> ResolvedArtifactEntries<'a> {
    let mut resolved = resolve_direct_artifact_entries(events, filename, body);
    let has_unmatched_with_id = resolved
        .blocks
        .iter()
        .any(|entry| entry.event.is_none() && entry.block.id.is_some());

    if has_unmatched_with_id {
        let steps = verified_transition_predecessors(dir, events, filename);
        if !steps.is_empty() {
            let step_blocks: Vec<Vec<ArtifactEntryBlock<'_>>> = steps
                .iter()
                .map(|step| artifact_entry_blocks(&step.source_body, events, &step.source))
                .collect();
            for entry in &mut resolved.blocks {
                if entry.event.is_some() {
                    continue;
                }
                let Some(id) = entry.block.id.as_deref() else {
                    continue;
                };
                let mut mid_bodies: Vec<&str> = Vec::new();
                for (step_idx, step) in steps.iter().enumerate() {
                    let Some(pred_block) = step_blocks[step_idx].iter().find(|candidate| {
                        candidate.kind == entry.block.kind
                            && candidate.id.as_deref() == Some(id)
                            && candidate.heading == entry.block.heading
                    }) else {
                        break;
                    };
                    if let Some((ev_idx, ev)) = events.iter().enumerate().find(|(_, event)| {
                        event.known()
                            && event.file.as_deref() == Some(step.source.as_str())
                            && event.event == entry.block.kind
                            && entry_id(event) == Some(id)
                    }) {
                        let canonical = strip_chain_footers(entry.block.body, &steps[..=step_idx]);
                        let intermediates_match =
                            mid_bodies.iter().enumerate().all(|(mid_idx, mid_body)| {
                                strip_chain_footers(mid_body, &steps[mid_idx + 1..=step_idx])
                                    == pred_block.body
                            });
                        if canonical == pred_block.body && intermediates_match {
                            entry.canonical_body = canonical;
                            entry.event = Some(ev);
                            entry.event_index = Some(ev_idx);
                            entry.lineage_files = steps[..=step_idx]
                                .iter()
                                .map(|s| s.source.clone())
                                .collect();
                        }
                        break;
                    }
                    mid_bodies.push(pred_block.body);
                }
            }
        }
    }

    resolved
}

/// Match both halves of each entry across all artifact kinds and storage tiers.
/// A tombstone whose body is still in the journal is an interrupted
/// relocation, and a redaction whose result the body does not hold is an
/// interrupted redaction; rerunning either command finishes it.
pub(super) fn inspect_relocations_and_redactions(
    hot: &Path,
    cold: &Path,
    events: &[JournalEvent],
    problems: &mut Vec<DoctorFinding>,
) -> Result<()> {
    let mut files: Vec<&str> = events
        .iter()
        .filter(|event| event.known() && matches!(event.event.as_str(), "relocated" | "redacted"))
        .filter_map(|event| event.file.as_deref())
        .collect();
    files.sort();
    files.dedup();
    for file in files {
        if relocation(events, file).is_some() {
            if [
                hot.join(file),
                cold.join(file),
                transition_body_path(hot, file),
            ]
            .iter()
            .any(|path| path.exists())
            {
                problems.push(DoctorFinding {
                    code: "relocated-body-present",
                    detail: format!("{file}: rerun `arc journal relocate` to finish removing it"),
                });
            }
            continue;
        }
        let Some(last) = events
            .iter()
            .rev()
            .filter(|event| event.known() && event.file.as_deref() == Some(file))
            .find_map(JournalEvent::redaction)
        else {
            continue;
        };
        let Some(path) = artifact_body_path(hot, file) else {
            continue;
        };
        if body_digest(&path)? == last.before {
            problems.push(DoctorFinding {
                code: "unapplied-redaction",
                detail: format!("{file}: rerun `arc journal redact` to finish rewriting it"),
            });
        }
    }
    Ok(())
}

pub(super) fn inspect_entry_blocks(
    hot: &Path,
    cold: &Path,
    events: &[JournalEvent],
    problems: &mut Vec<DoctorFinding>,
) -> Result<()> {
    relations::inspect(hot, events, problems);
    if let Err(error) = check_evidence_keys(events) {
        problems.push(DoctorFinding {
            code: "ambiguous-evidence-receipt",
            detail: error.to_string(),
        });
    }
    let mut files = BTreeSet::new();
    for dir in [hot, cold] {
        if !dir.is_dir() {
            continue;
        }
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let file = entry.file_name().to_string_lossy().into_owned();
            if entry.file_type()?.is_file() && parse_artifact_name(&file).is_some() {
                files.insert(file);
            }
        }
    }
    for event in events
        .iter()
        .filter(|event| event.known() && matches!(event.event.as_str(), "position" | "evidence"))
    {
        if let Some(file) = event.file.as_ref() {
            files.insert(file.clone());
        }
    }
    // A relocated artifact's entries left with its body.
    files.retain(|file| relocation(events, file).is_none());
    for file in files {
        let body = artifact_body_path(hot, &file)
            .map(std::fs::read_to_string)
            .transpose()?;
        let resolved = resolve_artifact_entries(hot, events, &file, body.as_deref());
        if let Some(text) = &body {
            if let Err(error) = check_evidence_blocks_with_resolved(text, events, &file, &resolved)
            {
                problems.push(DoctorFinding {
                    code: "invalid-evidence-receipt",
                    detail: format!("{error:#}"),
                });
            }
        }
        for entry in &resolved.blocks {
            if entry.event.is_none() {
                problems.push(DoctorFinding {
                    code: if entry.block.kind == "evidence" {
                        "unrecorded-evidence-block"
                    } else {
                        "unrecorded-position-block"
                    },
                    detail: format!(
                        "{file}: {}",
                        entry.block.id.as_deref().unwrap_or(entry.block.heading)
                    ),
                });
            }
        }
        for (_, event) in &resolved.detached_events {
            problems.push(DoctorFinding {
                code: if event.event == "evidence" {
                    "detached-evidence-event"
                } else {
                    "detached-position-event"
                },
                detail: format!(
                    "{file}: {}",
                    entry_id(event).unwrap_or("entry without an ID")
                ),
            });
        }
    }
    Ok(())
}

pub(super) fn structured_entries(
    kind: &str,
    resolved: &ResolvedArtifactEntries<'_>,
    events: &[JournalEvent],
    file: &str,
    amendments: &Amendments,
) -> Vec<serde_json::Value> {
    let describe = |block: Option<(&ArtifactEntryBlock<'_>, &str)>,
                    event: Option<&JournalEvent>| {
        let id = block
            .and_then(|(block, _)| block.id.as_deref())
            .or_else(|| event.and_then(entry_id));
        let field = |name, value| id.map_or(value, |id| amendments.field(id, name, value));
        let stance = block.and_then(|(_, body)| block_stance_word(body, events, file));
        let mut value = serde_json::json!({
            "id": id,
            "heading": block.map(|(block, _)| block.heading),
            "body": block.map(|(_, body)| body),
            "recorded_by": event.map(RecordedIdentity::from),
            "actor": field("actor", event.and_then(|event| event.actor.as_deref())),
            "model": field("model", event.and_then(|event| event.model.as_deref())),
            "retracted": id.is_some_and(|id| amendments.is_retracted(id)),
        });
        if kind == "evidence" {
            if let Some(event) = event.filter(|e| e.deployment.is_some()) {
                value["deployment_receipt"] = deployment::describe(event, events);
            }
            if let Some(event) = event.filter(|e| e.relation.is_some()) {
                value["link"] = relations::describe(event, events);
            }
            if let Some(event) = event.filter(|event| event.source.is_some()) {
                value["source"] = serde_json::json!(event.source);
                if let Some(key) = &event.item_key {
                    value["item_key"] = serde_json::json!(key);
                }
            }
            value["title"] = serde_json::json!(field(
                "title",
                event.and_then(|event| event.title.as_deref())
            ));
        }
        if kind == "position" {
            value["stance"] = serde_json::json!(field(
                "stance",
                stance.or_else(|| event.and_then(|event| event.stance.as_deref()))
            ));
            value["option"] = serde_json::json!(field(
                "option",
                event.and_then(|event| event.option.as_deref())
            ));
            value["ref"] = serde_json::json!(field(
                "ref",
                event.and_then(|event| event.reference.as_deref())
            ));
            value["question_id"] =
                serde_json::json!(event.and_then(|event| event.question_id.as_deref()));
            if let Some(accepted) = event.and_then(|event| event.accepts.as_deref()) {
                value["accepts"] = serde_json::json!(accepted);
                value["accepts_revision"] =
                    serde_json::json!(event.and_then(|event| event.accepts_revision.as_deref()));
            }
        }
        value
    };
    let mut entries: Vec<_> = resolved
        .blocks
        .iter()
        .filter(|entry| entry.block.kind == kind)
        .map(|entry| describe(Some((&entry.block, entry.canonical_body)), entry.event))
        .collect();
    entries.extend(
        resolved
            .detached_events
            .iter()
            .filter(|(_, event)| event.event == kind)
            .map(|(_, event)| describe(None, Some(*event))),
    );
    entries
}
