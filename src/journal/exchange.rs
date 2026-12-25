use super::*;

pub(super) const EXCHANGE_DIR: &str = "exchange";

pub(super) const EXCHANGE_IMPORTS_DIR: &str = "imports";

/// Where one journal keeps the receipts of the bundles it imported.
pub(super) fn exchange_imports_dir(hot: &Path) -> PathBuf {
    hot.join(EXCHANGE_DIR).join(EXCHANGE_IMPORTS_DIR)
}

/// A reference one recorded event makes to another journal artifact.
pub(crate) enum ArtifactReference {
    /// An artifact this journal holds; the dependency closure carries it.
    Local(String),
    /// A decision recorded in another project's journal, which a bundle for
    /// this project cannot carry.
    ForeignProject { file: String, project: String },
}

pub(super) const GLOBAL_PROJECT_ID: &str = "arc-global-journal";

pub(super) const GLOBAL_REPLICA_FILE: &str = "replica.json";

pub(super) const GLOBAL_REPLICA_PENDING_FILE: &str = ".replica.json.pending";

pub(super) fn global_replica(hot: &Path) -> Result<Option<crate::replica::ReplicaIdentity>> {
    let path = hot.join(GLOBAL_REPLICA_FILE);
    if !path.exists() {
        return Ok(None);
    }
    let identity = serde_json::from_slice(&std::fs::read(&path)?)?;
    crate::replica::validate_identity(&identity)?;
    Ok(Some(identity))
}

pub(super) fn ensure_global_replica(hot: &Path) -> Result<crate::replica::ReplicaIdentity> {
    let _identity_lock = lock_journal_file(hot, "replica.lock", "global replica identity")?;
    let _events = lock_journal_events_without_transition_recovery(hot)?;
    if let Some(identity) = global_replica(hot)? {
        return Ok(identity);
    }
    let identity = crate::replica::ReplicaIdentity {
        name: "global".to_string(),
        repository_id: crate::ids::new_identifier(),
    };
    std::fs::create_dir_all(hot)?;
    let staged = hot.join(GLOBAL_REPLICA_PENDING_FILE);
    std::fs::write(&staged, serde_json::to_vec(&identity)?)?;
    std::fs::rename(staged, hot.join(GLOBAL_REPLICA_FILE))?;
    Ok(identity)
}

pub(super) fn export_artifacts(ctx: &Ctx, files: &[String], output: &str) -> Result<()> {
    let hot = resolve_dir(&ctx.cwd)?;
    let (project_id, local) = if is_global_dir(&hot)? {
        (
            GLOBAL_PROJECT_ID.to_string(),
            global_replica(&hot)?
                .context("global journal has no replica identity; write a global artifact first")?,
        )
    } else {
        let store = ctx.store()?;
        let replica = crate::replica::status(&store)?;
        let local = replica.local.clone().context(
            "this store is not a replica; record one with `arc replica init <name>` before exporting journal artifacts",
        )?;
        let project_id = replica.project_id.clone().context(
            "this store is not a replica; record one with `arc replica init <name>` before exporting journal artifacts",
        )?;
        (project_id, local)
    };
    let (artifacts, bundled_attachments) = {
        let (_transition, _events) = if hot.is_dir() {
            (
                lock_journal_file_shared(&hot, JOURNAL_TRANSITION_LOCK, "transition")?,
                lock_journal_file_shared(&hot, JOURNAL_EVENTS_LOCK, "events")?,
            )
        } else {
            (None, None)
        };
        ensure_exchange_settled(&hot)?;
        let events = read_events(&hot)?;
        let records = read_physical_records(&hot)?;
        collect_exchange_artifacts(&hot, &events, &records, files)?
    };
    let bundle = crate::journal_exchange::JournalBundle::new(
        project_id,
        local,
        artifacts,
        bundled_attachments,
    )?;
    let digest = bundle.digest()?;
    let bytes = bundle.to_bytes()?;
    let reported = format!(
        "source replica: {} ({})\nartifacts: {}\nattachments: {}\nsha256: {digest}",
        bundle.source_replica.name,
        bundle.source_replica.repository_id,
        bundle.artifacts.len(),
        bundle.attachments.len()
    );
    if output == "-" {
        use std::io::Write as _;
        std::io::stdout().write_all(&bytes)?;
        eprintln!("{reported}");
    } else {
        std::fs::write(output, bytes)
            .with_context(|| format!("cannot write journal bundle {output}"))?;
        println!("{reported}");
        println!("output: {output}");
    }
    Ok(())
}

/// One record of the event log as written: kept verbatim so an exchange can
/// carry what this build cannot read, and what state replay sets aside.
pub(super) struct PhysicalRecord {
    raw: String,
    file: Option<String>,
    event: Option<JournalEvent>,
}

/// Every JSON record in the log, in append order. A line that is not JSON is
/// no record and names no artifact; `journal doctor` reports it.
pub(super) fn read_physical_records(dir: &Path) -> Result<Vec<PhysicalRecord>> {
    let jsonl = dir.join("events.jsonl");
    if !jsonl.is_file() {
        return Ok(Vec::new());
    }
    let bytes =
        std::fs::read(&jsonl).with_context(|| format!("cannot read {}", jsonl.display()))?;
    check_event_tail(dir, &bytes)?;
    let text =
        String::from_utf8(bytes).with_context(|| format!("cannot read {}", jsonl.display()))?;
    Ok(text
        .lines()
        .filter_map(|line| {
            let value: serde_json::Value = serde_json::from_str(line).ok()?;
            Some(PhysicalRecord {
                raw: line.to_string(),
                file: value["file"].as_str().map(str::to_string),
                event: serde_json::from_value::<JournalEvent>(value)
                    .ok()
                    .filter(JournalEvent::known),
            })
        })
        .collect())
}

/// The selected artifacts and everything their recorded events reference by
/// filename, read from the hot journal or its cold archive. Each artifact
/// carries every physical record written about it.
pub(super) fn collect_exchange_artifacts(
    hot: &Path,
    events: &[JournalEvent],
    records: &[PhysicalRecord],
    requested: &[String],
) -> Result<(
    Vec<crate::journal_exchange::BundledArtifact>,
    Vec<attachments::BundledAttachment>,
)> {
    let mut selected: BTreeMap<String, &'static str> = BTreeMap::new();
    let mut pending: BTreeMap<String, Option<String>> =
        requested.iter().map(|file| (file.clone(), None)).collect();
    while let Some((file, referrer)) = pending.pop_first() {
        if selected.contains_key(&file) {
            continue;
        }
        if relocation(events, &file).is_some() {
            let carrier = referrer
                .map(|referrer| format!("{referrer} references {file}, which"))
                .unwrap_or_else(|| file.clone());
            bail!(
                "{carrier} was relocated out of this journal, and a bundle cannot carry it; export nothing"
            );
        }
        let storage = match locate_exchange_artifact(hot, &file) {
            Ok(storage) => storage,
            Err(error) => match referrer {
                Some(referrer) => bail!(
                    "{referrer} references {file}, which is not in {} or its cold archive; \
                     export nothing",
                    hot.display()
                ),
                None => return Err(error),
            },
        };
        ensure_storage_settled(hot, events, &file)?;
        for event in records
            .iter()
            .filter(|record| record.file.as_deref() == Some(file.as_str()))
            .filter_map(|record| record.event.as_ref())
        {
            for reference in artifact_references(event)? {
                match reference {
                    ArtifactReference::Local(referenced) => {
                        if !selected.contains_key(&referenced) {
                            pending
                                .entry(referenced)
                                .or_insert_with(|| Some(file.clone()));
                        }
                    }
                    ArtifactReference::ForeignProject { file, project } => bail!(
                        "{referenced} records a decision in {file} from project {project:?}, \
                         whose journal this bundle cannot carry; export nothing",
                        referenced = event.file.as_deref().unwrap_or("an event")
                    ),
                }
            }
        }
        selected.insert(file, storage);
    }
    let mut artifacts = Vec::with_capacity(selected.len());
    let mut bundled_attachments: BTreeMap<
        attachments::AttachmentId,
        attachments::BundledAttachment,
    > = BTreeMap::new();
    for (file, storage) in selected {
        let store_dir = if storage == crate::journal_exchange::COLD_STORAGE {
            archive_dir(hot)
        } else {
            hot.to_path_buf()
        };
        let path = store_dir.join(&file);
        let bytes = read_bytes_nofollow(&path)?;
        let body = String::from_utf8(bytes).with_context(|| {
            format!("{file} is not UTF-8 text; journal bundles carry Markdown artifacts")
        })?;
        let digest = crate::journal_exchange::body_digest(&body);
        if events
            .iter()
            .rev()
            .filter(|event| event.known() && event.file.as_deref() == Some(file.as_str()))
            .find_map(JournalEvent::redaction)
            .is_some_and(|last| digest == last.before)
        {
            bail!(
                "{file} has an unapplied redaction; rerun `arc journal redact` to finish \
                 rewriting it before exporting; export nothing"
            );
        }
        for id in attachments::referenced_for_artifact(&body, events, &file) {
            if bundled_attachments.contains_key(&id) {
                continue;
            }
            let raw = match attachments::read_verified_in_store(&store_dir, &id) {
                attachments::ReadOutcome::Available { bytes, .. } => bytes,
                attachments::ReadOutcome::Missing => match attachments::read_verified(hot, &id) {
                    attachments::ReadOutcome::Available { bytes, .. } => bytes,
                    attachments::ReadOutcome::Missing => bail!(
                        "{file} references {}, which is missing from this journal; export nothing",
                        id.rel_path()
                    ),
                    attachments::ReadOutcome::Corrupt(reason) => bail!(
                        "{file} references {}, which is corrupt ({reason}); export nothing",
                        id.rel_path()
                    ),
                },
                attachments::ReadOutcome::Corrupt(reason) => bail!(
                    "{file} references {}, which is corrupt ({reason}); export nothing",
                    id.rel_path()
                ),
            };
            let bundled = attachments::BundledAttachment::from_verified(&id, &raw);
            bundled_attachments.insert(id, bundled);
        }
        check_evidence_blocks_in(Some(hot), &body, events, &file)?;
        let recorded = records
            .iter()
            .filter(|record| record.file.as_deref() == Some(file.as_str()))
            .map(|record| crate::journal_exchange::compact_event(&record.raw))
            .collect::<Result<Vec<_>>>()?;
        artifacts.push(crate::journal_exchange::BundledArtifact {
            file,
            storage: storage.to_string(),
            body,
            digest,
            events: recorded,
        });
    }
    Ok((artifacts, bundled_attachments.into_values().collect()))
}

/// Where one artifact's body lives for an exchange, refusing a name that is
/// not an artifact inside this journal.
pub(super) fn locate_exchange_artifact(hot: &Path, file: &str) -> Result<&'static str> {
    if file.contains(['/', '\\']) {
        bail!("journal exchange takes artifact filenames inside the journal dir, not paths");
    }
    if parse_artifact_name(file).is_none() {
        bail!("{file:?} is not a journal artifact name (<timestamp>-<topic>-<kind>.md)");
    }
    if hot.join(file).is_file() {
        return Ok(crate::journal_exchange::HOT_STORAGE);
    }
    if archive_dir(hot).join(file).is_file() {
        return Ok(crate::journal_exchange::COLD_STORAGE);
    }
    bail!(
        "no such artifact {file} in {} or its cold archive",
        hot.display()
    )
}

/// The other artifacts one recorded event names by filename. A transition
/// names the artifact it supersedes, and a consumption names the decision
/// that settled the work; both are followed so the bundle can stand alone.
pub(crate) fn artifact_references(event: &JournalEvent) -> Result<Vec<ArtifactReference>> {
    let mut references = Vec::new();
    if let Some(receipt) = &event.deployment {
        references.extend(
            receipt
                .submission
                .references()
                .cloned()
                .map(ArtifactReference::Local),
        );
    }
    if let Some(link) = &event.relation {
        link.validate()?;
        references.extend(link.local().cloned().map(ArtifactReference::Local));
    }
    if let Some(source) = event.supersedes.as_deref() {
        if parse_artifact_name(source).is_some() {
            references.push(ArtifactReference::Local(source.to_string()));
        }
    }
    if let Some(basis) = &event.decision_basis {
        if let Some(resolves) = basis.resolves.as_deref() {
            if event.file.as_deref() != Some(resolves) && parse_artifact_name(resolves).is_some() {
                references.push(ArtifactReference::Local(resolves.to_string()));
            }
        }
    }
    if let Some(decision) = event.decision.as_deref() {
        if let Some(project) = event.decision_project.as_deref() {
            references.push(ArtifactReference::ForeignProject {
                file: decision.to_string(),
                project: project.to_string(),
            });
        } else if parse_artifact_name(decision).is_some() {
            references.push(ArtifactReference::Local(decision.to_string()));
        } else {
            bail!(
                "{} records a decision reference {decision:?} that is not an artifact name",
                event.file.as_deref().unwrap_or("an event")
            );
        }
    }
    Ok(references)
}

impl JournalEvent {
    /// The identity of one answer event, which is what a settlement of its
    /// question is. Two answers to a reopened question differ in it even when
    /// they say the same thing.
    pub(super) fn settlement_id(&self) -> Option<String> {
        let bytes = serde_json::to_vec(self).ok()?;
        Some(hex::encode(Sha256::digest(bytes)))
    }

    /// The identity of one `consumed` event: the hex SHA-256 digest of its
    /// canonical serialized event record. Two consumptions of the same
    /// artifact differ in it, so a `reopened` event carrying `reopens` reverses
    /// only the exact consumption it targets.
    pub(crate) fn consumption_id(&self) -> Option<String> {
        let bytes = serde_json::to_vec(self).ok()?;
        Some(hex::encode(Sha256::digest(bytes)))
    }

    /// The identity of one `parked` event: its explicit `park_id` when
    /// recorded, or the hex SHA-256 digest of its canonical serialized record
    /// for hand-written events that omit `park_id`.
    pub(crate) fn effective_park_id(&self) -> Option<String> {
        if let Some(id) = self.park_id.as_deref() {
            return Some(id.to_string());
        }
        let bytes = serde_json::to_vec(self).ok()?;
        Some(hex::encode(Sha256::digest(bytes)))
    }

    /// The rewrite a `redacted` event records.
    pub(crate) fn redaction(&self) -> Option<&crate::journal_exchange::Redaction> {
        (self.event == "redacted")
            .then_some(self.redaction.as_ref())
            .flatten()
    }

    pub(super) fn typed_evidence(&self) -> bool {
        self.relation.is_some() || self.deployment.is_some()
    }

    pub(crate) fn check_typed_binding(&self) -> Result<()> {
        if let Some(receipt) = &self.deployment {
            if self.evidence_payload_digest.as_ref() != Some(&receipt.payload_digest()?) {
                bail!("evidence payload differs from its deployment");
            }
        }
        if let Some(link) = &self.relation {
            if self.evidence_payload_digest.as_ref() != Some(&link.payload_digest()?) {
                bail!("evidence payload differs from its typed relation");
            }
        }
        Ok(())
    }

    /// A withdrawal must identify the same entry and reason in both records.
    pub(crate) fn check_withdrawal(&self, block: &str) -> Result<()> {
        if self.event == "retraction" && self.digest.is_some() {
            let (_, body) = block
                .split_once("\n\n")
                .context("missing retraction body")?;
            let (target, note) = body
                .split_once("\n\n")
                .context("missing withdrawal reason")?;
            if target.strip_prefix("Target: ") != self.target.as_deref()
                || Some(note.trim()) != self.note.as_deref()
            {
                bail!("withdrawal differs from its recorded target or reason");
            }
        }
        Ok(())
    }

    /// Check the caller-visible payload against the unredacted published block.
    pub(crate) fn check_evidence_payload(&self, block: &str) -> Result<()> {
        let Some(expected) = &self.evidence_payload_digest else {
            return Ok(());
        };
        let (heading, body) = block
            .split_once("\n\n")
            .context("malformed evidence block")?;
        let title = self.title.as_deref();
        let suffix = title
            .map(|value| format!("): {value}"))
            .unwrap_or_else(|| ")".to_string());
        let content = self
            .relation
            .as_ref()
            .map(|link| &link.content_digest)
            .or_else(|| self.deployment.as_ref().map(|r| &r.content_digest))
            .unwrap_or(expected);
        if !heading.ends_with(&suffix)
            || evidence_payload_digest(title, body, &self.attachments)? != *content
        {
            bail!("evidence payload differs from its receipt");
        }
        Ok(())
    }

    /// The heading label and ID of the body section an append event records.
    /// An answer shares its question's ID.
    pub(super) fn entry_identity(&self) -> Option<(&'static str, &str)> {
        Some(match self.event.as_str() {
            "position" => ("Position", self.position_id.as_deref()?),
            "evidence" => ("Evidence", self.evidence_id.as_deref()?),
            "question" => ("Question", self.question_id.as_deref()?),
            "answer" => ("Answer", self.question_id.as_deref()?),
            "correction" => ("Correction", self.amendment_id.as_deref()?),
            "retraction" => ("Retraction", self.amendment_id.as_deref()?),
            "checkpoint" => ("Work checkpoint", self.checkpoint_id.as_deref()?),
            _ => return None,
        })
    }

    /// The section identity and ordering key carried by an append event.
    pub(crate) fn exchange_block(&self) -> Option<(String, String, &str, Option<&str>)> {
        let (heading, id) = self.entry_identity()?;
        let (matcher, key) = if self.event == "answer" {
            let option = self.option.as_deref()?;
            let menu = if self.off_menu == Some(true) {
                "(none offered) "
            } else {
                ""
            };
            (
                format!("### Answer {id} = {menu}{option} ("),
                format!("answer:{id}:{}", self.settlement_id()?),
            )
        } else {
            (format!("### {heading} {id} "), id.to_string())
        };
        Some((matcher, key, &self.ts, self.digest.as_deref()))
    }
}

/// One artifact an import would place, with what the receiving journal
/// already holds of it.
pub(super) struct ExchangeImportPlan {
    artifact: crate::journal_exchange::BundledArtifact,
    local_digest: Option<String>,
    new_events: Vec<JournalEvent>,
    merged_body: Option<String>,
}

pub(super) fn import_artifacts(ctx: &Ctx, input: &str, dry_run: bool) -> Result<i32> {
    let bytes = if input == "-" {
        use std::io::Read as _;
        let mut bytes = Vec::new();
        std::io::stdin().read_to_end(&mut bytes)?;
        bytes
    } else {
        std::fs::read(input).with_context(|| format!("cannot read journal bundle {input}"))?
    };
    let bundle = crate::journal_exchange::JournalBundle::parse(&bytes)?;
    let digest = bundle.digest()?;
    let hot = resolve_dir(&ctx.cwd)?;
    let cold = archive_dir(&hot);
    let global = is_global_dir(&hot)?;
    let store = if global { None } else { Some(ctx.store()?) };
    let local_replica = if let Some(store) = store.as_ref() {
        let replica = crate::replica::status(store)?;
        let local_replica = replica.local.clone().context(
            "this store is not a replica; record one with `arc replica init <name>` before importing journal artifacts",
        )?;
        let project_id = replica.project_id.clone().context(
            "this store is not a replica; record one with `arc replica init <name>` before importing journal artifacts",
        )?;
        if bundle.project_id != project_id {
            bail!(
                "journal bundle belongs to logical project {}; replica {} belongs to {}; nothing was imported",
                bundle.project_id,
                local_replica.name,
                project_id
            );
        }
        let paired = bundle.source_replica.repository_id == store.repository_id
            || replica
                .peers
                .iter()
                .any(|peer| peer.repository_id == bundle.source_replica.repository_id);
        if !paired {
            bail!(
                "journal bundle source {} ({}) is not paired with replica {}; record the pairing first; nothing was imported",
                bundle.source_replica.name,
                bundle.source_replica.repository_id,
                local_replica.name
            );
        }
        local_replica
    } else {
        if bundle.project_id != GLOBAL_PROJECT_ID {
            bail!("--global imports only global journal bundles; nothing was imported");
        }
        global_replica(&hot)?.unwrap_or(crate::replica::ReplicaIdentity {
            name: "global".to_string(),
            repository_id: crate::ids::new_identifier(),
        })
    };
    let receipt_path = exchange_imports_dir(&hot).join(format!("{digest}.json"));
    let _replica_state = store.as_ref().map(crate::replica::lock).transpose()?;
    if !dry_run {
        recover_journal_writes(&hot)?;
    }
    let _transition = lock_journal_file_for_exchange(&hot, JOURNAL_TRANSITION_LOCK, "transition")?;
    if exchange_pending_path(&hot).exists() {
        if dry_run {
            bail!("journal exchange is incomplete; retry journal import without --dry-run before reading revisions");
        }
        if let Some(store) = store.as_ref() {
            ctx.ensure_declared_actor(store)?;
        }
        let _events = lock_journal_file_for_exchange(&hot, JOURNAL_EVENTS_LOCK, "events")?;
        finish_exchange_transaction(&hot)?;
    }
    let local_records = read_understood_records(&hot)?;
    let mut held = BTreeSet::new();
    for event in &local_records {
        held.insert(serde_json::to_vec(event)?);
    }
    let local_events = replay_events(local_records);
    // A body this journal relocated stays out of it: a peer's copy is not
    // restored, and neither is what references it.
    let relocated: BTreeMap<String, Vec<String>> = bundle
        .artifacts
        .iter()
        .filter(|artifact| relocation(&local_events, &artifact.file).is_some())
        .map(|artifact| {
            (
                artifact.file.clone(),
                vec!["relocated out of this journal; a bundled copy is not restored".to_string()],
            )
        })
        .collect();
    let held_back = bundle.held_back_with(relocated)?;
    let now = Utc::now();
    let mut plan = Vec::with_capacity(bundle.artifacts.len());
    for artifact in &bundle.artifacts {
        if held_back.contains_key(&artifact.file) {
            continue;
        }
        let hot_path = hot.join(&artifact.file);
        let cold_path = cold.join(&artifact.file);
        let hot_digest = hot_path
            .is_file()
            .then(|| body_digest(&hot_path))
            .transpose()?;
        let cold_digest = cold_path
            .is_file()
            .then(|| body_digest(&cold_path))
            .transpose()?;
        if let (Some(hot_digest), Some(cold_digest)) = (hot_digest.as_ref(), cold_digest.as_ref()) {
            if hot_digest != cold_digest {
                bail!(
                    "conflicting hot and cold bodies for {}; nothing was imported",
                    artifact.file
                );
            }
        }
        let local_digest = hot_digest.or(cold_digest);
        let mut merged_body = None;
        if let Some(local_digest) = &local_digest {
            if local_digest != &artifact.digest {
                let path = if hot_path.is_file() {
                    &hot_path
                } else {
                    &cold_path
                };
                let local_body = std::fs::read_to_string(path)?;
                let events: Vec<_> = local_events
                    .iter()
                    .filter(|event| event.file.as_deref() == Some(artifact.file.as_str()))
                    .cloned()
                    .collect();
                let body = crate::journal_exchange::merge_revision(&local_body, &events, artifact)
                    .map_err(|error| anyhow::anyhow!(
                        "{} is present locally with digest {local_digest}, the bundle carries {}; first differing block: {error}; nothing was imported",
                        artifact.file, artifact.digest
                    ))?;
                if body != local_body {
                    merged_body = Some(body);
                }
            }
            let local_storage = if hot_path.is_file() {
                crate::journal_exchange::HOT_STORAGE
            } else {
                crate::journal_exchange::COLD_STORAGE
            };
            if local_storage != artifact.storage {
                bail!(
                    "{} is present locally in {local_storage} storage, the bundle carries it \
                     from {} storage; nothing was imported",
                    artifact.file,
                    artifact.storage
                );
            }
        }
        let mut new_events = Vec::new();
        let incoming = artifact.understood_events()?;
        check_evidence_blocks(&artifact.body, &incoming, &artifact.file)?;
        for event in incoming {
            if !held.contains(&serde_json::to_vec(&event)?) {
                new_events.push(event);
            }
        }
        if !new_events.is_empty() {
            if let Some(contest) = exchange_claim_contest(
                &local_events,
                &new_events,
                &artifact.file,
                &local_replica,
                &bundle.source_replica,
                now,
            ) {
                println!("{}", contest.render());
                println!("aborted: no artifacts or events written");
                return Ok(1);
            }
        }
        plan.push(ExchangeImportPlan {
            artifact: artifact.clone(),
            local_digest,
            new_events,
            merged_body,
        });
    }
    check_evidence_keys(
        local_events
            .iter()
            .chain(plan.iter().flat_map(|entry| &entry.new_events)),
    )?;
    relations::check_identities(
        local_events
            .iter()
            .chain(plan.iter().flat_map(|entry| &entry.new_events)),
    )?;
    let mut staged_attachments = Vec::new();
    let mut seen_staged: BTreeSet<(String, String)> = BTreeSet::new();
    let by_path: HashMap<&str, &attachments::BundledAttachment> = bundle
        .attachments
        .iter()
        .map(|att| (att.path.as_str(), att))
        .collect();
    for entry in &plan {
        let body = entry
            .merged_body
            .as_deref()
            .unwrap_or(entry.artifact.body.as_str());
        let mut tiers = vec![entry.artifact.storage.clone()];
        if entry.artifact.storage == crate::journal_exchange::HOT_STORAGE
            && cold.join(&entry.artifact.file).is_file()
        {
            tiers.push(crate::journal_exchange::COLD_STORAGE.to_string());
        }
        let understood = entry.artifact.understood_events()?;
        for id in attachments::referenced_for_artifact(body, &understood, &entry.artifact.file) {
            let rel = id.rel_path();
            if let Some(att) = by_path.get(rel.as_str()) {
                for tier in &tiers {
                    let dest_dir = if tier == crate::journal_exchange::COLD_STORAGE {
                        cold.as_path()
                    } else {
                        hot.as_path()
                    };
                    attachments::check_destination_available(dest_dir, &id).with_context(|| {
                        format!(
                            "cannot install {} for {}; nothing was imported",
                            rel, entry.artifact.file
                        )
                    })?;
                    if seen_staged.insert((tier.clone(), rel.clone())) {
                        staged_attachments.push(StagedAttachment {
                            storage: tier.clone(),
                            attachment: (*att).clone(),
                        });
                    }
                }
            }
        }
    }
    for (file, reasons) in &held_back {
        for reason in reasons {
            println!("held back: {file}: {reason}");
        }
    }
    if dry_run || plan.is_empty() {
        print_exchange_import(&bundle, &digest, &plan, dry_run);
        return Ok(0);
    }
    let previous_receipt: Option<crate::journal_exchange::ImportReceipt> = if receipt_path.is_file()
    {
        Some(serde_json::from_slice(&std::fs::read(&receipt_path)?)?)
    } else {
        None
    };
    if previous_receipt.as_ref().is_some_and(|receipt| {
        bundle.artifacts.iter().all(|artifact| {
            receipt
                .artifacts
                .iter()
                .any(|entry| entry.file == artifact.file)
        })
    }) && held_back.is_empty()
    {
        println!(
            "source replica: {} ({})",
            bundle.source_replica.name, bundle.source_replica.repository_id
        );
        println!("bundle sha256: {digest}");
        println!("artifacts: 0 imported (receipt already recorded); no changes");
        return Ok(0);
    }
    if let Some(store) = store.as_ref() {
        ctx.ensure_declared_actor(store)?;
    }
    let local_replica = if global {
        ensure_global_replica(&hot)?
    } else {
        local_replica
    };
    if let Err(error) = ensure_bound(ctx, &hot) {
        eprintln!("warning: could not record this journal's project binding: {error:#}");
    }
    let receipt = crate::journal_exchange::ImportReceipt {
        schema: crate::journal_exchange::IMPORT_RECEIPT_SCHEMA.to_string(),
        bundle_sha256: digest.clone(),
        source_replica: bundle.source_replica.clone(),
        imported_by: local_replica.clone(),
        imported_at: Utc::now(),
        artifacts: plan
            .iter()
            .map(|entry| crate::journal_exchange::ImportedArtifact {
                file: entry.artifact.file.clone(),
                storage: entry.artifact.storage.clone(),
                digest: entry.artifact.digest.clone(),
                events: entry.new_events.len()
                    + previous_receipt
                        .as_ref()
                        .and_then(|receipt| {
                            receipt
                                .artifacts
                                .iter()
                                .find(|artifact| artifact.file == entry.artifact.file)
                        })
                        .map_or(0, |artifact| artifact.events),
            })
            .collect(),
    };
    let _events = lock_journal_file_for_exchange(&hot, JOURNAL_EVENTS_LOCK, "events")?;
    let mut events = match std::fs::read_to_string(hot.join("events.jsonl")) {
        Ok(events) => events,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error.into()),
    };
    let events_basis = Some(events.clone());
    for entry in &plan {
        for event in &entry.new_events {
            events.push_str(&serde_json::to_string(event)?);
            events.push('\n');
        }
    }
    let mut bodies = Vec::new();
    for entry in &plan {
        if entry.local_digest.is_some() && entry.merged_body.is_none() {
            continue;
        }
        let mut artifact = entry.artifact.clone();
        if let Some(body) = &entry.merged_body {
            artifact.body = body.clone();
        }
        artifact.digest = crate::journal_exchange::body_digest(&artifact.body);
        if artifact.storage == crate::journal_exchange::HOT_STORAGE
            && cold.join(&artifact.file).is_file()
        {
            let mut duplicate = artifact.clone();
            duplicate.storage = crate::journal_exchange::COLD_STORAGE.to_string();
            bodies.push(duplicate);
        }
        bodies.push(artifact);
    }
    let body_bases = bodies
        .iter()
        .map(|artifact| exchange_body_digest(&hot, artifact))
        .collect::<Result<Vec<_>>>()?;
    let pending = ExchangeTransaction {
        bodies,
        body_bases: Some(body_bases),
        attachments: staged_attachments,
        events,
        events_basis,
        events_delta: None,
        receipt: Some(receipt),
        promotion: None,
        spooled: None,
    };
    publish_exchange_file(&exchange_pending_path(&hot), &serde_json::to_vec(&pending)?)?;
    finish_exchange_transaction(&hot)?;
    print_exchange_import(&bundle, &digest, &plan, false);
    Ok(0)
}

pub(super) fn print_exchange_import(
    bundle: &crate::journal_exchange::JournalBundle,
    digest: &str,
    plan: &[ExchangeImportPlan],
    dry_run: bool,
) {
    println!(
        "source replica: {} ({})",
        bundle.source_replica.name, bundle.source_replica.repository_id
    );
    println!("bundle sha256: {digest}");
    for entry in plan {
        if entry.local_digest.is_none() {
            println!("new: {} ({})", entry.artifact.file, entry.artifact.storage);
        } else if entry.merged_body.is_some() {
            println!(
                "updated: {} ({})",
                entry.artifact.file, entry.artifact.storage
            );
        } else {
            println!("skipped: {}", entry.artifact.file);
        }
    }
    let artifacts = plan
        .iter()
        .filter(|entry| entry.local_digest.is_none() || entry.merged_body.is_some())
        .count();
    let events: usize = plan.iter().map(|entry| entry.new_events.len()).sum();
    if dry_run {
        println!("dry-run: would import {artifacts} artifact(s) and {events} event(s)");
        if !plan.is_empty() {
            println!("receipt: would record source replica and bundle digest");
        }
    } else {
        println!("artifacts: {artifacts} imported");
        println!("events: {events} imported");
        if !plan.is_empty() {
            println!("receipt: recorded");
        }
    }
}

/// One verified attachment staged inside an [`ExchangeTransaction`] for a
/// specific storage tier (`hot` or `cold`).
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StagedAttachment {
    pub(super) storage: String,
    pub(super) attachment: attachments::BundledAttachment,
}

/// Incremental event-log append carried by an [`ExchangeTransaction`].
///
/// Ordinary writes stage only the new JSONL lines and the prior log's byte
/// length and SHA-256 digest instead of duplicating the full event log into
/// `exchange/pending.json`. Commit and recovery verify the existing prefix
/// against `basis_len` and `basis_sha256` and write only the remaining tail at
/// a positioned offset (never `O_APPEND`), rolling back via
/// `set_len(basis_len)` and `sync_data()` if writing fails before completion.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct EventsDelta {
    pub(super) basis_len: u64,
    pub(super) basis_sha256: String,
    pub(super) appended: String,
}

/// The prepared bodies, event log (full or delta), and receipt are one recoverable unit.
/// Imports require explicit recovery; ordinary appends and promotions recover before writes.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ExchangeTransaction {
    pub(super) bodies: Vec<crate::journal_exchange::BundledArtifact>,
    #[serde(default)]
    pub(super) body_bases: Option<Vec<Option<String>>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) attachments: Vec<StagedAttachment>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub(super) events: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) events_basis: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) events_delta: Option<EventsDelta>,
    #[serde(default)]
    pub(super) receipt: Option<crate::journal_exchange::ImportReceipt>,
    #[serde(default)]
    pub(super) promotion: Option<PromotionCommit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) spooled: Option<SpooledEntry>,
}

/// The outbox entry a transaction files. Whoever commits the transaction also
/// retires the entry, so an interrupted promotion is never filed twice.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SpooledEntry {
    path: PathBuf,
    digest: String,
}

impl SpooledEntry {
    /// The entry at `path` that held `bytes` when its write was read.
    pub(super) fn new(path: &Path, bytes: &[u8]) -> Result<Self> {
        Ok(Self {
            path: std::path::absolute(path)?,
            digest: events_digest(bytes),
        })
    }

    /// Remove the entry while it still holds the write that was filed. An
    /// entry out of this process's reach is named: refusing here would hold up
    /// every later journal write.
    fn retire(&self) {
        let in_outbox = self
            .path
            .parent()
            .is_some_and(|dir| dir.ends_with(Path::new(".arc").join(OUTBOX_DIR)));
        if !in_outbox {
            return;
        }
        let retire = || -> Result<()> {
            match read_bytes_nofollow(&self.path) {
                Ok(bytes) if events_digest(&bytes) != self.digest => return Ok(()),
                Ok(_) => std::fs::remove_file(&self.path)?,
                Err(error)
                    if error
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound) =>
                {
                    return Ok(())
                }
                Err(error) => return Err(error),
            }
            if let Some(dir) = self.path.parent() {
                File::open(dir)?.sync_all()?;
            }
            Ok(())
        };
        if let Err(error) = retire() {
            eprintln!(
                "warning: the write spooled in {} is filed, but its entry could not be removed \
                 ({error:#}); delete it, or it will be filed again",
                self.path.display()
            );
        }
    }
}

impl ExchangeTransaction {
    /// The event lines staged by this transaction, whether carried as a full
    /// log snapshot or as an incremental delta.
    pub(super) fn staged_events(&self) -> &str {
        self.events_delta
            .as_ref()
            .map_or(self.events.as_str(), |delta| delta.appended.as_str())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PromotionCommit {
    pub(super) project: PathBuf,
    pub(super) filename: String,
    pub(super) prepared: MemoryPromotion,
    pub(super) events: String,
    pub(super) events_basis: String,
}

pub(super) fn exchange_pending_path(hot: &Path) -> PathBuf {
    hot.join("exchange/pending.json")
}

pub(super) fn ensure_exchange_settled(hot: &Path) -> Result<()> {
    let path = exchange_pending_path(hot);
    if path.try_exists()? {
        let pending: ExchangeTransaction = serde_json::from_slice(&std::fs::read(&path)?)
            .context("cannot read pending journal exchange")?;
        bail!("{}", exchange_refusal(hot, &pending, is_global_dir(hot)?));
    }
    Ok(())
}

/// Why a write is refused while a transaction is pending in `hot`, and the
/// command that finishes it. The global journal is selected by `--global`
/// rather than by the checkout a command runs from, so a remedy that names it
/// without the flag would act on the project journal instead.
pub(super) fn exchange_refusal(hot: &Path, pending: &ExchangeTransaction, global: bool) -> String {
    let journal = if global {
        "arc journal --global"
    } else {
        "arc journal"
    };
    let path = exchange_pending_path(hot);
    if let Some(receipt) = &pending.receipt {
        return format!("journal exchange is incomplete (transaction {} at {}); run `{journal} import <bundle>` to finish it before writing the journal", receipt.bundle_sha256, path.display());
    }
    let remedy = if let Some(commit) = &pending.promotion {
        format!(
            "ARC_JOURNAL_DIR={} arc journal promote {} --global",
            crate::context::shell_quote(&commit.project.display().to_string()),
            crate::context::shell_quote(&commit.filename)
        )
    } else if global {
        format!("{journal} log recovery 'complete prepared append'")
    } else {
        format!(
            "ARC_JOURNAL_DIR={} arc journal log recovery 'complete prepared append'",
            crate::context::shell_quote(&hot.display().to_string())
        )
    };
    format!("prepared journal write is incomplete at {}; run `{remedy}` to finish it before writing the journal", path.display())
}

/// Publish a prepared journal transaction under its participating journal locks.
/// Commit the pending exchange in `hot`, then note the write in the
/// workspace feed.
pub(super) fn finish_exchange_transaction(hot: &Path) -> Result<()> {
    let finished = commit_exchange_transaction(hot);
    if finished.is_ok() {
        crate::feed::journal_written(hot);
    }
    finished
}

pub(super) fn commit_exchange_transaction(hot: &Path) -> Result<()> {
    let path = exchange_pending_path(hot);
    let pending: ExchangeTransaction = serde_json::from_slice(&std::fs::read(&path)?)
        .context("cannot read pending journal exchange")?;
    if let Some(receipt) = &pending.receipt {
        crate::ids::validate_id_component(&receipt.bundle_sha256)?;
    }
    for artifact in &pending.bodies {
        if artifact.file.contains(['/', '\\'])
            || parse_artifact_name(&artifact.file).is_none()
            || !matches!(
                artifact.storage.as_str(),
                crate::journal_exchange::HOT_STORAGE | crate::journal_exchange::COLD_STORAGE
            )
            || artifact.digest != crate::journal_exchange::body_digest(&artifact.body)
        {
            bail!("invalid body in pending journal exchange");
        }
    }
    if pending
        .body_bases
        .as_ref()
        .is_some_and(|bases| bases.len() != pending.bodies.len())
    {
        bail!("invalid body baselines in pending journal exchange");
    }
    if let Some(commit) = &pending.promotion {
        if commit.prepared.global != hot {
            bail!("promotion destination scope changed; recovery refuses");
        }
        if committed_memory_promotion(&commit.project, &commit.filename, &commit.prepared)? {
            return cleanup_exchange_transaction(&path, pending.promotion.as_ref(), |_| Ok(()));
        }
    }
    for (index, artifact) in pending.bodies.iter().enumerate() {
        let current = exchange_body_digest(hot, artifact)?;
        if current.is_none() {
            if let Some(commit) = &pending.promotion {
                let records: Vec<JournalEvent> = event_log_bytes(hot)?
                    .lines()
                    .filter_map(|line| serde_json::from_str(line).ok())
                    .collect();
                if promotion_event_recorded(&records, &commit.prepared.promoted)? {
                    bail!("recorded promotion destination is missing; recovery refuses");
                }
            }
        }
        let matches_base = pending
            .body_bases
            .as_ref()
            .map_or(current.is_none(), |bases| current == bases[index]);
        if !matches_base && current.as_deref() != Some(&artifact.digest) {
            bail!("journal body {} changed after exchange preparation or has no recorded baseline; recovery refuses to overwrite it", artifact.file);
        }
    }
    if pending.events_delta.is_some()
        && (!pending.events.is_empty() || pending.events_basis.is_some())
    {
        bail!("invalid pending journal exchange: carries both full event log and delta");
    }
    if pending.spooled.is_some() && pending.staged_events().is_empty() {
        bail!("invalid pending journal exchange: files an outbox entry without its event");
    }
    if let Some(delta) = &pending.events_delta {
        validate_prepared_delta(hot, delta)?;
    } else {
        validate_prepared_log(hot, &pending.events, pending.events_basis.as_deref())?;
    }
    if let Some(commit) = &pending.promotion {
        if commit.prepared.global != hot
            || commit.filename.contains(['/', '\\'])
            || parse_artifact_name(&commit.filename).is_none()
            || std::fs::read_to_string(commit.project.join(&commit.filename))?
                != commit.prepared.body
        {
            bail!("source body or scope changed after promotion preparation; recovery refuses");
        }
        validate_prepared_log(&commit.project, &commit.events, Some(&commit.events_basis))?;
    }
    // Import respects event permissions before publishing bodies; promotion
    // publishes its complete body before recording the relation.
    if pending.promotion.is_none() {
        writable_event_log(hot)?;
    }
    let mut decoded_attachments = Vec::with_capacity(pending.attachments.len());
    for staged in &pending.attachments {
        if !matches!(
            staged.storage.as_str(),
            crate::journal_exchange::HOT_STORAGE | crate::journal_exchange::COLD_STORAGE
        ) {
            bail!("invalid attachment storage tier in pending journal exchange");
        }
        let (id, bytes) = staged.attachment.validate_and_decode()?;
        let dir = if staged.storage == crate::journal_exchange::COLD_STORAGE {
            archive_dir(hot)
        } else {
            hot.to_path_buf()
        };
        attachments::check_destination_available(&dir, &id)?;
        decoded_attachments.push((dir, id, bytes));
    }
    for (dir, id, bytes) in &decoded_attachments {
        attachments::store_bytes(dir, id, bytes, None, None)?;
    }
    for (index, artifact) in pending.bodies.iter().enumerate() {
        let dir = if artifact.storage == crate::journal_exchange::COLD_STORAGE {
            archive_dir(hot)
        } else {
            hot.to_path_buf()
        };
        let destination = dir.join(&artifact.file);
        if pending.promotion.is_some()
            && pending
                .body_bases
                .as_ref()
                .is_some_and(|bases| bases[index].is_none())
        {
            publish_exclusive_body(&destination, artifact.body.as_bytes())?;
        } else {
            publish_exchange_file(&destination, artifact.body.as_bytes())?;
        }
        if std::fs::read(&destination)? != artifact.body.as_bytes() {
            bail!("published journal body failed read-back verification");
        }
    }
    writable_event_log(hot)?;
    if let Some(delta) = &pending.events_delta {
        apply_events_delta(hot, delta)?;
        forget_projection(hot);
    } else {
        publish_exchange_file(&hot.join("events.jsonl"), pending.events.as_bytes())?;
        forget_projection(hot);
        verify_prepared_log(hot, &pending.events)?;
    }
    if let Some(commit) = &pending.promotion {
        let events = read_events(hot)?;
        if !promotion_event_recorded(&events, &commit.prepared.promoted)? {
            bail!("published promotion event failed replay verification");
        }
        writable_event_log(&commit.project)?;
        publish_exchange_file(
            &commit.project.join("events.jsonl"),
            commit.events.as_bytes(),
        )?;
        forget_projection(&commit.project);
        verify_prepared_log(&commit.project, &commit.events)?;
        if !promotion_event_recorded(&read_events(&commit.project)?, &commit.prepared.consumed)? {
            bail!("published consumption event failed replay verification");
        }
    }
    if let Some(receipt) = &pending.receipt {
        let receipt_path =
            exchange_imports_dir(hot).join(format!("{}.json", receipt.bundle_sha256));
        publish_exchange_file(&receipt_path, &serde_json::to_vec_pretty(receipt)?)?;
    }
    // The outbox entry goes before the intent does, so no interruption leaves
    // a filed write waiting to be filed again.
    if let Some(entry) = &pending.spooled {
        entry.retire();
    }
    cleanup_exchange_transaction(&path, pending.promotion.as_ref(), |_| Ok(()))
}

pub(super) fn cleanup_exchange_transaction(
    path: &Path,
    promotion: Option<&PromotionCommit>,
    mut after_step: impl FnMut(&str) -> Result<()>,
) -> Result<()> {
    // The destination record keeps recovery discoverable until source cleanup is durable.
    if let Some(commit) = promotion {
        let intent = promotion_intent(&commit.project, &commit.filename);
        if intent.try_exists()? {
            std::fs::remove_file(&intent)?;
        }
        after_step("source-unlink")?;
        File::open(intent.parent().context("promotion intent has no parent")?)?.sync_all()?;
        after_step("source-sync")?;
    }
    if path.try_exists()? {
        std::fs::remove_file(path)?;
    }
    after_step("global-unlink")?;
    File::open(path.parent().context("pending exchange has no parent")?)?.sync_all()?;
    after_step("global-sync")?;
    Ok(())
}

pub(super) fn event_log_raw(hot: &Path) -> Result<Vec<u8>> {
    match std::fs::read(hot.join("events.jsonl")) {
        Ok(events) => Ok(events),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error.into()),
    }
}

pub(super) fn event_log_bytes(hot: &Path) -> Result<String> {
    String::from_utf8(event_log_raw(hot)?)
        .with_context(|| format!("cannot read {}", hot.join("events.jsonl").display()))
}

pub(super) fn check_event_tail(hot: &Path, events: &[u8]) -> Result<()> {
    if !events.is_empty() && !events.ends_with(b"\n") {
        let path = crate::context::shell_quote(&hot.join("events.jsonl").display().to_string());
        if let Err(recovery) = ensure_exchange_settled(hot) {
            bail!("torn trailing event in {path}; {recovery:#}");
        }
        bail!(
            r#"torn trailing event in {path}; preserve and remove only the incomplete tail with: python3 -c 'import pathlib,sys; p=pathlib.Path(sys.argv[1]); b=p.read_bytes(); backup=p.with_name(p.name+".torn-backup"); backup.open("xb").write(b); p.write_bytes(b[:b.rfind(bytes([10]))+1])' {path}"#
        );
    }
    Ok(())
}

pub(super) fn validate_prepared_log(hot: &Path, expected: &str, basis: Option<&str>) -> Result<()> {
    let current = event_log_raw(hot)?;
    if basis.map(str::as_bytes) != Some(current.as_slice())
        && !expected.as_bytes().starts_with(&current)
    {
        bail!("journal event log changed after exchange preparation; recovery refuses to overwrite it");
    }
    // A prepared log only ever extends the one it was read from. The final
    // partial line of that log is the one thing it may complete or drop.
    let recorded = basis.map_or("", |basis| {
        &basis[..basis.rfind('\n').map_or(0, |index| index + 1)]
    });
    if !expected.starts_with(recorded) {
        bail!("invalid pending journal exchange: its event log omits recorded events");
    }
    check_event_tail(hot, expected.as_bytes())
}

pub(super) fn events_digest(bytes: &[u8]) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(bytes)))
}

pub(super) fn prepare_events_delta(dir: &Path, records: &[JournalEvent]) -> Result<EventsDelta> {
    let basis = event_log_raw(dir)?;
    check_event_tail(dir, &basis)?;
    let basis_len = basis.len() as u64;
    let basis_sha256 = events_digest(&basis);
    let mut appended = String::new();
    for event in records {
        appended.push_str(&serde_json::to_string(event)?);
        appended.push('\n');
    }
    Ok(EventsDelta {
        basis_len,
        basis_sha256,
        appended,
    })
}

pub(super) fn log_matches_delta_basis(dir: &Path, delta: &EventsDelta) -> bool {
    event_log_raw(dir).ok().is_some_and(|raw| {
        raw.len() as u64 == delta.basis_len && events_digest(&raw) == delta.basis_sha256
    })
}

pub(super) fn validate_delta_against_bytes(
    current: &[u8],
    delta: &EventsDelta,
) -> Result<(usize, usize)> {
    if !valid_digest(&delta.basis_sha256)
        || (!delta.appended.is_empty() && !delta.appended.ends_with('\n'))
    {
        bail!("invalid event delta in pending journal exchange");
    }
    let basis_len = usize::try_from(delta.basis_len)
        .context("prepared event delta basis length overflows usize")?;
    let expected_len = basis_len
        .checked_add(delta.appended.len())
        .context("prepared event delta length overflow")?;
    if current.len() < basis_len || current.len() > expected_len {
        bail!("journal event log changed after exchange preparation; recovery refuses to overwrite it");
    }
    if basis_len > 0 && current[basis_len - 1] != b'\n' {
        bail!("journal event log basis does not end on a line boundary");
    }
    if events_digest(&current[..basis_len]) != delta.basis_sha256 {
        bail!("journal event log changed after exchange preparation; recovery refuses to overwrite it");
    }
    let written_tail = &current[basis_len..];
    if !delta.appended.as_bytes().starts_with(written_tail) {
        bail!("journal event log changed after exchange preparation; recovery refuses to overwrite it");
    }
    Ok((basis_len, expected_len))
}

pub(super) fn validate_prepared_delta(hot: &Path, delta: &EventsDelta) -> Result<()> {
    let current = event_log_raw(hot)?;
    validate_delta_against_bytes(&current, delta)?;
    Ok(())
}

/// Apply `delta` to `hot/events.jsonl` using a positioned write (never
/// `O_APPEND`) and `sync_data()` (or `sync_all()` plus directory `sync_all()`
/// when creating or initializing from an empty basis). If writing fails before
/// completion, the file is truncated back to `delta.basis_len` and synced so no
/// torn tail remains.
pub(super) fn apply_events_delta(hot: &Path, delta: &EventsDelta) -> Result<()> {
    let path = hot.join("events.jsonl");
    let existed = path.try_exists()?;
    let sync_full = !existed || delta.basis_len == 0;
    apply_events_delta_to_path(&path, delta, |file, bytes| {
        use std::io::Write as _;
        file.write_all(bytes)?;
        if sync_full {
            file.sync_all()
        } else {
            file.sync_data()
        }
    })?;
    if sync_full {
        File::open(hot)
            .with_context(|| format!("cannot fsync {}", hot.display()))?
            .sync_all()
            .with_context(|| format!("cannot fsync {}", hot.display()))?;
    }
    Ok(())
}

pub(super) fn apply_events_delta_to_path(
    path: &Path,
    delta: &EventsDelta,
    write_tail: impl FnOnce(&mut File, &[u8]) -> std::io::Result<()>,
) -> Result<()> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = options
        .open(path)
        .with_context(|| format!("cannot open {}", path.display()))?;
    if !file.metadata()?.is_file() {
        bail!("{} is not a regular file", path.display());
    }
    let mut current = Vec::new();
    file.read_to_end(&mut current)
        .with_context(|| format!("cannot read {}", path.display()))?;
    let (basis_len, expected_len) = validate_delta_against_bytes(&current, delta)?;
    let written_len = current.len() - basis_len;
    let remaining = &delta.appended.as_bytes()[written_len..];
    if !remaining.is_empty() {
        let write_offset = current.len() as u64;
        let write_result = (|| -> std::io::Result<()> {
            file.seek(SeekFrom::Start(write_offset))?;
            write_tail(&mut file, remaining)
        })();
        if let Err(error) = write_result {
            let _ = file.set_len(delta.basis_len);
            let _ = file.sync_data();
            return Err(
                anyhow::Error::new(error).context(format!("cannot append to {}", path.display()))
            );
        }
    } else {
        if delta.basis_len == 0 {
            file.sync_all()
        } else {
            file.sync_data()
        }
        .with_context(|| format!("cannot sync {}", path.display()))?;
    }
    let final_len = file
        .metadata()
        .with_context(|| format!("cannot stat {}", path.display()))?
        .len();
    if final_len != expected_len as u64 {
        bail!("published journal event log failed length read-back verification");
    }
    let mut verified_tail = vec![0u8; delta.appended.len()];
    file.seek(SeekFrom::Start(delta.basis_len))?;
    file.read_exact(&mut verified_tail)?;
    if verified_tail != delta.appended.as_bytes() {
        bail!("published journal event log failed read-back verification");
    }
    Ok(())
}

pub(super) fn writable_event_log(hot: &Path) -> Result<()> {
    let path = hot.join("events.jsonl");
    match std::fs::symlink_metadata(&path) {
        Ok(meta) => {
            if !meta.file_type().is_file() {
                bail!("{} is not a regular file", path.display());
            }
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create(false).truncate(false);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.custom_flags(libc::O_NOFOLLOW);
            }
            let file = opts
                .open(&path)
                .with_context(|| format!("cannot open {}", path.display()))?;
            if !file.metadata()?.is_file() {
                bail!("{} is not a regular file", path.display());
            }
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let probe = hot.join(format!(".events-writable-{}.tmp", ulid::Ulid::new()));
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&probe)
                .with_context(|| format!("cannot open {}", path.display()))?;
            std::fs::remove_file(&probe)
                .with_context(|| format!("cannot remove probe {}", probe.display()))?;
            Ok(())
        }
        Err(error) => {
            Err(anyhow::Error::new(error).context(format!("cannot stat {}", path.display())))
        }
    }
}

pub(super) fn verify_prepared_log(hot: &Path, expected: &str) -> Result<()> {
    if event_log_bytes(hot)? != expected {
        bail!("published journal events failed read-back verification");
    }
    check_event_tail(hot, expected.as_bytes())
}

/// A complete staged body acquires its final name without replacing any file.
pub(super) fn publish_exclusive_body(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().context("promotion body has no parent")?;
    if path.try_exists()? {
        if std::fs::read(path)? != bytes {
            bail!("destination body changed after preparation; recovery refuses");
        }
        sync_exclusive_body(path)?;
        return sync_exclusive_body(dir);
    }
    let staged = dir.join(format!(".exchange-{}.body", ulid::Ulid::new()));
    publish_exchange_file(&staged, bytes)?;
    let result = std::fs::hard_link(&staged, path);
    std::fs::remove_file(&staged)?;
    result.with_context(|| format!("cannot publish exclusive body {}", path.display()))?;
    sync_exclusive_body(dir)?;
    Ok(())
}

#[cfg(test)]
thread_local! {
    pub(super) static BODY_SYNC_FAILURE: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
    pub(super) static BODY_SYNCS: std::cell::RefCell<Vec<PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub(super) fn sync_exclusive_body(path: &Path) -> Result<()> {
    #[cfg(test)]
    {
        BODY_SYNCS.with(|paths| paths.borrow_mut().push(path.to_path_buf()));
        if BODY_SYNC_FAILURE.with(|failure| failure.borrow().as_deref() == Some(path)) {
            bail!("injected body sync failure");
        }
    }
    File::open(path)?.sync_all().map_err(Into::into)
}

pub(super) fn promotion_intent(project: &Path, filename: &str) -> PathBuf {
    project.join(".promotions").join(format!("{filename}.json"))
}

pub(super) fn prepared_event_log(hot: &Path, event: &JournalEvent) -> Result<(String, String)> {
    let current = event_log_bytes(hot)?;
    let mut basis = current.clone();
    let line = format!("{}\n", serde_json::to_string(event)?);
    if !basis.is_empty() && !basis.ends_with('\n') {
        let boundary = basis.rfind('\n').map_or(0, |index| index + 1);
        if !line.starts_with(&basis[boundary..]) {
            check_event_tail(hot, basis.as_bytes())?;
        }
        basis.truncate(boundary);
    }
    let present = basis.lines().any(|record| {
        serde_json::from_str::<serde_json::Value>(record).ok() == serde_json::to_value(event).ok()
    });
    if !present {
        basis.push_str(&line);
    }
    Ok((basis, current))
}

pub(super) fn stage_memory_promotion(
    project: &Path,
    filename: &str,
    prepared: &MemoryPromotion,
) -> Result<()> {
    let global = &prepared.global;
    if global != &config::global_journal_dir()? {
        bail!("global journal changed after promotion preparation; recovery refuses");
    }
    if std::fs::read_to_string(project.join(filename))? != prepared.body {
        bail!("source body changed after promotion preparation; recovery refuses");
    }
    let successor = prepared
        .promoted
        .file
        .as_deref()
        .context("promotion has no destination")?;
    if successor.contains(['/', '\\'])
        || parse_artifact_name(successor).is_none()
        || prepared.consumed.file.as_deref() != Some(filename)
    {
        bail!("invalid pending memory promotion; recovery refuses");
    }
    let artifact = crate::journal_exchange::BundledArtifact {
        file: successor.to_string(),
        storage: crate::journal_exchange::HOT_STORAGE.to_string(),
        digest: crate::journal_exchange::body_digest(&prepared.body),
        body: prepared.body.clone(),
        events: vec![serde_json::value::to_raw_value(&prepared.promoted)?],
    };
    let current = exchange_body_digest(global, &artifact)?;
    if current
        .as_deref()
        .is_some_and(|digest| digest != artifact.digest)
    {
        bail!("destination body changed after promotion preparation; recovery refuses");
    }
    let (events, events_basis) = prepared_event_log(global, &prepared.promoted)?;
    let (source_events, source_basis) = prepared_event_log(project, &prepared.consumed)?;
    let source_records: Vec<JournalEvent> = source_basis
        .lines()
        .filter_map(|line| serde_json::from_str::<JournalEvent>(line).ok())
        .filter(JournalEvent::known)
        .collect();
    ensure_storage_settled(project, &source_records, filename)?;
    if is_consumed(&source_records, filename)
        && !promotion_event_recorded(&source_records, &prepared.consumed)?
    {
        bail!("source was consumed outside the pending promotion; recovery refuses");
    }
    if !open_artifact_claims(&source_records, filename).is_empty()
        || !unanswered_questions(&source_records, filename).is_empty()
    {
        bail!("source claims or questions changed after promotion preparation; recovery refuses");
    }
    let global_records: Vec<JournalEvent> = events_basis
        .lines()
        .filter_map(|line| serde_json::from_str::<JournalEvent>(line).ok())
        .filter(JournalEvent::known)
        .collect();
    if current.is_none()
        && (promotion_event_recorded(&global_records, &prepared.promoted)?
            || promotion_event_recorded(&source_records, &prepared.consumed)?)
    {
        bail!("recorded promotion destination is missing; recovery refuses");
    }
    let mut staged_attachments = Vec::new();
    for id in attachments::referenced_for_artifact(&prepared.body, &source_records, filename) {
        attachments::check_destination_available(global, &id)?;
        match attachments::read_verified(project, &id) {
            attachments::ReadOutcome::Available { bytes, .. } => {
                staged_attachments.push(StagedAttachment {
                    storage: crate::journal_exchange::HOT_STORAGE.to_string(),
                    attachment: attachments::BundledAttachment::from_verified(&id, &bytes),
                });
            }
            attachments::ReadOutcome::Missing => {
                bail!(
                    "{filename} references {}, which is missing from {}; cannot promote",
                    id.rel_path(),
                    project.display()
                );
            }
            attachments::ReadOutcome::Corrupt(reason) => {
                bail!(
                    "{filename} references {}, which is corrupt ({reason}); cannot promote",
                    id.rel_path()
                );
            }
        }
    }
    let pending = ExchangeTransaction {
        bodies: vec![artifact],
        body_bases: Some(vec![None]),
        attachments: staged_attachments,
        events,
        events_basis: Some(events_basis),
        events_delta: None,
        receipt: None,
        promotion: Some(PromotionCommit {
            project: project.to_path_buf(),
            filename: filename.to_string(),
            prepared: prepared.clone(),
            events: source_events,
            events_basis: source_basis,
        }),
        spooled: None,
    };
    publish_exchange_file(
        &exchange_pending_path(global),
        &serde_json::to_vec(&pending)?,
    )
}

pub(super) fn recover_memory_promotion(project: &Path, filename: &str) -> Result<()> {
    let intent = promotion_intent(project, filename);
    let bytes = match std::fs::read(&intent) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let prepared: MemoryPromotion = serde_json::from_slice(&bytes)?;
    if prepared.global != config::global_journal_dir()? {
        bail!("global journal changed after promotion preparation; recovery refuses");
    }
    let (_transition_a, _transition_b) = lock_two_journal_files_for_exchange(
        project,
        &prepared.global,
        JOURNAL_TRANSITION_LOCK,
        "transition",
    )?;
    let (_events_a, _events_b) = lock_two_journal_files_for_exchange(
        project,
        &prepared.global,
        JOURNAL_EVENTS_LOCK,
        "events",
    )?;
    if !intent.try_exists()? {
        return Ok(());
    }
    if !exchange_pending_path(&prepared.global).try_exists()? {
        if committed_memory_promotion(project, filename, &prepared)? {
            std::fs::remove_file(&intent)?;
            File::open(intent.parent().context("promotion intent has no parent")?)?.sync_all()?;
            return Ok(());
        }
        stage_memory_promotion(project, filename, &prepared)?;
    } else {
        let pending: ExchangeTransaction =
            serde_json::from_slice(&std::fs::read(exchange_pending_path(&prepared.global))?)?;
        if !pending
            .promotion
            .as_ref()
            .is_some_and(|commit| commit.project == project && commit.filename == filename)
        {
            bail!("journal exchange is incomplete; finish its import before promotion recovery");
        }
    }
    finish_exchange_transaction(&prepared.global)
}

/// Exact committed relations need only metadata cleanup, even after archival.
pub(super) fn committed_memory_promotion(
    project: &Path,
    filename: &str,
    prepared: &MemoryPromotion,
) -> Result<bool> {
    let successor = prepared
        .promoted
        .file
        .as_deref()
        .context("promotion has no destination")?;
    if filename.contains(['/', '\\'])
        || parse_artifact_name(filename).is_none()
        || successor.contains(['/', '\\'])
        || parse_artifact_name(successor).is_none()
        || prepared.consumed.file.as_deref() != Some(filename)
    {
        bail!("invalid pending memory promotion; recovery refuses");
    }
    for dir in [project, prepared.global.as_path()] {
        let bytes = event_log_raw(dir)?;
        if !bytes.is_empty() && !bytes.ends_with(b"\n") {
            return Ok(false);
        }
    }
    let source_events = read_events(project)?;
    let destination_events = read_events(&prepared.global)?;
    if !promotion_event_recorded(&source_events, &prepared.consumed)?
        || !promotion_event_recorded(&destination_events, &prepared.promoted)?
    {
        return Ok(false);
    }
    for (dir, file, events) in [
        (project, filename, source_events),
        (prepared.global.as_path(), successor, destination_events),
    ] {
        ensure_storage_settled(dir, &events, file)?;
        let path = artifact_body_path(dir, file)
            .context("recorded promotion body is missing; recovery refuses")?;
        if std::fs::read(path)? != prepared.body.as_bytes() {
            bail!("committed promotion body changed after preparation; recovery refuses");
        }
    }
    Ok(true)
}

/// Ordinary writers settle prepared appends and promotions before taking their lock.
pub(super) fn recover_journal_writes(hot: &Path) -> Result<()> {
    recover_journal_writes_inner(hot, holds_transition_lock(hot))
}

pub(super) fn recover_journal_writes_inner(
    hot: &Path,
    skip_transition_recovery: bool,
) -> Result<()> {
    let path = exchange_pending_path(hot);
    // A concurrent writer can finish and remove its intent before this
    // reader opens it. The lock holder rechecks the current transaction.
    let intent = match std::fs::read(&path) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    if let Some(bytes) = intent {
        let pending: ExchangeTransaction = serde_json::from_slice(&bytes)?;
        if let Some(commit) = &pending.promotion {
            if !skip_transition_recovery
                && !holds_transition_lock(hot)
                && !holds_transition_lock(&commit.project)
            {
                if promotion_intent(&commit.project, &commit.filename).try_exists()? {
                    recover_memory_promotion(&commit.project, &commit.filename)?;
                } else {
                    let (_transition_a, _transition_b) = lock_two_journal_files_for_exchange(
                        &commit.project,
                        hot,
                        JOURNAL_TRANSITION_LOCK,
                        "transition",
                    )?;
                    let (_events_a, _events_b) = lock_two_journal_files_for_exchange(
                        &commit.project,
                        hot,
                        JOURNAL_EVENTS_LOCK,
                        "events",
                    )?;
                    if path.try_exists()? {
                        let current: ExchangeTransaction =
                            serde_json::from_slice(&std::fs::read(&path)?)?;
                        if current.promotion.as_ref().is_some_and(|current| {
                            current.project == commit.project && current.filename == commit.filename
                        }) {
                            finish_exchange_transaction(hot)?;
                        } else {
                            ensure_exchange_settled(hot)?;
                        }
                    }
                }
            }
        } else if pending.receipt.is_none() {
            let _events = lock_journal_file_for_exchange(hot, JOURNAL_EVENTS_LOCK, "events")?;
            if path.try_exists()? {
                let current: ExchangeTransaction = serde_json::from_slice(&std::fs::read(&path)?)?;
                if current.receipt.is_some() || current.promotion.is_some() {
                    ensure_exchange_settled(hot)?;
                }
                finish_exchange_transaction(hot)?;
            }
        }
    }
    if !skip_transition_recovery && !holds_transition_lock(hot) {
        let intents = hot.join(".promotions");
        if intents.is_dir() {
            for entry in std::fs::read_dir(intents)? {
                let name = entry?.file_name().to_string_lossy().into_owned();
                if let Some(filename) = name.strip_suffix(".json") {
                    recover_memory_promotion(hot, filename)?;
                }
            }
        }
    }
    Ok(())
}

pub(super) fn exchange_body_digest(
    hot: &Path,
    artifact: &crate::journal_exchange::BundledArtifact,
) -> Result<Option<String>> {
    let dir = if artifact.storage == crate::journal_exchange::COLD_STORAGE {
        archive_dir(hot)
    } else {
        hot.to_path_buf()
    };
    let path = dir.join(&artifact.file);
    path.is_file().then(|| body_digest(&path)).transpose()
}

/// Publish complete bytes by rename, preserving permissions and syncing the
/// directory and its parent: an intent has to survive a power loss before the
/// write it covers begins, whoever created the directory.
pub(super) fn publish_exchange_file(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write as _;
    let dir = path
        .parent()
        .context("journal exchange file has no parent")?;
    std::fs::create_dir_all(dir)?;
    if let Some(parent) = dir.parent() {
        File::open(parent)?.sync_all()?;
    }
    let staging = dir.join(format!(".exchange-{}.tmp", ulid::Ulid::new()));
    let mut created = false;
    let result = (|| -> Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staging)?;
        created = true;
        if let Ok(metadata) = std::fs::metadata(path) {
            file.set_permissions(metadata.permissions())?;
        }
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&staging, path)?;
        File::open(dir)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() && created {
        let _ = std::fs::remove_file(&staging);
    }
    result.with_context(|| format!("cannot publish {}", path.display()))
}

/// A live claim arriving with a bundle on an artifact a live local claim
/// holds. Resolution is the ordinary takeover path; the import records
/// nothing on either claim's behalf.
pub(super) struct ExchangeClaimContest {
    file: String,
    local_replica: String,
    local_owner: String,
    incoming_replica: String,
    incoming_owner: String,
}

impl ExchangeClaimContest {
    fn render(&self) -> String {
        format!(
            "claim contest on artifact {}: replica {} holds a live local claim by {}; \
             incoming replica {} holds a live claim by {}",
            self.file,
            self.local_replica,
            self.local_owner,
            self.incoming_replica,
            self.incoming_owner
        )
    }
}

pub(super) fn exchange_claim_contest(
    local_events: &[JournalEvent],
    new_events: &[JournalEvent],
    file: &str,
    local_replica: &ReplicaIdentity,
    source_replica: &ReplicaIdentity,
    now: DateTime<Utc>,
) -> Option<ExchangeClaimContest> {
    let local = artifact_claims(local_events, file);
    let local_live = local
        .iter()
        .find(|claim| claim.is_open() && state::claim_timing_at(&claim.state, now).active)?;
    let incoming = artifact_claims(new_events, file);
    let incoming_live = incoming
        .iter()
        .find(|claim| claim.is_open() && state::claim_timing_at(&claim.state, now).active)?;
    if local
        .iter()
        .any(|claim| claim.state.claim_id == incoming_live.state.claim_id)
    {
        return None;
    }
    Some(ExchangeClaimContest {
        file: file.to_string(),
        local_replica: local_replica.name.clone(),
        local_owner: local_live.state.owner.actor.clone(),
        incoming_replica: source_replica.name.clone(),
        incoming_owner: incoming_live.state.owner.actor.clone(),
    })
}
