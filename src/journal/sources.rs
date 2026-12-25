use super::*;

/// Record a further source, a recorded session or an intake item, as evidence
/// behind an existing artifact.
///
/// One item can be evidenced by several sources, and the append is explicit
/// because nothing may attach a source by inferring one from prose. The
/// artifact's body is never touched: the reference is an event, and an artifact
/// that has been consumed still accepts one, since where a record came from
/// stays worth knowing after the work it described is discharged.
pub(super) fn source_attach(
    ctx: &Ctx,
    filename: &str,
    source: &str,
    item_key: Option<&str>,
) -> Result<i32> {
    let declared = SourceArgs {
        source: Some(source.to_string()),
        item_key: item_key.map(str::to_string),
    };
    let (source, item_key) = declared_source(&declared)?;
    let source = source.context("source-attach needs a source reference")?;
    let (dir, _, topic) = open_artifact_for_amendment(ctx, filename)?;
    let _transition = lock_journal_transition(&dir)?;
    let events = read_events(&dir)?;
    if let Some(existing) = already_recorded(&events, Some(&source), item_key.as_deref()) {
        println!("{existing}");
        return Ok(0);
    }
    let mut event = JournalEvent::base(ctx, Utc::now(), &topic, "source-attach");
    event.file = Some(filename.to_string());
    event.source = Some(source);
    event.item_key = item_key;
    append_event(ctx, &dir, &event)?;
    println!("attached: {filename}");
    Ok(0)
}

/// One source behind one artifact: a recorded session or an intake item.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct ArtifactSource {
    #[serde(flatten)]
    pub(super) source: SourceRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) item_key: Option<String>,
}

/// Every source an artifact was distilled from, in the order they were
/// recorded. An artifact authored here carries none.
pub(super) fn artifact_sources(events: &[JournalEvent], filename: &str) -> Vec<ArtifactSource> {
    events
        .iter()
        .filter(|event| event.file.as_deref() == Some(filename))
        .filter_map(|event| {
            event.source.as_ref().map(|source| ArtifactSource {
                source: source.clone(),
                item_key: event.item_key.clone(),
            })
        })
        .collect()
}

/// The sources on a queue row: absent rather than empty, so a row for an item
/// authored here carries no field at all.
pub(super) fn queue_sources(
    events: &[JournalEvent],
    filename: &str,
) -> Option<Vec<ArtifactSource>> {
    let sources = artifact_sources(events, filename);
    (!sources.is_empty()).then_some(sources)
}

#[derive(Serialize)]
pub(super) struct SourceItemEvent {
    ts: String,
    event: String,
    topic: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    file: Option<String>,
    source: SourceRef,
    #[serde(skip_serializing_if = "Option::is_none")]
    evidence_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    recorded_by: Option<RecordedIdentity>,
    #[serde(skip_serializing_if = "Option::is_none")]
    link: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    deployment_receipt: Option<serde_json::Value>,
}

#[derive(Serialize)]
pub(super) struct SourceItem {
    /// Absent on a write that declared a source without naming an item inside
    /// it. Such a write is still reported: a source arc recorded and could not
    /// list back would send the next scan to distil it again.
    #[serde(skip_serializing_if = "Option::is_none")]
    item_key: Option<String>,
    disposition: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    file: Option<String>,
    events: Vec<SourceItemEvent>,
}

/// The origin `journal source` answers for: a recording, or an intake item.
#[derive(Serialize)]
#[serde(untagged)]
pub(super) enum SourceOrigin {
    Session { harness: String, session: String },
    Intake(IntakeSource),
}

impl SourceOrigin {
    /// Whether a recorded reference names this origin.
    fn holds(&self, source: &SourceRef) -> bool {
        match (self, source) {
            (Self::Session { harness, session }, _) => {
                source.recording() == Some((harness.as_str(), session.as_str()))
            }
            (Self::Intake(origin), SourceRef::Intake(recorded)) => origin == recorded,
            (Self::Intake(_), SourceRef::Session(_)) => false,
        }
    }

    fn label(&self) -> String {
        match self {
            Self::Session { harness, session } => format!("{harness}/{session}"),
            Self::Intake(origin) => format!("intake={} item={}", origin.intake, origin.item),
        }
    }
}

#[derive(Serialize)]
pub(super) struct SourceReport<'a> {
    schema: &'static str,
    #[serde(flatten)]
    origin: &'a SourceOrigin,
    items: Vec<SourceItem>,
}

/// What one recording or intake item has already produced in this journal.
///
/// Derived from the event log rather than a store of its own: the events
/// already carry every reference and every disposition, and a second index
/// would be a copy that can disagree with them.
pub(super) fn source_report(
    ctx: &Ctx,
    origin: &SourceOrigin,
    item_key: Option<&str>,
    json: bool,
) -> Result<i32> {
    let dir = resolve_dir(&ctx.cwd)?;
    let events = read_events(&dir)?;
    // Keyed items group under their key; a keyless one stands alone, since
    // nothing identifies it with any other entry.
    let mut items: Vec<SourceItem> = Vec::new();
    let mut keyed: HashMap<String, usize> = HashMap::new();
    for event in &events {
        let Some(source) = event.source.as_ref() else {
            continue;
        };
        if !origin.holds(source) {
            continue;
        }
        if item_key.is_some_and(|wanted| event.item_key.as_deref() != Some(wanted)) {
            continue;
        }
        let entry = SourceItemEvent {
            ts: event.ts.clone(),
            event: event.event.clone(),
            topic: event.topic.clone(),
            file: event.file.clone(),
            source: source.clone(),
            evidence_id: event.evidence_id.clone(),
            deployment_receipt: event
                .deployment
                .as_ref()
                .map(|_| deployment::describe(event, &events)),
            link: event
                .relation
                .as_ref()
                .map(|_| relations::describe(event, &events)),
            recorded_by: event
                .evidence_id
                .as_ref()
                .map(|_| RecordedIdentity::from(event)),
        };
        match event.item_key.as_deref() {
            Some(key) => match keyed.get(key) {
                Some(&index) => {
                    let item: &mut SourceItem = &mut items[index];
                    if item.file.is_none() {
                        item.file = event.file.clone();
                    }
                    item.events.push(entry);
                }
                None => {
                    keyed.insert(key.to_string(), items.len());
                    items.push(SourceItem {
                        item_key: Some(key.to_string()),
                        disposition: item_disposition(&events, event),
                        file: event.file.clone(),
                        events: vec![entry],
                    });
                }
            },
            None => items.push(SourceItem {
                item_key: None,
                disposition: item_disposition(&events, event),
                file: event.file.clone(),
                events: vec![entry],
            }),
        }
    }

    if json {
        let report = SourceReport {
            schema: SOURCE_SCHEMA,
            origin,
            items,
        };
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(0);
    }
    if items.is_empty() {
        println!("no items recorded for {}", origin.label());
        return Ok(0);
    }
    for item in &items {
        println!(
            "{} [{}]{}",
            item.item_key.as_deref().unwrap_or("(no item key)"),
            item.disposition,
            item.file
                .as_deref()
                .map(|file| format!(" {file}"))
                .unwrap_or_default()
        );
        for event in &item.events {
            let receipt = event
                .evidence_id
                .as_deref()
                .map(|id| format!(" {id}"))
                .unwrap_or_default();
            println!(
                "  {} {}{receipt} {}",
                event.ts,
                event.event,
                event.source.spec()
            );
        }
    }
    Ok(0)
}
