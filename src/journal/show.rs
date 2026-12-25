use super::*;

/// Read what an address names: one artifact from hot storage or its cold
/// archive, or one entry inside it. An unqualified argument that is neither a
/// filename nor an entry ID is a topic, read as its newest live artifact.
pub(super) fn show(ctx: &Ctx, argument: &str, json: bool) -> Result<i32> {
    let Some(address) = JournalAddress::parse(argument)? else {
        return show_topic(ctx, argument, json);
    };
    match (address.file.as_deref(), address.entry.as_deref()) {
        (_, Some(id)) => show_entry(ctx, &address, id, json),
        (Some(file), None) => {
            let location = match address.journal {
                AddressJournal::Own => locate_artifact(ctx, file)?,
                _ => {
                    let (hot, foreign) = address.locate(ctx)?;
                    ArtifactLocation {
                        hot,
                        file: file.to_string(),
                        foreign,
                    }
                }
            };
            show_artifact(&location, json)
        }
        (None, None) => bail!("{argument:?} names neither an artifact nor an entry"),
    }
}

pub(super) fn show_topic(ctx: &Ctx, topic: &str, json: bool) -> Result<i32> {
    // Somebody holding a topic rather than a filename is one command from
    // the answer, so the error names it. Teaching the grammar and stopping
    // leaves the caller to guess which verb takes the other shape.
    if valid_topic(topic) {
        if let Some(newest) = newest_live_under(ctx, topic)? {
            return show(ctx, &newest, json);
        }
        bail!(
            "no live artifact under topic {topic:?}\n\
             tip: `arc journal show --latest {topic}` also searches the cold archive, \
             `arc journal list` browses them all"
        );
    }
    bail!("{topic:?} is not a journal artifact name (<timestamp>-<topic>-<kind>.md)");
}

pub(super) fn show_artifact(location: &ArtifactLocation, json: bool) -> Result<i32> {
    let filename = location.file.as_str();
    let body = read_located_body(location)?;
    let events = read_events(&location.hot)?;
    if json {
        let metadata = planner_metadata(&body, &events, filename);
        let recorded = recorded_identity(&events, filename);
        let resolved = resolve_artifact_entries(&location.hot, &events, filename, Some(&body));
        let amendments = resolved.effective_amendments(&events, filename);
        let attachment_rows: Vec<serde_json::Value> =
            attachments::referenced_for_artifact(&body, &events, filename)
                .into_iter()
                .map(|id| match attachments::read_verified(&location.hot, &id) {
                    attachments::ReadOutcome::Available { bytes, .. } => serde_json::json!({
                        "path": id.rel_path(),
                        "sha256": id.digest(),
                        "media_type": id.format.media_type(),
                        "bytes": bytes.len(),
                        "status": "available",
                    }),
                    attachments::ReadOutcome::Missing => serde_json::json!({
                        "path": id.rel_path(),
                        "sha256": id.digest(),
                        "media_type": id.format.media_type(),
                        "bytes": null,
                        "status": "missing",
                    }),
                    attachments::ReadOutcome::Corrupt(reason) => serde_json::json!({
                        "path": id.rel_path(),
                        "sha256": id.digest(),
                        "media_type": id.format.media_type(),
                        "bytes": null,
                        "status": "corrupt",
                        "error": reason,
                    }),
                })
                .collect();
        let decision_basis =
            derive_decision_basis_view(&location.hot, &events, filename).or_else(|| {
                standing_consumption(&events, filename).and_then(|event| {
                    derive_consumption_decision_basis_view(&location.hot, &events, event)
                })
            });
        let mut payload = serde_json::json!({
            "schema": "arc-journal-artifact/3",
            "cited_by": relations::backlinks(&events,filename,None),
            "file": filename,
            "body": body,
            "attachments": attachment_rows,
            "positions": structured_entries("position", &resolved, &events, filename, &amendments),
            "evidence": structured_entries("evidence", &resolved, &events, filename, &amendments),
            "corrections": amendment_events(&events, filename).into_iter()
                .filter(|event| event.event == "correction").collect::<Vec<_>>(),
            "retractions": amendment_events(&events, filename).into_iter()
                .filter(|event| event.event == "retraction").collect::<Vec<_>>(),
            "planners": metadata.planners,
            "planner_status": metadata.status,
            "planner_correction_event": metadata.correction_event,
            "planner_sources": {"headers": metadata.headers, "recorded": metadata.recorded},
            "recorded_by": recorded,
        });
        if let Some(basis) = decision_basis {
            payload["decision_basis"] = serde_json::to_value(basis)?;
        }
        let is_hot = location.hot.join(filename).is_file();
        if is_hot {
            if let Some((_, _, kind)) = parse_artifact_name(filename) {
                if let Some(park) = park_info(&events, filename, &kind) {
                    payload["parked"] = serde_json::to_value(park)?;
                }
            }
        }
        println!("{}", serde_json::to_string_pretty(&payload)?);
        return Ok(0);
    }
    // Where the artifact came from is arc's record about it, not a line of the
    // Markdown anybody wrote, so it goes to the diagnostic stream: stdout stays
    // the body verbatim and `journal show <file> > <file>` still round-trips.
    for source in artifact_sources(&events, filename) {
        eprintln!(
            "source: {}{}",
            source.source.spec(),
            source
                .item_key
                .map(|key| format!(" item-key={key}"))
                .unwrap_or_default()
        );
    }
    if let Some(basis) =
        derive_decision_basis_view(&location.hot, &events, filename).or_else(|| {
            standing_consumption(&events, filename).and_then(|event| {
                derive_consumption_decision_basis_view(&location.hot, &events, event)
            })
        })
    {
        for line in format_decision_basis_lines(&basis) {
            eprintln!("{line}");
        }
    }
    print!("{body}");
    Ok(0)
}

/// Read one entry: the sections its ID heads, verbatim on stdout, with where
/// it lives and the amendments in force on stderr.
pub(super) fn show_entry(ctx: &Ctx, address: &JournalAddress, id: &str, json: bool) -> Result<i32> {
    let (hot, _) = address.locate(ctx)?;
    let events = read_events(&hot)?;
    let Some(recording) = recorded_entry(&events, id) else {
        let qualified = !matches!(address.journal, AddressJournal::Own);
        return Err(missing_entry(&hot, qualified, id));
    };
    let Some(file) = recording.file.clone() else {
        bail!("the event recording {id} names no artifact");
    };
    if let Some(named) = address.file.as_deref().filter(|named| *named != file) {
        bail!(
            "{id} is recorded on {file}, not {named}; read it as {}{id}",
            address.prefix()
        );
    }
    if let Some(refusal) = relocated_refusal(&hot, &file) {
        return Err(refusal);
    }
    ensure_storage_settled(&hot, &events, &file)?;
    let Some(path) = artifact_body_path(&hot, &file) else {
        bail!(
            "{file}, which records {id}, is in neither {} nor its cold archive",
            hot.display()
        );
    };
    let storage = if path.parent() == Some(hot.as_path()) {
        "hot"
    } else {
        "cold"
    };
    let body = std::fs::read_to_string(&path)
        .with_context(|| format!("cannot read {}", path.display()))?;
    let sections = entry_sections(&body, &events, &file, id);
    if sections.is_empty() {
        bail!(
            "{file} records {id}, but no section of its body is headed by it; \
             `arc journal doctor` reports the detached entry"
        );
    }
    let text = sections.join("\n\n");
    let amendments = Amendments::collect(&events, &file);
    let retraction = amendments.retraction(id);
    if json {
        let kind = entry_id_kind(id).unwrap_or_default();
        let entry = matches!(kind, "position" | "evidence")
            .then(|| {
                let resolved = resolve_artifact_entries(&hot, &events, &file, Some(&body));
                structured_entries(kind, &resolved, &events, &file, &amendments)
                    .into_iter()
                    .find(|entry| entry["id"] == id)
            })
            .flatten();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "schema": "arc-journal-entry/1",
                "cited_by": relations::backlinks(&events,&file,Some(id)),
                "address": format!("{}{id}", address.prefix()),
                "journal": hot.display().to_string(),
                "file": file,
                "storage": storage,
                "id": id,
                "kind": kind,
                "text": text,
                "recorded_by": RecordedIdentity::from(recording),
                "corrected": amendments.corrected_fields(id).into_iter()
                    .map(|(field, value)| serde_json::json!({"field": field, "value": value}))
                    .collect::<Vec<_>>(),
                "retracted": retraction.is_some(),
                "retraction_note": retraction,
                "entry": entry,
            }))?
        );
        return Ok(0);
    }
    let tier = if storage == "hot" {
        ""
    } else {
        ", cold archive"
    };
    eprintln!("entry: {id} in {file}{tier}");
    for (field, value) in amendments.corrected_fields(id) {
        eprintln!("corrected: {field} = {value}");
    }
    if let Some(note) = retraction {
        eprintln!("retracted: {note}");
    }
    println!("{text}");
    Ok(0)
}

#[derive(Serialize)]
pub(super) struct LatestArtifact {
    schema: &'static str,
    file: String,
    dir: String,
    storage: &'static str,
    timestamp: String,
    topic: String,
    kind: String,
    heading: Option<String>,
    consumed: Option<String>,
    body: String,
}

/// One artifact a `latest` lookup could answer with.
#[derive(Clone)]
pub(super) struct LatestCandidate {
    name: String,
    timestamp: String,
    kind: String,
}

/// The candidate a `latest` lookup answers with.
///
/// The newest timestamp wins across seconds. Inside one second filename order
/// cannot decide: the numeric suffix that keeps two artifacts apart sorts
/// before the bare name, so descending order reaches the earlier artifact
/// first. The event log decides instead. A transition records the artifact it
/// superseded, so the one candidate no event supersedes is the end of its
/// chain and answers the lookup; where the relation leaves more than one, or
/// none, the order the events filed the artifacts in decides. Artifacts no
/// event names keep the filename order, and a suffix is never an ordering of
/// its own.
pub(super) fn latest_candidate(
    candidates: &[LatestCandidate],
    events: &[JournalEvent],
) -> Option<LatestCandidate> {
    let newest = candidates
        .iter()
        .map(|candidate| candidate.timestamp.as_str())
        .max()?;
    let same_second: Vec<&LatestCandidate> = candidates
        .iter()
        .filter(|candidate| candidate.timestamp == newest)
        .collect();
    if let [only] = same_second.as_slice() {
        return Some((*only).clone());
    }
    // A candidate no recorded transition supersedes is the end of its chain.
    // The check crosses kinds: the artifact that superseded an older plan is
    // what makes the newer plan terminal.
    let superseded = |name: &str| {
        events
            .iter()
            .any(|event| event.supersedes.as_deref() == Some(name))
    };
    let terminals: Vec<&LatestCandidate> = same_second
        .iter()
        .copied()
        .filter(|candidate| !superseded(&candidate.name))
        .collect();
    if let [terminal] = terminals.as_slice() {
        return Some((*terminal).clone());
    }
    // Recording order decides. An artifact no event names keeps the filename
    // order, which is the order the candidates arrive in.
    let mut best: Option<&LatestCandidate> = None;
    let mut best_rank = 0;
    for candidate in same_second {
        let rank = events
            .iter()
            .position(|event| event.file.as_deref() == Some(candidate.name.as_str()))
            .map(|index| index + 1)
            .unwrap_or(0);
        if best.is_none() || rank > best_rank {
            best = Some(candidate);
            best_rank = rank;
        }
    }
    best.cloned()
}

/// Resolve the newest artifact under one topic. Hot storage is searched
/// before the cold archive and a hot match wins outright: an archived
/// artifact is by definition older work, so a newer archived stamp would
/// still be the wrong answer for "where did this topic get to".
pub(super) fn latest(ctx: &Ctx, topic: &str, kind: Option<&str>, json: bool) -> Result<i32> {
    let hot = resolve_dir(&ctx.cwd)?;
    let cold = archive_dir(&hot);
    let events = read_events(&hot)?;

    for (dir, storage) in [(&hot, "hot"), (&cold, "cold")] {
        let candidates = topic_candidates(dir, topic, kind)?;
        let Some(found) = latest_candidate(&candidates, &events) else {
            continue;
        };
        let path = dir.join(&found.name);
        let body = read_to_string_nofollow(&path)?;
        if !json {
            print!("{body}");
            return Ok(0);
        }
        let resolved = LatestArtifact {
            schema: "arc-journal-latest/1",
            heading: amended_heading_from_body(&Amendments::collect(&events, &found.name), &body),
            consumed: consumption(&events, &found.name),
            file: found.name,
            dir: dir.display().to_string(),
            storage,
            timestamp: found.timestamp,
            topic: topic.to_string(),
            kind: found.kind,
            body,
        };
        println!("{}", serde_json::to_string_pretty(&resolved)?);
        return Ok(0);
    }

    match kind {
        Some(kind) => bail!(
            "no {kind} artifact under topic {topic:?} in {} or its cold archive",
            hot.display()
        ),
        None => bail!(
            "no artifact under topic {topic:?} in {} or its cold archive",
            hot.display()
        ),
    }
}

/// The artifacts in `dir` under `topic`, of `kind` when one is named.
pub(super) fn topic_candidates(
    dir: &Path,
    topic: &str,
    kind: Option<&str>,
) -> Result<Vec<LatestCandidate>> {
    Ok(sorted_artifact_names(dir)?
        .into_iter()
        .filter_map(|name| {
            let (timestamp, file_topic, file_kind) = parse_artifact_name(&name)?;
            (file_topic == topic && kind.is_none_or(|selected| file_kind == selected)).then_some(
                LatestCandidate {
                    name,
                    timestamp,
                    kind: file_kind,
                },
            )
        })
        .collect())
}

/// The newest live artifact under `topic`, said on stderr so a caller who
/// named a topic knows which artifact answered and how many there are.
pub(super) fn newest_live_under(ctx: &Ctx, topic: &str) -> Result<Option<String>> {
    let hot = resolve_dir(&ctx.cwd)?;
    let candidates = topic_candidates(&hot, topic, None)?;
    let Some(found) = latest_candidate(&candidates, &read_events(&hot)?) else {
        return Ok(None);
    };
    eprintln!(
        "showing {}, the newest of {} live artifact(s) under topic {topic:?}; \
         `arc journal list` names them all",
        found.name,
        candidates.len()
    );
    Ok(Some(found.name))
}
