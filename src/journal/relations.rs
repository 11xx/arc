//! Explicit evidence links. A journal edge is local to the bundle. An event
//! citation is checked against the local ledger only when it is available.
use super::*;
use serde_json::{json, Value};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, ValueEnum, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub(super) enum Kind {
    Overlap,
    DuplicateOf,
    Distinct,
    Partial,
    FollowUp,
    Supports,
    Contradicts,
    Revisit,
}

#[derive(clap::Args)]
pub struct Options {
    /// Record a judgment with its reason and a local artifact or ledger event
    #[arg(long, value_enum, requires = "reason")]
    relation: Option<Kind>,
    /// Local target filename, optionally followed by #ENTRY-ID
    #[arg(long="ref", value_name="FILE[#ENTRY]", requires_all=["relation","basis"])]
    reference: Option<String>,
    /// Exact sha256: digest of the target artifact from journal reconcile
    #[arg(long, requires = "reference")]
    basis: Option<String>,
    /// Exact local change ID of a cited event, including closed changes
    #[arg(long="cite-change", requires_all=["relation","event"])]
    change: Option<String>,
    /// Exact event ID on the named change
    #[arg(long = "cite-event", requires = "change")]
    event: Option<String>,
    /// Why the relation holds for this basis
    #[arg(long, requires = "relation")]
    reason: Option<String>,
    /// Acceptance portion covered by the evidence (required for partial)
    #[arg(long, requires = "relation")]
    portion: Option<String>,
    /// Local artifact owning the remaining work (required for partial)
    #[arg(long, value_name = "FILE", requires = "relation")]
    residual: Option<String>,
    /// Premise or condition to reconsider, never evaluated automatically
    #[arg(long, requires = "relation")]
    condition: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Link {
    pub(super) kind: Kind,
    /// The canonical title, body and attachment digest survives a recorded
    /// redaction, so the typed part can still be verified independently.
    pub(super) content_digest: String,
    pub(super) file: Option<String>,
    pub(super) entry: Option<String>,
    pub(super) basis: Option<String>,
    pub(super) change: Option<String>,
    pub(super) event: Option<String>,
    reason: String,
    pub(super) portion: Option<String>,
    pub(super) residual: Option<String>,
    pub(super) condition: Option<String>,
}

impl Options {
    pub(super) fn link(self) -> Result<Option<Link>> {
        let Some(kind) = self.relation else {
            return Ok(None);
        };
        let (file, entry) = match self.reference {
            Some(value) => match value.split_once('#') {
                Some((name, id)) => (Some(name.to_owned()), Some(id.to_owned())),
                None => (Some(value), None),
            },
            None => (None, None),
        };
        let link = Link {
            kind,
            content_digest: String::new(),
            file,
            entry,
            basis: self.basis,
            change: self.change,
            event: self.event,
            reason: self.reason.context("--relation requires --reason")?,
            portion: self.portion,
            residual: self.residual,
            condition: self.condition,
        };
        link.validate()?;
        Ok(Some(link))
    }
}

pub(super) fn attributable(event: &JournalEvent) -> bool {
    event.actor.as_deref().is_some_and(|s| !s.trim().is_empty()) || event_owner(event).is_some()
}

impl Link {
    pub(super) fn payload_digest(&self) -> Result<String> {
        Ok(crate::journal_exchange::body_digest(
            &serde_json::to_string(self)?,
        ))
    }

    pub(super) fn distinct_pair(&self) -> Option<(&str, &str)> {
        if self.kind != Kind::Distinct || self.entry.is_some() || self.change.is_some() {
            return None;
        }
        Some((self.file.as_deref()?, self.basis.as_deref()?))
    }

    pub(super) fn local(&self) -> impl Iterator<Item = &String> {
        self.file.iter().chain(&self.residual)
    }

    pub(super) fn validate(&self) -> Result<()> {
        if self.file.is_none() && self.change.is_none() {
            bail!("--relation requires --ref with --basis or --cite-change with --cite-event");
        }
        if self
            .local()
            .any(|name| series::bare_artifact_kind(name).is_none())
            || self.file.is_some() != self.basis.is_some()
            || self.basis.as_deref().is_some_and(|s| !valid_digest(s))
            || self
                .entry
                .as_deref()
                .is_some_and(|s| self.file.is_none() || entry_id_kind(s).is_none())
        {
            bail!("expected a local artifact filename, optional entry ID and exact sha256: basis");
        }
        if self.change.is_some() != self.event.is_some() {
            bail!("use both --cite-change and --cite-event");
        }
        for part in self.change.iter().chain(&self.event) {
            crate::ids::validate_id_component(part)?;
        }
        if self.kind == Kind::Partial && (self.portion.is_none() || self.residual.is_none()) {
            bail!("partial evidence requires --portion and --residual");
        }
        for text in std::iter::once(&self.reason)
            .chain(&self.portion)
            .chain(&self.condition)
        {
            if text.trim().is_empty() || text.len() > 2048 || text.chars().any(char::is_control) {
                bail!("relation text must be a nonempty single line of at most 2048 bytes");
            }
        }
        Ok(())
    }

    pub(super) fn check_write(&self, ctx: &Ctx, dir: &Path, events: &[JournalEvent]) -> Result<()> {
        for file in self.local().collect::<BTreeSet<_>>() {
            ensure_storage_settled(dir, events, file)?;
            refuse_pending_successor(dir, events, file)?;
            if relocation(events, file).is_some() {
                bail!("relocated evidence reference {file}");
            }
            let handle = open_artifact_body_nofollow(dir, file)?
                .with_context(|| format!("missing evidence reference {file}"))?;
            if self.file.as_ref() == Some(file) {
                let body = std::io::read_to_string(handle)?;
                if self.basis.as_deref() != Some(&crate::journal_exchange::body_digest(&body)) {
                    bail!("stale evidence basis for {file}");
                }
                self.check_entry(events, &body)?;
            }
        }
        if let (Some(change), Some(id)) = (&self.change, &self.event) {
            let project = recorded_anchor(dir)?.map(PathBuf::from);
            let store = filed_store(dir, project.as_deref().unwrap_or(&ctx.cwd))?
                .context("no local ledger for evidence citation")?;
            let read = store.read()?;
            read.state(change)?;
            let events = read.events(change)?;
            if events
                .iter()
                .filter(|e| e.change_id == *change && e.event_id == *id)
                .count()
                != 1
            {
                bail!("expected one exact event {id} on {change}");
            }
        }
        Ok(())
    }

    pub(super) fn check_entry(&self, events: &[JournalEvent], body: &str) -> Result<()> {
        if let (Some(file), Some(id)) = (&self.file, &self.entry) {
            let mut matching = events.iter().filter(|e| {
                e.event != "answer" && e.entry_identity().is_some_and(|(_, entry)| entry == id)
            });
            if matching.next().and_then(|e| e.file.as_ref()) != Some(file)
                || matching.next().is_some()
                || entry_sections(body, events, file, id).is_empty()
            {
                bail!("missing or ambiguous evidence target {file}#{id}");
            }
            crate::journal_exchange::sections(
                body,
                &events
                    .iter()
                    .filter(|e| e.file.as_ref() == Some(file))
                    .cloned()
                    .collect::<Vec<_>>(),
            )?;
        }
        Ok(())
    }
}

/// Join only typed records. Retraction is an additional historical record,
/// never a mutation of the original relation or its provenance.
pub(super) fn describe(event: &JournalEvent, own: &[JournalEvent]) -> Value {
    let file = event.file.as_deref().unwrap_or_default();
    let id = event.evidence_id.as_deref().unwrap_or_default();
    let amendments = Amendments::collect(own, file);
    let withdrawals: Vec<_> = own.iter()
        .filter(|e| e.file == event.file && e.event == "retraction" && e.target == event.evidence_id)
        .map(|e| {
            json!({"id":e.amendment_id,"at":e.ts,"writer":RecordedIdentity::from(e),"reason":e.note})
        })
        .collect();
    json!({"file":file,"evidence_id":id,"at":event.ts,"writer":RecordedIdentity::from(event),
        "on_behalf_of":event.on_behalf_of,"source":event.source,"item_key":event.item_key,
        "corrected":amendments.corrected_fields(id),"relation":event.relation,
        "block_digest":event.digest,"payload_digest":event.evidence_payload_digest,
        "retracted":amendments.is_retracted(id),"withdrawals":withdrawals})
}

pub(super) fn backlinks(events: &[JournalEvent], file: &str, entry: Option<&str>) -> Vec<Value> {
    events
        .iter()
        .filter(|e| {
            e.relation.as_ref().is_some_and(|link| match entry {
                Some(id) => link.file.as_deref() == Some(file) && link.entry.as_deref() == Some(id),
                None => link.local().any(|name| name == file),
            })
        })
        .map(|e| describe(e, events))
        .collect()
}

/// Validate entry identities across artifact boundaries, including a receiving
/// journal that already knows the ID on a different file.
pub(super) fn check_identities<'a>(events: impl Iterator<Item = &'a JournalEvent>) -> Result<()> {
    let mut entries = HashMap::new();
    let mut cited = Vec::new();
    let mut linked = HashSet::new();
    let mut withdrawals = Vec::new();
    for event in events {
        if event.typed_evidence() {
            linked.insert((&event.file, &event.evidence_id));
        }
        if let Some(link) = &event.relation {
            if let (Some(file), Some(id)) = (&link.file, &link.entry) {
                cited.push((file, id));
            }
        }
        if event.event == "retraction" {
            withdrawals.push(event);
        }
        if event.event != "answer" {
            if let Some((_, id)) = event.entry_identity() {
                entries
                    .entry(id)
                    .and_modify(|value| *value = None)
                    .or_insert(event.file.as_ref());
            }
        }
    }
    for (file, id) in cited {
        if entries.get(id.as_str()).copied().flatten() != Some(file) {
            bail!("missing or ambiguous evidence target {file}#{id}");
        }
    }
    for event in withdrawals {
        if linked.contains(&(&event.file, &event.target))
            && (!attributable(event) || !event.digest.as_deref().is_some_and(valid_digest))
        {
            bail!("unattributed or unbound evidence withdrawal");
        }
    }
    Ok(())
}

pub(crate) fn validate_bundle(
    artifacts: &[crate::journal_exchange::BundledArtifact],
    events: &[JournalEvent],
) -> Result<()> {
    if !events.iter().any(JournalEvent::typed_evidence) {
        return Ok(());
    }
    check_evidence_keys(events)?;
    check_identities(events.iter())?;
    deployment::check_scopes(events)?;
    let bodies: HashMap<_, _> = artifacts
        .iter()
        .map(|artifact| (&artifact.file, &artifact.body))
        .collect();
    for link in events.iter().filter_map(|e| e.relation.as_ref()) {
        if let Some(file) = &link.file {
            link.check_entry(
                events,
                bodies.get(file).context("missing target in bundle")?,
            )?;
        }
    }
    Ok(())
}

pub(super) fn inspect(dir: &Path, events: &[JournalEvent], problems: &mut Vec<DoctorFinding>) {
    if let Err(error) =
        check_identities(events.iter()).and_then(|_| deployment::check_scopes(events))
    {
        problems.push(DoctorFinding {
            code: "invalid-evidence-reference",
            detail: error.to_string(),
        });
    }
    for link in events.iter().filter_map(|e| e.relation.as_ref()) {
        for file in link.local() {
            let validate = || -> Result<()> {
                ensure_storage_settled(dir, events, file)?;
                let handle = open_artifact_body_nofollow(dir, file)?
                    .context("missing referenced artifact")?;
                if link.file.as_ref() == Some(file) && link.entry.is_some() {
                    link.check_entry(events, &std::io::read_to_string(handle)?)?;
                }
                Ok(())
            };
            if let Err(error) = validate() {
                problems.push(DoctorFinding {
                    code: "invalid-evidence-reference",
                    detail: format!("{file}: {error:#}"),
                });
            }
        }
    }
}
