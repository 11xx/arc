//! Local facts for recurrence. Only the selected journal supplies history,
//! storage checks and evidence. References are returned without resolving them.
use super::*;

const MAX_BYTES: u64 = 8 << 20;
const MAX_EVENTS: usize = 8192;
const MAX_FILES: usize = 2048;

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub(crate) struct Origin {
    pub origin: &'static str,
    pub name: String,
    pub id: String,
    pub item_key: String,
}

#[derive(Serialize)]
pub(crate) struct Observation {
    pub at: Option<DateTime<Utc>>,
    pub event: String,
    pub evidence_id: Option<String>,
    pub provenance: Option<Origin>,
    pub recorded_route: Option<String>,
    pub recorded_key: Option<String>,
    #[serde(skip)]
    pub target: Option<Target>,
}

pub(crate) struct Target {
    pub project: Option<String>,
    pub file: String,
    pub entry: Option<String>,
    pub digest: String,
}

pub(crate) struct Filing {
    pub storage: &'static str,
    pub digest: String,
    pub feedback_key: Option<String>,
    pub route: Option<String>,
    pub observations: Vec<Observation>,
    pub disposition: Option<Disposition>,
    pub decision: Option<Target>,
    pub promotions: Vec<ForeignPromotion>,
}

#[derive(Serialize)]
pub(crate) struct Disposition {
    pub outcome: Option<String>,
    pub at: Option<DateTime<Utc>>,
}

#[derive(Default, Serialize)]
pub(crate) struct Local {
    pub events: usize,
    pub body_bytes: usize,
    pub bodies_read: usize,
    pub withdrawn: usize,
    pub gaps: Vec<String>,
    #[serde(skip)]
    pub files: BTreeMap<String, Filing>,
}

pub(crate) fn read(dir: &Path) -> Result<Local> {
    anyhow::ensure!(
        !is_global_dir(dir)? && dir.is_absolute(),
        "expected a project journal"
    );
    if let Ok(metadata) = dir.symlink_metadata() {
        anyhow::ensure!(metadata.is_dir(), "redirected or invalid journal directory");
    }
    let log = dir.join("events.jsonl");
    let mut coverage = Coverage::default();
    let hot = coverage.names(dir);
    let cold = coverage.names(&archive_dir(dir));
    let events = match log.symlink_metadata() {
        Ok(meta) => {
            anyhow::ensure!(meta.is_file(), "expected regular journal history");
            anyhow::ensure!(
                meta.len() <= MAX_BYTES,
                "journal history exceeds {MAX_BYTES} bytes"
            );
            read_history(dir)?
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && hot.is_empty() && cold.is_empty() => {
            Vec::new()
        }
        Err(e) => return Err(e).with_context(|| format!("cannot inspect {}", log.display())),
    };
    anyhow::ensure!(
        events.len() <= MAX_EVENTS,
        "journal exceeds {MAX_EVENTS} events"
    );
    if exchange_pending_path(dir).try_exists()? {
        bail!("pending journal exchange");
    }
    let keys_valid = check_evidence_keys(&events)
        .and_then(|_| relations::check_identities(events.iter()))
        .map_err(|e| coverage.gaps.push(e.to_string()))
        .is_ok();
    let files = FileIndex::new(&events);
    let mut names: BTreeSet<_> = hot.union(&cold).cloned().collect();
    names.extend(
        files
            .by_file
            .keys()
            .filter(|name| series::bare_artifact_kind(name).is_some())
            .cloned(),
    );
    anyhow::ensure!(
        names.len() <= MAX_FILES,
        "journal exceeds {MAX_FILES} artifacts"
    );

    // Reserve the body budget before checking publication or a receipt. Neither
    // a missing body nor a partially read block can verify an observation.
    let mut remaining = MAX_BYTES;
    let mut result = Local {
        events: events.len(),
        ..Default::default()
    };
    for file in names {
        let Some(kind) = series::bare_artifact_kind(&file) else {
            continue;
        };
        let related = files.of(&file);
        if relocation(related, &file).is_some() {
            continue;
        }
        let own = || related.iter().filter(|e| e.file.as_ref() == Some(&file));
        let mut filings = own().filter(|e| matches!(e.event.as_str(), "note" | "transition"));
        let Some(filing) = filings.next() else {
            coverage
                .gaps
                .push(format!("{file}: missing filing history"));
            continue;
        };
        if filings.next().is_some() {
            coverage
                .gaps
                .push(format!("{file}: ambiguous filing history"));
            continue;
        }
        let body = (|| -> Result<String> {
            ensure_storage_settled(dir, related, &file)?;
            let handle = open_artifact_body_nofollow(dir, &file)?.context("missing body")?;
            let size = handle.metadata()?.len();
            anyhow::ensure!(size <= remaining, "journal body budget exceeded");
            remaining -= size;
            let mut body = String::new();
            handle.take(size + 1).read_to_string(&mut body)?;
            anyhow::ensure!(body.len() as u64 == size, "body changed while reading");
            coverage.bodies_read += 1;
            coverage.body_bytes += body.len();
            if filing.event == "transition" {
                anyhow::ensure!(
                    transition_paths_local(dir, &file),
                    "invalid transition path"
                );
                if let Ok(prepared) = transition_body_path(dir, &file).symlink_metadata() {
                    anyhow::ensure!(
                        prepared.len() <= remaining,
                        "transition body budget exceeded"
                    );
                    remaining -= prepared.len();
                }
                anyhow::ensure!(
                    filing.creates_artifact_in(dir, |name| files.of(name)),
                    "transition publication unconfirmed"
                );
            }
            check_evidence_blocks(&body, related, &file)?;
            // Feedback appends can carry a source key without a payload
            // receipt. Count these blocks only when their IDs are present.
            if own().any(|e| e.event == "evidence" && e.evidence_payload_digest.is_none()) {
                let blocks = artifact_entry_blocks(&body, related, &file);
                let ids: BTreeSet<_> = blocks
                    .iter()
                    .filter(|b| b.kind == "evidence")
                    .filter_map(|b| b.id.as_deref())
                    .collect();
                anyhow::ensure!(
                    own()
                        .filter(|e| e.event == "evidence")
                        .all(|e| e.evidence_id.as_deref().is_some_and(|id| ids.contains(id))),
                    "detached evidence block"
                );
            }
            Ok(body)
        })();
        let body = match body {
            Ok(body) => body,
            Err(error) => {
                coverage.gaps.push(format!("{file}: {error:#}"));
                continue;
            }
        };
        let amendments = Amendments::collect(related, &file);
        let mut observations = Vec::new();
        let mut promotions = Vec::new();
        let mut seen = BTreeSet::new();
        for event in own() {
            if let Some(promotion) = event
                .promotion
                .as_ref()
                .filter(|_| matches!(event.event.as_str(), "promoted" | "consumed"))
            {
                if seen.insert((
                    &promotion.anchor,
                    &promotion.repository_id,
                    &promotion.change_id,
                    &promotion.slice,
                )) {
                    promotions.push(promotion.clone());
                }
            }
            if !matches!(
                event.event.as_str(),
                "note" | "transition" | "evidence" | "source-attach"
            ) {
                continue;
            }
            if event
                .evidence_id
                .as_deref()
                .is_some_and(|id| amendments.is_retracted(id))
            {
                result.withdrawn += 1;
                continue;
            }
            let provenance = event
                .source
                .as_ref()
                .zip(event.item_key.as_ref())
                .filter(|(source, key)| keys_valid && source.well_formed() && valid_item_key(key))
                .map(|(source, key)| {
                    let (origin, name, id) = source.origin();
                    Origin {
                        origin,
                        name: name.into(),
                        id: id.into(),
                        item_key: key.clone(),
                    }
                });
            let target = event
                .relation
                .as_ref()
                .filter(|_| keys_valid)
                .and_then(|link| {
                    Some(Target {
                        project: None,
                        file: link.file.clone()?,
                        entry: link.entry.clone(),
                        digest: link.basis.clone()?,
                    })
                });
            observations.push(Observation {
                at: event.timestamp(),
                event: event.event.clone(),
                evidence_id: event.evidence_id.clone(),
                provenance,
                target,
                recorded_route: event.feedback_route.clone(),
                recorded_key: event.feedback_key.clone(),
            });
        }
        let consumed = standing_consumption(related, &file);
        let decision = consumed.and_then(|e| {
            Some(Target {
                project: e.decision_project.clone(),
                file: e.decision.clone()?,
                entry: None,
                digest: e.decision_digest.clone()?,
            })
        });
        if consumed.is_some_and(|e| e.decision.is_some()) && decision.is_none() {
            coverage
                .gaps
                .push(format!("{file}: missing decision basis"));
        }
        let feedback = kind == FEEDBACK_KIND;
        let row = Filing {
            storage: if cold.contains(&file) {
                "archived"
            } else {
                "hot"
            },
            digest: digest(&body),
            feedback_key: feedback
                .then(|| artifact_feedback_key(related, &file))
                .flatten(),
            route: feedback
                .then(|| artifact_feedback_route(related, &file))
                .flatten(),
            observations,
            disposition: consumed.map(|e| Disposition {
                outcome: e.outcome.clone(),
                at: e.timestamp(),
            }),
            decision,
            promotions,
        };
        result.files.insert(file, row);
    }
    result.body_bytes = coverage.body_bytes;
    result.bodies_read = coverage.bodies_read;
    result.gaps = coverage.gaps;
    Ok(result)
}
