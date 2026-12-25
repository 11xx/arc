use super::*;

/// File a feature request: the `arc fr` alias for
/// `arc journal feature-request`. The alias exists because a proposal nobody
/// can find the verb for is a proposal that gets written into a transcript
/// instead of the journal. It forwards strictly, so the contract has one
/// owner and the alias can never drift from it.
pub fn feature_request(ctx: &Ctx, write: KindWrite) -> Result<i32> {
    write_kind(ctx, JournalKind::FeatureRequest, write)
}

/// Inputs for filing a feedback report into a target project's journal.
pub(crate) struct FeedbackWrite<'a> {
    pub(crate) dir: &'a Path,
    pub(crate) anchor: Option<&'a Path>,
    pub(crate) body_file: Option<&'a str>,
    pub(crate) key: Option<&'a str>,
    pub(crate) title: Option<&'a str>,
    pub(crate) route: Option<FeedbackRoute>,
    pub(crate) scaffold: Option<&'a str>,
    pub(crate) no_scaffold: bool,
    pub(crate) source: &'a SourceArgs,
}

/// Outcome of a feedback write: a new artifact, evidence appended to an open
/// artifact matching `--key`, or an idempotent hit on `(source, item_key)`.
pub(crate) enum FeedbackOutcome {
    Created {
        file: String,
        path: PathBuf,
        key: String,
        route: String,
    },
    Appended {
        file: String,
        path: PathBuf,
        key: String,
        route: Option<String>,
        evidence_id: String,
    },
    Existing {
        summary: String,
    },
}

/// One open feedback report in a project's journal, for `arc feedback --list`.
#[derive(Clone, Serialize)]
pub(crate) struct FeedbackListRow {
    pub(crate) key: String,
    pub(crate) file: String,
    pub(crate) title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) route: Option<String>,
    pub(crate) evidence_count: usize,
    pub(crate) filed_at: Option<String>,
}

/// Derive a kebab-case topic slug from a human title when `--key` is omitted.
pub(super) fn slugify_feedback_topic(title: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = true;
    for ch in title.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_lowercase() || lower.is_ascii_digit() {
            slug.push(lower);
            last_dash = false;
        } else if !last_dash {
            slug.push('-');
            last_dash = true;
        }
        if slug.len() >= 48 {
            break;
        }
    }
    let trimmed = slug.trim_matches('-');
    if trimmed.is_empty() {
        "report".to_string()
    } else {
        trimmed.to_string()
    }
}

/// The dedup key recorded on a feedback artifact, if any event carried one.
pub(super) fn artifact_feedback_key(events: &[JournalEvent], filename: &str) -> Option<String> {
    events
        .iter()
        .filter(|event| event.known() && event.file.as_deref() == Some(filename))
        .find_map(|event| event.feedback_key.clone())
}

/// The latest routing classification recorded on a feedback artifact.
pub(super) fn artifact_feedback_route(events: &[JournalEvent], filename: &str) -> Option<String> {
    events
        .iter()
        .rev()
        .filter(|event| event.known() && event.file.as_deref() == Some(filename))
        .find_map(|event| event.feedback_route.clone())
}

/// Count recorded `evidence` blocks on an artifact.
pub(super) fn artifact_evidence_count(events: &[JournalEvent], filename: &str) -> usize {
    events
        .iter()
        .filter(|event| {
            event.known() && event.event == "evidence" && event.file.as_deref() == Some(filename)
        })
        .count()
}

/// Whether a hot `feedback` artifact is open and eligible for the feedback
/// queue (`arc feedback --list` and `--key` dedup), matching `arc journal open`
/// eligibility: unconsumed, unpinned, settled (not a pending transition), and
/// not relocated.
pub(super) fn is_open_feedback_eligible(
    dir: &Path,
    events: &[JournalEvent],
    pinned: &BTreeSet<String>,
    filename: &str,
) -> bool {
    !is_consumed(events, filename)
        && !pinned.contains(filename)
        && !pending_transition(dir, events, filename)
        && relocation(events, filename).is_none()
}

/// Find the newest open, eligible feedback artifact in `dir` matching `key`.
///
/// An explicit `feedback_key` match always wins over a filename-topic fallback
/// so a newer unkeyed report whose derived topic happens to match `key` never
/// steals appends from an explicitly keyed report.
pub(super) fn find_open_feedback_by_key(
    dir: &Path,
    events: &[JournalEvent],
    key: &str,
) -> Result<Option<(String, String)>> {
    let pinned = pins::pinned_files(events);
    let mut topic_fallback: Option<(String, String)> = None;
    for name in sorted_artifact_names(dir)? {
        let Some((_, topic, kind)) = parse_artifact_name(&name) else {
            continue;
        };
        if kind != FEEDBACK_KIND {
            continue;
        }
        if !is_open_feedback_eligible(dir, events, &pinned, &name) {
            continue;
        }
        let recorded_key = artifact_feedback_key(events, &name);
        if recorded_key.as_deref() == Some(key) {
            return Ok(Some((name, topic)));
        }
        if recorded_key.is_none() && topic == key && topic_fallback.is_none() {
            topic_fallback = Some((name, topic));
        }
    }
    Ok(topic_fallback)
}

/// List open, eligible feedback reports in `dir`, newest first.
pub(crate) fn feedback_list(dir: &Path) -> Result<Vec<FeedbackListRow>> {
    let events = read_events(dir)?;
    let pinned = pins::pinned_files(&events);
    let mut rows = Vec::new();
    for name in sorted_artifact_names(dir)? {
        let Some((ts, topic, kind)) = parse_artifact_name(&name) else {
            continue;
        };
        if kind != FEEDBACK_KIND {
            continue;
        }
        if !is_open_feedback_eligible(dir, &events, &pinned, &name) {
            continue;
        }
        let key = artifact_feedback_key(&events, &name).unwrap_or_else(|| topic.clone());
        let route = artifact_feedback_route(&events, &name);
        let evidence_count = artifact_evidence_count(&events, &name);
        let title = amended_heading(&events, dir, &name)
            .map(|heading| heading.trim_start_matches('#').trim().to_string())
            .filter(|heading| !heading.is_empty())
            .unwrap_or_else(|| heading_from_topic(&topic));
        rows.push(FeedbackListRow {
            key,
            file: name,
            title,
            route,
            evidence_count,
            filed_at: filed_at_of(&ts),
        });
    }
    Ok(rows)
}

/// Maximum byte length of a feedback `--key`, leaving room for the timestamp
/// prefix, `-feedback`, numeric disambiguation suffix, and `.md` extension
/// within standard filesystem filename limits (`NAME_MAX` = 255).
pub(super) const MAX_FEEDBACK_KEY_BYTES: usize = 200;

/// Maximum byte length of a journal artifact filename before publishing a
/// durable transaction intent.
pub(super) const MAX_ARTIFACT_FILENAME_BYTES: usize = 255;

/// File a feedback report into `write.dir`, deduplicating across sessions when
/// `--key` matches an open feedback item in that journal.
pub(crate) fn feedback_file(ctx: &Ctx, write: &FeedbackWrite<'_>) -> Result<FeedbackOutcome> {
    if let Some(key) = write.key {
        if !valid_topic(key) {
            bail!("--key {key:?} is not kebab-case-safe (use lowercase a-z, 0-9, single hyphens)");
        }
        if key.len() > MAX_FEEDBACK_KEY_BYTES {
            bail!(
                "--key is too long ({} bytes; maximum is {MAX_FEEDBACK_KEY_BYTES} bytes)",
                key.len()
            );
        }
    }
    let (source, item_key) = declared_source(write.source)?;
    if write.dir.is_dir() {
        if let Some(existing) = already_recorded(
            &read_events(write.dir)?,
            source.as_ref(),
            item_key.as_deref(),
        ) {
            return Ok(FeedbackOutcome::Existing { summary: existing });
        }
    }
    let scaffold_name = match (write.scaffold, write.no_scaffold) {
        (Some(name), _) => Some(name),
        (None, true) => None,
        (None, false) => Some("feedback"),
    };
    let template_dir = write.anchor.filter(|path| path.is_dir());
    let template = match scaffold_name {
        Some(name) => {
            let raw = crate::commands::scaffold::resolve_in(template_dir, name)?;
            crate::commands::scaffold::parse(&raw)
                .with_context(|| format!("invalid scaffold {name:?}"))?
                .body
        }
        None => String::new(),
    };
    let content = match write.body_file {
        Some(source) => read_body_verbatim(source)?,
        None => String::new(),
    };

    let _transition = lock_journal_transition(write.dir)?;
    let events = read_events(write.dir)?;
    if let Some(existing) = already_recorded(&events, source.as_ref(), item_key.as_deref()) {
        return Ok(FeedbackOutcome::Existing { summary: existing });
    }

    if let Some(key) = write.key {
        if let Some((existing_file, existing_topic)) =
            find_open_feedback_by_key(write.dir, &events, key)?
        {
            ensure_storage_settled(write.dir, &events, &existing_file)?;
            let block_title = write.title.map(block_title).transpose()?;
            let mut scan = EntryScan::after_recorded(&events, &existing_file);
            for line in content.lines() {
                if !quoted_entry_line(line, &mut scan, &events, &existing_file)
                    && is_position_heading(line)
                {
                    bail!(
                        "feedback evidence cannot contain a structural position heading; \
                         quote the example or use journal position"
                    );
                }
            }
            if content.trim().is_empty() {
                bail!(
                    "feedback key {key:?} matches open item {existing_file}; \
                     pass --body-file to append evidence"
                );
            }

            let now = Utc::now();
            let ts = now.to_rfc3339_opts(SecondsFormat::Secs, true);
            let evidence_id = format!("evd-{}", ulid::Ulid::new().to_string().to_ascii_lowercase());
            let (harness, _) = identity(ctx);
            let heading = format!(
                "### Evidence {evidence_id} ({}){}",
                heading_stamp(attribution(ctx, harness.as_deref()), &ts),
                block_title
                    .as_deref()
                    .map(|title| format!(": {title}"))
                    .unwrap_or_default()
            );
            let path = write.dir.join(&existing_file);
            let existing_body = read_to_string_nofollow(&path)?;
            let existing_digest = crate::journal_exchange::body_digest(&existing_body);
            let new_body = format!("{existing_body}{}", block_bytes(&heading, &content));

            let mut event = JournalEvent::base(ctx, now, &existing_topic, "evidence");
            event.file = Some(existing_file.clone());
            event.title = block_title;
            event.evidence_id = Some(evidence_id.clone());
            event.storage_at_write = Some("hot".to_string());
            event.source = source;
            event.item_key = item_key;
            event.feedback_key = Some(key.to_string());
            event.feedback_route = write.route.map(|r| r.as_str().to_string());
            commit_body_and_event(
                ctx,
                write.dir,
                &existing_file,
                Some(existing_digest),
                new_body,
                &event,
                &[],
            )?;

            let route = write
                .route
                .map(|r| r.as_str().to_string())
                .or_else(|| artifact_feedback_route(&events, &existing_file));
            return Ok(FeedbackOutcome::Appended {
                file: existing_file,
                path,
                key: key.to_string(),
                route,
                evidence_id,
            });
        }
    }

    let topic = match (write.key, write.title) {
        (Some(key), _) => key.to_string(),
        (None, Some(title)) => slugify_feedback_topic(title),
        (None, None) => "report".to_string(),
    };
    let route = write.route.unwrap_or(FeedbackRoute::Local);
    let body = scaffolded(&template, &content);
    if body.trim().is_empty() && write.title.is_none_or(|t| t.trim().is_empty()) {
        bail!("nothing to record: pass --body-file, --scaffold, or --title");
    }

    let now = Utc::now();
    let stamp = now.format("%Y%m%dT%H%M%SZ").to_string();
    let filename =
        allocate_artifact_name(write.dir, &format!("{stamp}-{topic}-{FEEDBACK_KIND}.md"))?;
    let path = write.dir.join(&filename);
    let contents = headed(&topic, write.title, None, &body)?;

    let mut event = JournalEvent::base(ctx, now, &topic, "note");
    event.file = Some(filename.clone());
    event.title = write.title.map(str::to_string);
    event.source = source;
    event.item_key = item_key;
    event.feedback_key = write.key.map(str::to_string);
    event.feedback_route = Some(route.as_str().to_string());

    commit_body_and_event(ctx, write.dir, &filename, None, contents, &event, &[])?;

    Ok(FeedbackOutcome::Created {
        file: filename,
        path,
        key: write.key.map(str::to_string).unwrap_or(topic),
        route: route.as_str().to_string(),
    })
}
