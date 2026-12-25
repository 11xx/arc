//! The versioned file that carries selected journal artifacts between
//! replicas.
//!
//! A bundle holds artifact bodies beside the journal events recorded about
//! them, each body digested, and names the replica that exported it. A
//! receipt written into the receiving journal records the bundle digest and
//! source replica and admitted artifacts. A completed receipt makes a repeated
//! import a no-op; a partial receipt leaves the rest eligible for admission. Neither
//! carries a journal directory path: a journal location is local to the
//! machine that holds it.

use crate::ids;
use crate::journal::attachments::{referenced_in_body, AttachmentId, BundledAttachment};
use crate::journal::{artifact_references, parse_artifact_name, ArtifactReference, JournalEvent};
use crate::replica::{validate_identity, ReplicaIdentity};
use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::value::RawValue;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) const BUNDLE_SCHEMA: &str = "arc-journal-bundle/2";
pub(crate) const IMPORT_RECEIPT_SCHEMA: &str = "arc-journal-exchange-import/1";
pub(crate) const HOT_STORAGE: &str = "hot";
pub(crate) const COLD_STORAGE: &str = "cold";

/// One artifact and the events the exporting journal recorded about it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BundledArtifact {
    pub(crate) file: String,
    /// Where the exporting journal held the body: `hot` or `cold`.
    pub(crate) storage: String,
    pub(crate) body: String,
    /// `sha256:` over the body, the same spelling the journal records for a
    /// body digest.
    pub(crate) digest: String,
    /// Opaque payloads retain their fields and serialization order for checksum
    /// validation even when this reader cannot understand them.
    #[serde(deserialize_with = "deserialize_events")]
    pub(crate) events: Vec<Box<RawValue>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct JournalBundle {
    pub(crate) schema: String,
    pub(crate) project_id: String,
    pub(crate) source_replica: ReplicaIdentity,
    /// Checksum over the artifacts (and any bundled attachments) as carried, so
    /// a bundle altered after it was written is refused rather than imported.
    pub(crate) artifacts_sha256: String,
    pub(crate) artifacts: Vec<BundledArtifact>,
    /// Content-addressed raster image attachments referenced by the bundled
    /// artifacts, sorted by canonical relative path.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) attachments: Vec<BundledAttachment>,
}

/// One artifact a receipt says arrived, with the digest it arrived at and how
/// many of its events were new here.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ImportedArtifact {
    pub(crate) file: String,
    pub(crate) storage: String,
    pub(crate) digest: String,
    pub(crate) events: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ImportReceipt {
    pub(crate) schema: String,
    pub(crate) bundle_sha256: String,
    pub(crate) source_replica: ReplicaIdentity,
    pub(crate) imported_by: ReplicaIdentity,
    pub(crate) imported_at: DateTime<Utc>,
    pub(crate) artifacts: Vec<ImportedArtifact>,
}

/// Formatting whitespace is excluded from bundle checksums; event tokens,
/// including object key order and string escapes, retain their bytes.
pub(crate) fn compact_event(raw: &str) -> Result<Box<RawValue>> {
    let mut in_string = false;
    let mut escaped = false;
    let compact: String = raw
        .chars()
        .filter(|&character| {
            if in_string {
                if escaped {
                    escaped = false;
                } else if character == '\\' {
                    escaped = true;
                } else if character == '"' {
                    in_string = false;
                }
                true
            } else if character == '"' {
                in_string = true;
                true
            } else {
                !matches!(character, ' ' | '\t' | '\r' | '\n')
            }
        })
        .collect();
    Ok(RawValue::from_string(compact)?)
}

fn deserialize_events<'de, D>(deserializer: D) -> std::result::Result<Vec<Box<RawValue>>, D::Error>
where
    D: Deserializer<'de>,
{
    Vec::<Box<RawValue>>::deserialize(deserializer)?
        .into_iter()
        .map(|raw| compact_event(raw.get()).map_err(serde::de::Error::custom))
        .collect()
}

impl BundledArtifact {
    pub(crate) fn understood_events(&self) -> Result<Vec<JournalEvent>> {
        self.events
            .iter()
            .map(|value| {
                let event: JournalEvent = serde_json::from_str(value.get())?;
                if !event.known() {
                    bail!("{} carries an unsupported journal event", self.file);
                }
                Ok(event)
            })
            .collect()
    }

    fn unsupported_events(&self) -> Vec<String> {
        self.events
            .iter()
            .filter(|value| {
                serde_json::from_str::<JournalEvent>(value.get())
                    .map_or(true, |event| !event.known())
            })
            .map(|raw| {
                let value: serde_json::Value =
                    serde_json::from_str(raw.get()).expect("raw journal events contain valid JSON");
                format!(
                    "unsupported event kind {:?} in schema {:?}",
                    value["event"].as_str().unwrap_or_default(),
                    value["schema"].as_str().unwrap_or_default()
                )
            })
            .collect()
    }
}

#[derive(Clone, Copy)]
enum Direction {
    Export,
    Import,
}

impl JournalBundle {
    /// Assemble a bundle from the artifacts an export selected, sorted so the
    /// same selection produces the same bytes.
    pub(crate) fn new(
        project_id: String,
        source_replica: ReplicaIdentity,
        mut artifacts: Vec<BundledArtifact>,
        mut attachments: Vec<BundledAttachment>,
    ) -> Result<Self> {
        artifacts.sort_by(|left, right| left.file.cmp(&right.file));
        attachments.sort_by(|left, right| left.path.cmp(&right.path));
        attachments.dedup_by(|left, right| left.path == right.path);
        let bundle = Self {
            schema: BUNDLE_SCHEMA.to_string(),
            project_id,
            source_replica,
            artifacts_sha256: artifacts_digest(&artifacts, &attachments)?,
            artifacts,
            attachments,
        };
        bundle.validate(Direction::Export)?;
        Ok(bundle)
    }

    pub(crate) fn to_bytes(&self) -> Result<Vec<u8>> {
        let mut bytes = serde_json::to_vec_pretty(self)?;
        bytes.push(b'\n');
        Ok(bytes)
    }

    /// The identity a receipt keys an import by: a digest of the parsed
    /// bundle, so reformatting the file does not change what it is.
    pub(crate) fn digest(&self) -> Result<String> {
        Ok(hex::encode(Sha256::digest(serde_json::to_vec(self)?)))
    }

    pub(crate) fn parse(bytes: &[u8]) -> Result<Self> {
        let bundle: JournalBundle =
            serde_json::from_slice(bytes).context("malformed journal bundle")?;
        if bundle.schema != BUNDLE_SCHEMA && bundle.schema != "arc-journal-bundle/1" {
            bail!(
                "unsupported journal bundle schema {:?}; expected {BUNDLE_SCHEMA:?}",
                bundle.schema
            );
        }
        bundle.validate(Direction::Import)?;
        Ok(bundle)
    }

    /// Admission preserves each artifact and the closure of its references.
    #[cfg(test)]
    pub(crate) fn held_back(&self) -> Result<BTreeMap<String, Vec<String>>> {
        self.held_back_with(BTreeMap::new())
    }

    /// `held_back`, starting from artifacts the receiving journal itself
    /// refuses, such as those it relocated: what references them is held
    /// back with them.
    pub(crate) fn held_back_with(
        &self,
        refused: BTreeMap<String, Vec<String>>,
    ) -> Result<BTreeMap<String, Vec<String>>> {
        let mut held: BTreeMap<String, Vec<String>> = self
            .artifacts
            .iter()
            .filter_map(|artifact| {
                let mut reasons = artifact.unsupported_events();
                reasons.extend(refused.get(&artifact.file).cloned().unwrap_or_default());
                (!reasons.is_empty()).then(|| (artifact.file.clone(), reasons))
            })
            .collect();
        loop {
            let mut changed = false;
            for artifact in &self.artifacts {
                if held.contains_key(&artifact.file) {
                    continue;
                }
                for event in artifact.understood_events()? {
                    for reference in artifact_references(&event)? {
                        if let ArtifactReference::Local(file) = reference {
                            if let Some(reasons) = held.get(&file) {
                                let reasons = reasons
                                    .iter()
                                    .map(|reason| format!("references {file}: {reason}"))
                                    .collect();
                                held.insert(artifact.file.clone(), reasons);
                                changed = true;
                                break;
                            }
                        }
                    }
                    if held.contains_key(&artifact.file) {
                        break;
                    }
                }
            }
            if !changed {
                return Ok(held);
            }
        }
    }

    fn validate(&self, direction: Direction) -> Result<()> {
        ids::validate_id_component(&self.project_id)?;
        validate_identity(&self.source_replica)?;
        if self.artifacts.is_empty() {
            bail!("journal bundle carries no artifacts");
        }
        let mut files = BTreeSet::new();
        for artifact in &self.artifacts {
            validate_artifact(artifact)?;
            if !files.insert(artifact.file.as_str()) {
                bail!("journal bundle carries {} more than once", artifact.file);
            }
        }
        let mut carried_attachments = BTreeSet::new();
        for attachment in &self.attachments {
            let (id, _) = attachment.validate_and_decode()?;
            if !carried_attachments.insert(id) {
                bail!(
                    "journal bundle carries attachment {} more than once",
                    attachment.path
                );
            }
        }
        if artifacts_digest(&self.artifacts, &self.attachments)? != self.artifacts_sha256 {
            bail!("journal bundle artifact checksum does not match");
        }
        let mut known = Vec::new();
        for artifact in &self.artifacts {
            validate_events(artifact, &files, &mut known, direction)?;
            validate_attachment_references(artifact, &carried_attachments)?;
        }
        validate_bundle_decision_bases(&known)?;
        crate::journal::relations::validate_bundle(&self.artifacts, &known)
    }
}

/// Every bundled `decision_basis` adopting a position on a resolved discussion
/// must name a non-acceptance position recorded on that bundled discussion.
fn validate_bundle_decision_bases(known: &[JournalEvent]) -> Result<()> {
    let mut positions_by_file: BTreeMap<&str, BTreeMap<&str, bool>> = BTreeMap::new();
    for event in known {
        if event.event == "position" {
            if let (Some(file), Some(pos_id)) =
                (event.file.as_deref(), event.position_id.as_deref())
            {
                positions_by_file
                    .entry(file)
                    .or_default()
                    .insert(pos_id, event.accepts.is_some());
            }
        }
    }
    for event in known {
        let Some(basis) = &event.decision_basis else {
            continue;
        };
        let (Some(resolves), Some(pos_id)) = (
            basis.resolves.as_deref(),
            basis.accepted_position.as_deref(),
        ) else {
            continue;
        };
        let source = event.file.as_deref().unwrap_or("event");
        match positions_by_file.get(resolves).and_then(|m| m.get(pos_id)) {
            None => bail!(
                "journal bundle artifact {source} decision basis adopts {pos_id}, which is not \
                 recorded on {resolves}"
            ),
            Some(true) => bail!(
                "journal bundle artifact {source} decision basis adopts {pos_id} on {resolves}, \
                 which is itself an acceptance"
            ),
            Some(false) => {}
        }
    }
    Ok(())
}

/// Every attachment referenced by a bundled artifact's body or understood
/// events must be carried in the bundle.
fn validate_attachment_references(
    artifact: &BundledArtifact,
    carried: &BTreeSet<AttachmentId>,
) -> Result<()> {
    let mut needed = referenced_in_body(&artifact.body);
    for raw in &artifact.events {
        let Ok(event) = serde_json::from_str::<JournalEvent>(raw.get()) else {
            continue;
        };
        if !event.known() {
            continue;
        }
        for att in &event.attachments {
            if let Some(id) = AttachmentId::parse_rel_path(&att.path) {
                needed.insert(id);
            }
        }
    }
    for id in needed {
        if !carried.contains(&id) {
            bail!(
                "journal bundle artifact {} references {}, which the bundle does not carry",
                artifact.file,
                id.rel_path()
            );
        }
    }
    Ok(())
}

/// Every artifact reference one bundled event makes must resolve inside the
/// bundle, so an import cannot install a record that points at a journal it
/// does not hold.
fn validate_events(
    artifact: &BundledArtifact,
    files: &BTreeSet<&str>,
    known: &mut Vec<JournalEvent>,
    direction: Direction,
) -> Result<()> {
    let mut seen = BTreeSet::new();
    let mut artifact_positions: BTreeMap<String, bool> = BTreeMap::new();
    let mut accepted_targets: Vec<(String, String)> = Vec::new();
    for event in &artifact.events {
        let Ok(event) = serde_json::from_str::<JournalEvent>(event.get()) else {
            continue;
        };
        if !event.known() {
            continue;
        }
        // Import compares the same bytes as the receiving physical log.
        // Export preserves distinct encodings of historical records.
        if matches!(direction, Direction::Import)
            && artifact.events.len() > 1
            && !seen.insert(serde_json::to_vec(&event)?)
        {
            bail!(
                "journal bundle artifact {} carries a duplicate event",
                artifact.file
            );
        }
        if event.event == "position" {
            if let Some(pos_id) = event.position_id.as_ref() {
                artifact_positions.insert(pos_id.clone(), event.accepts.is_some());
            }
            if let Some(target_id) = event.accepts.as_ref() {
                accepted_targets.push((
                    event
                        .position_id
                        .clone()
                        .unwrap_or_else(|| "position".to_string()),
                    target_id.clone(),
                ));
            }
        }
        for reference in artifact_references(&event)? {
            match reference {
                ArtifactReference::Local(referenced) => {
                    if !files.contains(referenced.as_str()) {
                        bail!(
                            "journal bundle artifact {} references {referenced}, which the \
                             bundle does not carry",
                            artifact.file
                        );
                    }
                }
                ArtifactReference::ForeignProject { file, project } => bail!(
                    "journal bundle artifact {} records a decision in {file} from project \
                     {project}, which a bundle for one logical project cannot carry",
                    artifact.file
                ),
            }
        }
        known.push(event);
    }
    for (source_id, target_id) in accepted_targets {
        match artifact_positions.get(&target_id) {
            None => bail!(
                "journal bundle artifact {} position {source_id} accepts {target_id}, which is \
                 not recorded on {}",
                artifact.file,
                artifact.file
            ),
            Some(true) => bail!(
                "journal bundle artifact {} position {source_id} accepts {target_id}, which is \
                 itself an acceptance",
                artifact.file
            ),
            Some(false) => {}
        }
    }
    Ok(())
}

fn validate_artifact(artifact: &BundledArtifact) -> Result<()> {
    if artifact.file.contains(['/', '\\']) || parse_artifact_name(&artifact.file).is_none() {
        bail!(
            "journal bundle artifact {:?} is not a journal artifact name \
             (<timestamp>-<topic>-<kind>.md)",
            artifact.file
        );
    }
    if artifact.storage != HOT_STORAGE && artifact.storage != COLD_STORAGE {
        bail!(
            "journal bundle artifact {} names unknown storage {:?}",
            artifact.file,
            artifact.storage
        );
    }
    if artifact.digest != body_digest(&artifact.body) {
        bail!(
            "journal bundle artifact {} does not match its digest",
            artifact.file
        );
    }
    let mut seen = BTreeSet::new();
    for raw in &artifact.events {
        let event: serde_json::Value = serde_json::from_str(raw.get())?;
        if event.get("deployment").is_some() {
            let typed: JournalEvent = serde_json::from_str(raw.get())?;
            if !typed.known() || typed.deployment.is_none() {
                bail!("invalid deployment evidence");
            }
        }
        if !event["event"].is_string() || !event["schema"].is_string() {
            bail!(
                "journal bundle artifact {} carries an event without a kind or schema",
                artifact.file
            );
        }
        if event["file"].as_str() != Some(artifact.file.as_str()) {
            bail!(
                "journal bundle artifact {} carries an event recorded about {:?}",
                artifact.file,
                event["file"].as_str().unwrap_or("no artifact")
            );
        }
        if !seen.insert(serde_json::to_vec(&event)?) {
            bail!(
                "journal bundle artifact {} carries a duplicate event",
                artifact.file
            );
        }
    }
    Ok(())
}

/// `sha256:` over one artifact body, the spelling the journal already uses
/// for a body digest.
pub(crate) fn body_digest(body: &str) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(body.as_bytes())))
}

fn artifacts_digest(
    artifacts: &[BundledArtifact],
    attachments: &[BundledAttachment],
) -> Result<String> {
    let mut hasher = Sha256::new();
    for artifact in artifacts {
        hasher.update(serde_json::to_vec(artifact)?);
        hasher.update(b"\n");
    }
    if !attachments.is_empty() {
        hasher.update(b"\0attachments\n");
        for attachment in attachments {
            hasher.update(serde_json::to_vec(attachment)?);
            hasher.update(b"\n");
        }
    }
    Ok(hex::encode(hasher.finalize()))
}

/// A recorded rewrite of an artifact body: its whole-body digests before and
/// after, and each section that changed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Redaction {
    pub(crate) before: String,
    pub(crate) after: String,
    pub(crate) sections: Vec<RedactedSection>,
}

/// One section a redaction rewrote: [`BASE_SECTION`] for the text before the
/// first appended entry, or the exchange identity of an appended entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RedactedSection {
    pub(crate) id: String,
    pub(crate) before: String,
    pub(crate) after: String,
}

impl Redaction {
    pub(crate) fn well_formed(&self) -> bool {
        let digest = |value: &str| {
            value
                .strip_prefix("sha256:")
                .is_some_and(|hex| hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
        };
        digest(&self.before)
            && digest(&self.after)
            && self.before != self.after
            && !self.sections.is_empty()
            && self.sections.iter().all(|section| {
                !section.id.is_empty()
                    && digest(&section.before)
                    && digest(&section.after)
                    && section.before != section.after
            })
    }
}

/// The section identity of an artifact's text before its first appended entry.
pub(crate) const BASE_SECTION: &str = "base";

/// Every recorded rewrite of each section, as before/after digest edges.
#[derive(Default)]
struct Rewrites(BTreeMap<String, Vec<(String, String)>>);

impl Rewrites {
    fn of<'a>(events: impl IntoIterator<Item = &'a JournalEvent>) -> Self {
        let mut rewrites = Self::default();
        for redaction in events.into_iter().filter_map(JournalEvent::redaction) {
            for section in &redaction.sections {
                let edges = rewrites.0.entry(section.id.clone()).or_default();
                let edge = (section.before.clone(), section.after.clone());
                if !edges.contains(&edge) {
                    edges.push(edge);
                }
            }
        }
        rewrites
    }

    /// Whether a redaction recorded `digest` as a revision of section `id`.
    fn records(&self, id: &str, digest: &str) -> bool {
        self.0
            .get(id)
            .is_some_and(|edges| edges.iter().any(|(b, a)| b == digest || a == digest))
    }

    /// Whether recorded redactions lead from `from` to `to` for section `id`.
    fn leads(&self, id: &str, from: &str, to: &str) -> bool {
        let Some(edges) = self.0.get(id) else {
            return false;
        };
        let mut reached = vec![from.to_string()];
        let mut index = 0;
        while index < reached.len() {
            for (before, after) in edges {
                if *before == reached[index] && !reached.contains(after) {
                    reached.push(after.clone());
                }
            }
            index += 1;
        }
        reached[1..].iter().any(|digest| digest == to)
    }

    /// The later of two revisions of one section: equal text, or the one a
    /// recorded redaction strictly leads to without a cycle. Cyclic or
    /// unrelated revisions return `None` so a cycle can never restore
    /// redacted text.
    fn later<'a>(&self, id: &str, held: &'a str, incoming: &'a str) -> Option<&'a str> {
        if held == incoming {
            return Some(held);
        }
        let (held_digest, incoming_digest) = (body_digest(held), body_digest(incoming));
        let held_to_incoming = self.leads(id, &held_digest, &incoming_digest);
        let incoming_to_held = self.leads(id, &incoming_digest, &held_digest);
        match (held_to_incoming, incoming_to_held) {
            (true, false) => Some(incoming),
            (false, true) => Some(held),
            (true, true) | (false, false) => None,
        }
    }
}

struct RevisionBlock<'a> {
    id: String,
    timestamp: DateTime<Utc>,
    start: usize,
    body: &'a str,
    event: Vec<u8>,
}

struct Revision<'a> {
    base: &'a str,
    blocks: Vec<RevisionBlock<'a>>,
}

/// One section of an artifact body: its identity and byte range.
pub(crate) struct Section {
    pub(crate) id: String,
    pub(crate) start: usize,
    pub(crate) end: usize,
}

/// The sections of `body`: the base, then each appended entry its recorded
/// event identifies, in body order.
pub(crate) fn sections(body: &str, events: &[JournalEvent]) -> Result<Vec<Section>> {
    let revision = revision(body, events, &Rewrites::of(events))?;
    let mut sections = vec![Section {
        id: BASE_SECTION.to_string(),
        start: 0,
        end: revision.base.len(),
    }];
    for block in &revision.blocks {
        sections.push(Section {
            id: block.id.clone(),
            start: block.start,
            end: block.start + block.body.len(),
        });
    }
    Ok(sections)
}

/// Only sections identified by recorded append events participate in a merge.
/// The base and every shared section must retain their exact bytes, or be
/// related by a recorded redaction.
fn revision<'a>(
    body: &'a str,
    events: &[JournalEvent],
    rewrites: &Rewrites,
) -> Result<Revision<'a>> {
    let descriptors: Vec<_> = events
        .iter()
        .filter_map(|event| event.exchange_block().map(|block| (event, block)))
        .collect();
    let keyed = events
        .iter()
        .any(|event| event.evidence_payload_digest.is_some());
    let mut seen_headings = BTreeSet::new();
    let mut starts = Vec::new();
    let mut offset = 0;
    let mut fence: Option<(char, usize)> = None;
    for line in body.split_inclusive('\n') {
        let text = line.trim_end_matches(['\r', '\n']);
        // Both boundaries of a keyed block matter. Its heading or the
        // next recorded entry can terminate an unfinished code fence.
        if keyed && text.starts_with("### ") {
            if let Some((_, (heading, _, _, _))) = descriptors
                .iter()
                .find(|(_, (heading, _, _, _))| text.starts_with(heading))
            {
                if seen_headings.insert(heading) {
                    fence = None;
                }
            }
        }
        let trimmed = text.trim_start_matches(' ');
        if text.len() - trimmed.len() <= 3 {
            let character = trimmed.chars().next().unwrap_or(' ');
            let width = trimmed.chars().take_while(|c| *c == character).count();
            if let Some((opened, length)) = fence {
                if character == opened && width >= length && trimmed[width..].trim().is_empty() {
                    fence = None;
                }
                offset += line.len();
                continue;
            }
            if matches!(character, '`' | '~') && width >= 3 {
                fence = Some((character, width));
                offset += line.len();
                continue;
            }
        }
        if fence.is_none() {
            let matching: Vec<_> = descriptors
                .iter()
                .filter(|(_, (heading, _, _, _))| text.starts_with(heading))
                .collect();
            if !matching.is_empty() {
                if offset == 0 {
                    bail!("{text} (no unique append event)");
                }
                starts.push((offset - 1, text, matching));
            }
        }
        offset += line.len();
    }
    let base = &body[..starts.first().map_or(body.len(), |(offset, _, _)| *offset)];
    let mut blocks = Vec::new();
    let mut seen = BTreeSet::new();
    for (index, (start, heading, candidates)) in starts.iter().enumerate() {
        let end = starts
            .get(index + 1)
            .map_or(body.len(), |(offset, _, _)| *offset);
        let block = &body[*start..end];
        let digest = body_digest(block);
        let mut matching: Vec<_> = candidates
            .iter()
            .copied()
            .filter(|(_, (_, id, ts, recorded))| {
                if seen.contains(id.as_str()) {
                    return false;
                }
                if let Some(recorded) = recorded {
                    return digest == *recorded || rewrites.records(id, &digest);
                }
                // Answers without a digest bind by choice and second-resolution timestamp.
                !id.starts_with("answer:")
                    || ts.parse::<DateTime<Utc>>().is_ok_and(|ts| {
                        heading.ends_with(&format!(
                            ", {})",
                            ts.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
                        ))
                    })
            })
            .collect();
        matching.sort_by_key(|(_, (_, _, ts, _))| ts.parse::<DateTime<Utc>>().ok());
        let Some((event, (_, id, ts, recorded))) = matching.first().copied() else {
            let (_, (_, id, _, _)) = candidates[0];
            bail!("{id} (block digest differs from its event or duplicate block identity)");
        };
        if matching.len() > 1
            && !matching
                .iter()
                .all(|(_, (_, id, _, _))| id.starts_with("answer:"))
        {
            bail!("{heading} (no unique append event)");
        }
        if *recorded == Some(digest.as_str()) {
            event.check_withdrawal(block)?;
        }
        if event.evidence_payload_digest.is_some() {
            event.check_typed_binding()?;
            let original = recorded.context("missing evidence block digest")?;
            if digest == original {
                event
                    .check_evidence_payload(block)
                    .with_context(|| format!("invalid evidence receipt {id}"))?;
            } else if !rewrites.leads(id, original, &digest) {
                bail!("{id} (evidence rewrite does not descend from its receipt)");
            }
        }
        seen.insert(id.as_str());
        blocks.push(RevisionBlock {
            start: *start,
            id: id.clone(),
            timestamp: ts
                .parse()
                .with_context(|| format!("{id} (invalid event timestamp)"))?,
            body: block,
            event: serde_json::to_vec(event)?,
        });
    }
    for (_, (_, id, _, _)) in &descriptors {
        if !seen.contains(id.as_str()) {
            bail!("{id} (event has no appended block)");
        }
    }
    Ok(Revision { base, blocks })
}

/// The body both revisions grow into. A section the two sides hold
/// differently is taken from the side a recorded redaction leads to, so a
/// revision written before a redaction never restores what it removed.
pub(crate) fn merge_revision(
    held_body: &str,
    held_events: &[JournalEvent],
    incoming: &BundledArtifact,
) -> Result<String> {
    let incoming_events = incoming.understood_events()?;
    let rewrites = Rewrites::of(held_events.iter().chain(&incoming_events));
    let held = revision(held_body, held_events, &rewrites)?;
    let incoming_revision = revision(&incoming.body, &incoming_events, &rewrites)?;
    let Some(base) = rewrites.later(BASE_SECTION, held.base, incoming_revision.base) else {
        bail!("base");
    };
    let mut chosen: BTreeMap<&str, &str> = BTreeMap::new();
    let mut union = std::collections::BTreeMap::new();
    for block in &held.blocks {
        union.insert(block.id.as_str(), block);
    }
    for block in &incoming_revision.blocks {
        if let Some(local) = union.get(block.id.as_str()) {
            if local.event != block.event {
                bail!("{}", block.id);
            }
            let Some(text) = rewrites.later(&block.id, local.body, block.body) else {
                bail!("{}", block.id);
            };
            chosen.insert(block.id.as_str(), text);
        } else {
            union.insert(block.id.as_str(), block);
        }
    }
    let text = |block: &RevisionBlock<'_>| -> String {
        chosen
            .get(block.id.as_str())
            .copied()
            .unwrap_or(block.body)
            .to_string()
    };
    let assemble = |blocks: &[RevisionBlock<'_>]| -> String {
        let mut body = base.to_string();
        for block in blocks {
            body.push_str(&text(block));
        }
        body
    };
    let prefix = |left: &Revision<'_>, right: &Revision<'_>| {
        left.blocks.len() <= right.blocks.len()
            && left
                .blocks
                .iter()
                .zip(&right.blocks)
                .all(|(left, right)| left.id == right.id)
    };
    if prefix(&held, &incoming_revision) {
        return Ok(assemble(&incoming_revision.blocks));
    }
    if prefix(&incoming_revision, &held) {
        return Ok(assemble(&held.blocks));
    }
    let mut blocks: Vec<_> = union.into_values().collect();
    blocks.sort_by(|left, right| (left.timestamp, &left.id).cmp(&(right.timestamp, &right.id)));
    let mut merged = base.to_string();
    for block in blocks {
        merged.push_str(&text(block));
    }
    Ok(merged)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn struct_ordered_legacy_bundle_validates() {
        let bytes = br###"{
  "schema": "arc-journal-bundle/1",
  "project_id": "project-fixture",
  "source_replica": {
    "name": "origin",
    "repository_id": "repo-fixture"
  },
  "artifacts_sha256": "95057253866f506d57905839db1e8c8861165a2e8b6ed414a141ddabf349a378",
  "artifacts": [
    {
      "file": "20261010T120000Z-example-todo.md",
      "storage": "hot",
      "body": "# Example\n",
      "digest": "sha256:8ef0b048ad51a9d2ccaf9177716d7c83159a1d8c22fd37aa2b7d03c11b21b40d",
      "events": [
        {
          "schema": "journal-events/1",
          "ts": "2026-10-10T12:00:00Z",
          "harness": "codex",
          "session": "fixture-session",
          "topic": "example",
          "event": "note",
          "file": "20261010T120000Z-example-todo.md"
        }
      ]
    }
  ]
}"###;
        let bundle = JournalBundle::parse(bytes).unwrap();
        assert_eq!(
            serde_json::to_string(&bundle.artifacts[0].events[0]).unwrap(),
            r###"{"schema":"journal-events/1","ts":"2026-10-10T12:00:00Z","harness":"codex","session":"fixture-session","topic":"example","event":"note","file":"20261010T120000Z-example-todo.md"}"###
        );
        let returned = JournalBundle::parse(&bundle.to_bytes().unwrap()).unwrap();
        assert_eq!(bundle.digest().unwrap(), returned.digest().unwrap());
        assert!(bundle.held_back().unwrap().is_empty());
    }

    #[test]
    fn opaque_future_bundle_validates() {
        let bytes = br###"{
  "schema": "arc-journal-bundle/2",
  "project_id": "project-fixture",
  "source_replica": {
    "name": "origin",
    "repository_id": "repo-fixture"
  },
  "artifacts_sha256": "7911de98ac458d023ce455ca2a7e0471fa8f64b95fe7e4c7524b16bb768fff55",
  "artifacts": [
    {
      "file": "20261010T120000Z-example-todo.md",
      "storage": "hot",
      "body": "# Example\n",
      "digest": "sha256:8ef0b048ad51a9d2ccaf9177716d7c83159a1d8c22fd37aa2b7d03c11b21b40d",
      "events": [
        {
          "schema": "journal-events/99",
          "event": "future-observation",
          "file": "20261010T120000Z-example-todo.md",
          "payload": {
            "z": "space \\\" quote and \\ slash",
            "a": [
              1,
              true,
              null
            ]
          }
        }
      ]
    }
  ]
}"###;
        let bundle = JournalBundle::parse(bytes).unwrap();
        assert_eq!(
            serde_json::to_string(&bundle.artifacts[0].events[0]).unwrap(),
            r###"{"schema":"journal-events/99","event":"future-observation","file":"20261010T120000Z-example-todo.md","payload":{"z":"space \\\" quote and \\ slash","a":[1,true,null]}}"###
        );
        let returned = JournalBundle::parse(&bundle.to_bytes().unwrap()).unwrap();
        assert_eq!(bundle.digest().unwrap(), returned.digest().unwrap());
        assert_eq!(bundle.held_back().unwrap().len(), 1);
    }

    #[test]
    fn rewrites_later_refuses_cyclic_redaction_edges() {
        let original = "# Secret\n\ntoken=abc\n";
        let redacted = "# Secret\n\ntoken=[redacted]\n";
        let orig_digest = body_digest(original);
        let red_digest = body_digest(redacted);

        let acyclic = Rewrites(BTreeMap::from([(
            BASE_SECTION.to_string(),
            vec![(orig_digest.clone(), red_digest.clone())],
        )]));
        assert_eq!(
            acyclic.later(BASE_SECTION, original, redacted),
            Some(redacted)
        );
        assert_eq!(
            acyclic.later(BASE_SECTION, redacted, original),
            Some(redacted)
        );
        assert_eq!(
            acyclic.later(BASE_SECTION, redacted, redacted),
            Some(redacted)
        );

        let cyclic = Rewrites(BTreeMap::from([(
            BASE_SECTION.to_string(),
            vec![
                (orig_digest.clone(), red_digest.clone()),
                (red_digest, orig_digest),
            ],
        )]));
        assert_eq!(cyclic.later(BASE_SECTION, redacted, original), None);
        assert_eq!(cyclic.later(BASE_SECTION, original, redacted), None);
    }
}
