//! Explicit evidence links. A journal edge is local to the bundle. An event
//! citation is checked against the local ledger only when it is available.
use super::*;
use anyhow::ensure;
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

/// A scope reference points at a judgment. Neither the relation's reason
/// nor its body can supply a decision or an answer.
pub(crate) struct SettlementReference {
    pub history: Value,
    pub content: Option<String>,
}

pub(crate) fn settlement_references(
    dir: &Path,
    events: &[JournalEvent],
    root: &str,
) -> Vec<SettlementReference> {
    let mut verified = HashMap::new();
    let history = std::cell::OnceCell::new();
    let mut references = Vec::new();
    for event in events {
        let Some(link) = &event.relation else {
            continue;
        };
        let Some(portion) = link
            .portion
            .as_deref()
            .and_then(|s| s.strip_prefix("arc-settlement/1 "))
        else {
            continue;
        };
        let (scope, answer) = portion
            .split_once(' ')
            .map_or((portion, None), |(name, digest)| (name, Some(digest)));
        if scope != root {
            continue;
        }
        let Some(source) = event.file.as_deref() else {
            continue;
        };
        let mut row = describe(event, events);
        row.as_object_mut().unwrap().remove("relation");
        row["corrected"] = json!(!row["corrected"].as_array().is_some_and(Vec::is_empty));
        for withdrawal in row["withdrawals"].as_array_mut().unwrap() {
            withdrawal.as_object_mut().unwrap().remove("reason");
        }
        row["reference"] = json!({"file":link.file,"question":link.entry,"basis":link.basis,
            "answer":answer.filter(|s|valid_digest(s))});
        let mut content = None;
        let check = (|| -> Result<()> {
            ensure!(
                link.kind == Kind::Supports
                    && link.condition.is_none()
                    && link.change.is_none()
                    && link.residual.is_none(),
                "expected an unconditional scope reference"
            );
            let file = link.file.as_deref().context("missing judgment reference")?;
            ensure!(
                *history.get_or_init(|| deployment::check_history(events).is_ok()),
                "ambiguous or unbound evidence history"
            );
            ensure!(
                *verified
                    .entry(source)
                    .or_insert_with(|| deployment::verify_file(dir, events, source).is_ok()),
                "unverified reference block"
            );
            row["verified_reference"] = json!(true);
            ensure_storage_settled(dir, events, file)?;
            refuse_pending_successor(dir, events, file)?;
            ensure!(relocation(events, file).is_none(), "relocated judgment");
            let body = std::io::read_to_string(
                open_artifact_body_nofollow(dir, file)?.context("judgment unavailable")?,
            )?;
            let current =
                link.basis.as_deref() == Some(&crate::journal_exchange::body_digest(&body));
            let held: Vec<_> = events
                .iter()
                .filter(|e| e.file.as_deref() == Some(file))
                .cloned()
                .collect();
            let mut notes = held.iter().filter(|e| e.event == "note" && e.known());
            let note = notes.next().context("missing judgment origin")?;
            ensure!(notes.next().is_none(), "ambiguous judgment origin");
            let operator = |e: &JournalEvent| {
                e.actor.as_deref().is_some_and(|actor| {
                    !actor.trim().is_empty()
                        && !crate::coordinate::is_placeholder(actor)
                        && e.on_behalf_of.as_deref().unwrap_or(actor) == "operator"
                })
            };
            match (
                series::bare_artifact_kind(file).as_deref(),
                link.entry.as_deref(),
                answer,
            ) {
                (Some("decision"), None, None) => {
                    row["author"] = json!(RecordedIdentity::from(note));
                    row["represented"] = json!(note.on_behalf_of);
                    row["decided_at"] = json!(note.ts);
                    ensure!(current, "decision basis changed");
                    // Creation alone names no body digest. The operator's
                    // reference must attest these exact decision bytes.
                    ensure!(
                        operator(note) && operator(event),
                        "missing operator authority"
                    );
                    row["authority"] = json!("operator");
                    let (_, text) = body
                        .strip_prefix("# ")
                        .and_then(|s| s.split_once('\n'))
                        .context("expected headed decision")?;
                    content = Some(text.trim().to_owned());
                }
                (Some("discussion"), Some(q), Some(digest)) if valid_digest(digest) => {
                    let mut amendments = Amendments::default();
                    let mut posed = None;
                    let mut chosen = None;
                    for e in &held {
                        if e.question_id.as_deref() == Some(q) {
                            match e.event.as_str() {
                                "question" if posed.is_none() && e.known() => posed = Some(e),
                                "answer"
                                    if posed.is_some()
                                        && e.known()
                                        && !amendments.answer_stands(q) =>
                                {
                                    if e.digest.as_deref() == Some(digest) {
                                        ensure!(chosen.replace(e).is_none(), "ambiguous answer");
                                    }
                                }
                                "question" | "answer" => bail!("conflicting answer history"),
                                _ => {}
                            }
                        }
                        amendments.observe(e);
                    }
                    let posed = posed.context("missing question")?;
                    let chosen = chosen.context("missing cited answer")?;
                    let id = chosen
                        .settlement_id()
                        .context("missing settlement identity")?;
                    row["author"] = json!(RecordedIdentity::from(chosen));
                    row["represented"] = json!(chosen.on_behalf_of);
                    row["decided_at"] = json!(chosen.ts);
                    row["settlement"] = json!(id);
                    row["mandate"] = json!({"by":RecordedIdentity::from(posed),"represented":posed.on_behalf_of,"settle_by":posed.settle_by});
                    let sections = crate::journal_exchange::sections(&body, &held)?;
                    ensure!(
                        sections.iter().any(|s| s.id == format!("answer:{q}:{id}")
                            && crate::journal_exchange::body_digest(&body[s.start..s.end])
                                == digest),
                        "answer bytes unavailable"
                    );
                    content = chosen.option.clone();
                    ensure!(
                        amendments.settlement_id(q) == Some(&id) && amendments.answer_stands(q),
                        "answer withdrawn or superseded"
                    );
                    ensure!(
                        amendments.corrected_fields(q).is_empty()
                            && amendments
                                .corrected_fields(&format!("answer:{q}"))
                                .is_empty(),
                        "corrected question or answer"
                    );
                    ensure!(current, "discussion basis changed");
                    match posed.settle_by.as_deref() {
                        None | Some("person") if operator(chosen) => {
                            row["authority"] = json!("operator")
                        }
                        Some(name) if name.starts_with("delegate:") && operator(posed) => {
                            let delegate = &name["delegate:".len()..];
                            ensure!(
                                !crate::coordinate::is_placeholder(delegate)
                                    && chosen.actor.as_deref() == Some(delegate)
                                    && chosen.on_behalf_of.is_none()
                                    && chosen.off_menu != Some(true)
                                    && posed
                                        .options
                                        .iter()
                                        .flatten()
                                        .any(|o| Some(o) == chosen.option.as_ref()),
                                "answer outside delegated mandate"
                            );
                            row["authority"] = json!("delegate");
                        }
                        _ => bail!("missing operator or delegated authority"),
                    }
                }
                _ => bail!("expected a decision or exact discussion answer"),
            }
            ensure!(!is_consumed(events, file), "judgment consumed");
            ensure!(row["corrected"] == false, "reference corrected");
            Ok(())
        })();
        if let Err(error) = check {
            row["error"] = json!(error.to_string());
        }
        references.push(SettlementReference {
            history: row,
            content,
        });
    }
    references
}
