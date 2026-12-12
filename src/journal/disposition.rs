//! A selection is an explicit judgment about a single local observation.
//! Only the journal is locked. A ledger event remains a separate observation.
use super::*;
use crate::journal_exchange::body_digest as digest;
use anyhow::ensure;
use relations::Kind;
use serde_json::{json, Value};
use std::io::Read;

const SCHEMA: &str = "arc-journal-disposition/1";
const LIFETIME: i64 = 900;
const LIMIT: u64 = 1024 * 1024;

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Action {
    Done,
    Superseded,
    Discarded,
    Keep,
    Defer,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Item {
    file: String,
    action: Action,
    reason: String,
    evidence: String,
    decision: Option<String>,
    acceptance: Option<String>,
    owner: Option<String>,
    #[serde(default)]
    acknowledge_claims: Vec<String>,
}

impl Item {
    fn outcome(&self) -> Option<ConsumeOutcome> {
        match self.action {
            Action::Done => Some(ConsumeOutcome::Done),
            Action::Discarded => Some(ConsumeOutcome::Discarded),
            Action::Superseded => Some(ConsumeOutcome::Superseded),
            Action::Keep | Action::Defer => None,
        }
    }
}

fn selection(path: &Path) -> Result<Vec<Item>> {
    let mut bytes = Vec::new();
    let input: Box<dyn Read> = if path == Path::new("-") {
        Box::new(std::io::stdin())
    } else {
        Box::new(File::open(path)?)
    };
    input.take(LIMIT + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= LIMIT, "selection exceeds 1 MiB");
    let items: Vec<Item> = serde_json::from_slice(&bytes)?;
    ensure!((1..=100).contains(&items.len()), "select 1 to 100 items");
    let mut names = HashSet::new();
    for item in &items {
        ensure!(
            names.insert(&item.file),
            "duplicate selection: {}",
            item.file
        );
        for text in std::iter::once(&item.reason).chain(&item.acceptance) {
            ensure!(
                !text.trim().is_empty()
                    && text.len() <= 2048
                    && !text.chars().any(char::is_control),
                "reason and acceptance require nonempty single lines of at most 2048 bytes"
            );
        }
        ensure!(
            (item.action == Action::Done) == item.decision.is_some()
                && (item.action == Action::Done) == item.acceptance.is_some(),
            "only done takes and requires decision and acceptance"
        );
        ensure!(
            (item.action == Action::Superseded) == item.owner.is_some(),
            "only superseded takes and requires an owner"
        );
    }
    Ok(items)
}

#[derive(Serialize)]
struct Reference {
    file: String,
    kind: String,
    body_digest: String,
    hot: bool,
    questions: Vec<String>,
    claims: Vec<Value>,
}

struct Local {
    dir: PathBuf,
    project: PathBuf,
    binding: String,
    journal_digest: String,
    observed: DateTime<Utc>,
    events: Vec<JournalEvent>,
    store: Option<Store>,
    changes: Vec<ChangeState>,
    writer: JournalEvent,
    locks: Option<(JournalTransitionLock, JournalTransitionLock)>,
}

impl Local {
    fn read(ctx: &Ctx, dry_run: bool) -> Result<Self> {
        let writer = JournalEvent::base(ctx, Utc::now(), "disposition", "consumed");
        ensure!(
            relations::attributable(&writer),
            "declare an actor or harness and session"
        );
        let resolution = resolve_with(&ctx.cwd, JournalSearch::Local)?;
        let dir = resolution.directory;
        let project = resolution
            .anchor
            .context("requires a bound local project journal")?;
        ensure!(
            !is_global_dir(&dir)? && dir.symlink_metadata()?.is_dir(),
            "expected local project journal"
        );
        // A pending publication belongs to its original operation. Neither
        // validating a token nor refusing it should complete a different write.
        let locks = if dry_run {
            None
        } else {
            Some((
                lock_journal_file_for_exchange(&dir, JOURNAL_TRANSITION_LOCK, "transition")?,
                lock_journal_file_for_exchange(&dir, JOURNAL_EVENTS_LOCK, "events")?,
            ))
        };
        ensure_exchange_settled(&dir)?;
        let path = bindings_path(&dir);
        ensure!(
            path.symlink_metadata()?.is_file(),
            "missing regular journal binding"
        );
        let binding = std::fs::read_to_string(path)?;
        let records = binding
            .lines()
            .map(serde_json::from_str::<JournalBinding>)
            .collect::<Result<Vec<_>, _>>()?;
        ensure!(
            records.last().is_some_and(|b| b.schema == BINDING_SCHEMA
                && matches!(b.event.as_str(), "bound" | "rebound")
                && Path::new(&b.anchor) == project),
            "no active binding for this project"
        );
        ensure!(
            dir.join("events.jsonl").symlink_metadata()?.is_file(),
            "expected regular event log"
        );
        let raw = event_log_bytes(&dir)?;
        check_event_tail(&dir, raw.as_bytes())?;
        let mut machine = QuestionMachine::default();
        let mut events = Vec::new();
        for (index, line) in raw.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let event: JournalEvent = serde_json::from_str(line)
                .with_context(|| format!("invalid journal record on line {}", index + 1))?;
            ensure!(
                machine.accept(&event),
                "unsupported or conflicting journal record on line {}",
                index + 1
            );
            events.push(event);
        }
        let store = filed_store(&dir, &project)?;
        let mut changes = Vec::new();
        if let Some(store) = &store {
            crate::store::forget_ledger(&store.root);
            store.rewrites()?;
            changes = all_changes_in(store)?;
        }
        Ok(Self {
            dir,
            project,
            binding: digest(&binding),
            journal_digest: digest(&raw),
            observed: Utc::now(),
            events,
            store,
            changes,
            writer,
            locks,
        })
    }

    fn publish(&self, records: &[JournalEvent]) -> Result<()> {
        if let Some((_, lock)) = &self.locks {
            if !records.is_empty() {
                ensure!(
                    records.iter().all(JournalEvent::known),
                    "invalid disposition record"
                );
                ensure!(
                    self.journal_digest == digest(&event_log_bytes(&self.dir)?),
                    "journal changed during validation"
                );
                write_events_locked(&self.dir, records, lock)?;
            }
        }
        Ok(())
    }

    fn body(&self, file: &str, hot: bool) -> Result<String> {
        let dir = &self.dir;
        let events = &self.events;
        ensure!(
            series::bare_artifact_kind(file).is_some(),
            "expected exact local filename: {file}"
        );
        ensure_storage_settled(dir, events, file)?;
        ensure!(
            relocation(events, file).is_none() && transition_paths_local(dir, file),
            "unavailable or redirected: {file}"
        );
        let handle = open_artifact_body_nofollow(dir, file)?
            .with_context(|| format!("missing artifact {file}"))?;
        ensure!(
            !hot || dir.join(file).is_file(),
            "expected live hot artifact: {file}"
        );
        let body = std::io::read_to_string(handle)?;
        let own: Vec<_> = events
            .iter()
            .filter(|e| e.file.as_deref() == Some(file))
            .cloned()
            .collect();
        let mut origins = own
            .iter()
            .filter(|e| matches!(e.event.as_str(), "note" | "transition"));
        let origin = origins.next().context("no recorded artifact origin")?;
        ensure!(
            origins.next().is_none() && origin.creates_artifact(dir, events),
            "ambiguous or pending publication: {file}"
        );
        ensure!(
            parse_artifact_name(file).is_some_and(|(stamp, topic, _)| {
                parse_artifact_timestamp(&stamp).is_some() && topic == origin.topic
            }),
            "invalid artifact origin: {file}"
        );
        if origin.event == "transition" {
            let source = origin
                .supersedes
                .as_deref()
                .context("missing transition source")?;
            ensure!(
                source != file
                    && series::bare_artifact_kind(source).is_some()
                    && open_artifact_body_nofollow(dir, source)?.is_some()
                    && events
                        .iter()
                        .filter(
                            |e| e.event == "transition" && e.supersedes.as_deref() == Some(source)
                        )
                        .count()
                        == 1
                    && active_consumptions(events, source).iter().any(|c| {
                        c.event.outcome.as_deref() == Some("superseded")
                            && c.event.note.as_deref() == Some(&format!("transitioned to {file}"))
                    }),
                "incomplete transition to {file}"
            );
            ensure_storage_settled(dir, events, source)?;
        } else {
            ensure!(
                !body.starts_with("supersedes: ")
                    && !transition_body_path(dir, file).try_exists()?,
                "unverified transition to {file}"
            );
        }
        ensure!(
            !events
                .iter()
                .any(|e| e.event == "transition" && e.supersedes.as_deref() == Some(file)),
            "structural handoff from {file}"
        );
        check_evidence_blocks(&body, &own, file)?;
        crate::journal_exchange::sections(&body, &own)?;
        let (questions, answers) = unrecorded_question_blocks(&body, &own, file);
        ensure!(
            questions.is_empty() && answers.is_empty(),
            "unrecorded question or answer on {file}"
        );
        for id in attachments::referenced_for_artifact(&body, &own, file) {
            ensure!(
                matches!(
                    attachments::read_verified(dir, &id),
                    attachments::ReadOutcome::Available { .. }
                ),
                "missing or damaged attachment on {file}"
            );
        }
        Ok(body)
    }

    fn ledger(&self, link: &relations::Link) -> Result<Option<Value>> {
        let (Some(change), Some(id)) = (&link.change, &link.event) else {
            return Ok(None);
        };
        let store = self.store.as_ref().context("missing local ledger")?;
        let records = store.read()?.events_with_landings(change)?;
        let mut found = records
            .iter()
            .filter(|e| &e.change_id == change && &e.event_id == id);
        let event = found.next().context("missing cited event")?;
        ensure!(
            found.next().is_none() && self.changes.iter().any(|c| &c.change_id == change),
            "ambiguous event or unknown change"
        );
        Ok(Some(
            json!({"change":change,"event":id,"event_digest":digest(&serde_json::to_string(event)?),
            "history_digest":digest(&serde_json::to_string(&records)?)}),
        ))
    }

    fn claims(&self, claims: &[ArtifactClaim]) -> Vec<Value> {
        claims
            .iter()
            .map(|claim| {
                json!({"id":claim.state.claim_id,"owner":claim.state.owner,
            "condition":claim_condition(claim,self.observed)})
            })
            .collect()
    }

    fn reference(&self, file: &str, owner: bool, retiring: &HashSet<&str>) -> Result<Reference> {
        ensure!(
            !retiring.contains(file) && !is_consumed(&self.events, file),
            "reference must survive: {file}"
        );
        let body = self.body(file, owner)?;
        let kind = series::bare_artifact_kind(file).context("expected exact local reference")?;
        if owner {
            ensure!(
                is_actionable_kind(&kind) && !pins::is_pinned(&self.events, file),
                "owner must be actionable"
            );
        }
        self.conflicts(file, None)?;
        let open = unanswered_questions(&self.events, file);
        ensure!(
            owner || open.is_empty(),
            "unanswered decision question: {file}"
        );
        Ok(Reference {
            file: file.to_owned(),
            kind,
            body_digest: digest(&body),
            hot: self.dir.join(file).is_file(),
            questions: open,
            claims: self.claims(&open_artifact_claims(&self.events, file)),
        })
    }

    // An owner must stand on its own. Refusing another outgoing transfer
    // also rules out chains and cycles beyond the selected files.
    fn conflicts(&self, file: &str, selected: Option<&JournalEvent>) -> Result<()> {
        for event in &self.events {
            let (Some(link), Some(source), Some(id)) =
                (&event.relation, &event.file, &event.evidence_id)
            else {
                continue;
            };
            let outgoing = source == file;
            if !outgoing && !link.local().any(|target| target == file) {
                continue;
            }
            if selected.is_some_and(|s| std::ptr::eq(s, event)) {
                continue;
            }
            let conflict = matches!(link.kind, Kind::Contradicts | Kind::Revisit)
                || link.condition.is_some()
                || (outgoing
                    && (matches!(link.kind, Kind::Partial | Kind::DuplicateOf)
                        || selected.is_some_and(|s| {
                            s.relation.as_ref().is_some_and(|other| {
                                link.kind != other.kind
                                    || link.file != other.file
                                    || link.residual != other.residual
                                    || link.portion.is_some()
                                    || link.entry.is_some()
                            })
                        })))
                || (!outgoing
                    && selected.is_some()
                    && (matches!(link.kind, Kind::DuplicateOf | Kind::Distinct)
                        || link.residual.as_deref() == Some(file)));
            if conflict {
                ensure!(
                    Amendments::collect(&self.events, source).is_retracted(id),
                    "conflicting coverage {id} on {file}; resolve it separately"
                );
                // Only a verified withdrawal may remove a counterexample.
                if !outgoing {
                    self.body(source, false)?;
                }
            }
        }
        Ok(())
    }

    fn check_questions(&self, file: &str) -> Result<()> {
        ensure!(
            unanswered_questions(&self.events, file).is_empty(),
            "unanswered question on {file}"
        );
        let amendments = Amendments::collect(&self.events, file);
        for q in self.events.iter().filter(|e| {
            e.file.as_deref() == Some(file)
                && e.event == "question"
                && matches!(e.settle_by.as_deref(), None | Some("person"))
        }) {
            let id = q.question_id.as_deref().context("missing question id")?;
            let answer = self
                .events
                .iter()
                .rev()
                .find(|e| e.event == "answer" && e.file == q.file && e.question_id == q.question_id)
                .context("no answer")?;
            let digest = answer.digest.as_deref().context("no answer digest")?;
            ensure!(
                operator_answer(&self.dir, &self.events, file, id, digest)?
                    .is_some_and(|(key, _)| amendments.settlement_id(id) == Some(key.as_str())),
                "missing active operator decision for {id}"
            );
        }
        Ok(())
    }

    fn plan(&self, item: &Item, kind: &str, retiring: &HashSet<&str>) -> Result<Value> {
        let file = &item.file;
        let events = &self.events;
        ensure!(
            series::bare_artifact_kind(file).as_deref() == Some(kind) && is_actionable_kind(kind),
            "expected one exact actionable kind {kind}"
        );
        let body = self.body(file, true)?;
        ensure!(!is_consumed(events, file), "already consumed: {file}");
        let basis = digest(&body);
        let e = events
            .iter()
            .find(|e| {
                e.file.as_ref() == Some(file)
                    && e.event == "evidence"
                    && e.evidence_id.as_ref() == Some(&item.evidence)
            })
            .context("missing evidence on selected file")?;
        let link = e.relation.as_ref().context("expected typed evidence")?;
        let amendments = Amendments::collect(events, file);
        ensure!(
            e.relation_scope.as_ref() == Some(&basis)
                && !amendments.is_retracted(&item.evidence)
                && amendments.corrected_fields(&item.evidence).is_empty(),
            "stale, amended or withdrawn evidence"
        );
        let target = link
            .file
            .as_deref()
            .context("expected whole local evidence target")?;
        ensure!(
            target != file && link.entry.is_none(),
            "self or incomplete coverage"
        );
        let duplicate = link.kind == Kind::DuplicateOf;
        let reference = self.reference(target, duplicate, retiring)?;
        ensure!(
            Some(&reference.body_digest) == link.basis.as_ref(),
            "stale evidence target {target}"
        );
        let residual = link
            .residual
            .as_deref()
            .map(|owner| {
                ensure!(
                    owner != file && owner != target,
                    "self or ambiguous residual"
                );
                self.reference(owner, true, retiring)
            })
            .transpose()?;
        let claims = open_artifact_claims(events, file);
        let outcome = item.outcome();
        let promotions = inventory_promotions(&self.changes, file);
        if outcome.is_some() {
            self.check_questions(file)?;
            ensure_claims_acknowledged(events, file, &item.acknowledge_claims, "consume")?;
            ensure!(
                claims.len() == item.acknowledge_claims.len(),
                "acknowledge exactly the open claims"
            );
            ensure!(!pins::is_pinned(events, file), "pinned file");
            ensure!(
                !promotions.iter().any(|p| p.status != "closed")
                    && !events
                        .iter()
                        .any(|e| e.event == "promoted" && e.file.as_ref() == Some(file)),
                "open or unverifiable promotion"
            );
            self.conflicts(file, Some(e))?;
            ensure!(link.condition.is_none(), "unresolved evidence condition");
            let whole = link.portion.is_none() && residual.is_none();
            match item.action {
                Action::Done | Action::Discarded => {
                    ensure!(
                        link.kind == Kind::Supports && whole,
                        "whole supports evidence required"
                    );
                    if let Some(decision) = &item.decision {
                        ensure!(
                            decision == target
                                && (reference.kind == "decision"
                                    || (kind != "discussion" && reference.kind == "conclusion")),
                            "expected matching active decision"
                        );
                    }
                }
                Action::Superseded => ensure!(
                    (duplicate
                        && whole
                        && item.owner.as_deref() == Some(target)
                        && reference.kind == kind)
                        || (link.kind == Kind::Partial && item.owner == link.residual),
                    "expected same-kind duplicate owner or named partial residual"
                ),
                _ => unreachable!(),
            }
        } else {
            ensure!(
                item.acknowledge_claims.is_empty(),
                "keep and defer cannot end claims"
            );
        }
        let warnings = if kind == "discussion" {
            untested_discussion(events, file)
        } else {
            Vec::new()
        };
        Ok(
            json!({"item":item,"outcome":outcome.map(|o|o.as_str()),"body_digest":basis,
            "claims":self.claims(&claims),"evidence_standing":"recorded","unanswered":unanswered_questions(events,file),"warnings":warnings,
            "evidence":relations::describe(e,events),"target":reference,"residual":residual,
            "ledger":self.ledger(link)?,"promotions":promotions}),
        )
    }
}

// A note is an advisory explanation. No authorization or selection reads
// it. Keeping it on the original event preserves its ID on older replicas.
const PREFIX: &str = "Local disposition ";
pub(super) fn history(event: &JournalEvent, amendments: &Amendments, row: &mut Value) {
    let Some(note) = event.note.as_deref().and_then(|s| s.strip_prefix(PREFIX)) else {
        return;
    };
    if note.len() > LIMIT as usize {
        return;
    }
    let Ok(item) = serde_json::from_str::<Item>(note) else {
        return;
    };
    if valid_evidence_id(&item.evidence)
        && event.decision == item.decision
        && event.file.as_ref() == Some(&item.file)
        && item
            .outcome()
            .is_some_and(|o| Some(o.as_str()) == event.outcome.as_deref())
    {
        row["reason"] = json!({"text":item.reason,"truncated":false});
        row["disposition"] = json!(item);
        if amendments.is_retracted(&item.evidence) {
            row["disputed"] = json!("supporting evidence withdrawn");
        }
    }
}

pub(super) fn consume(
    ctx: &Ctx,
    path: &Path,
    kind: &str,
    dry_run: bool,
    apply: Option<&str>,
) -> Result<i32> {
    ensure!(
        dry_run != apply.is_some(),
        "use --dry-run or --apply TOKEN with --disposition"
    );
    let items = selection(path)?;
    let retiring: HashSet<_> = items
        .iter()
        .filter(|i| i.outcome().is_some())
        .map(|i| i.file.as_str())
        .collect();
    let local = Local::read(ctx, dry_run)?;
    check_evidence_keys(&local.events)?;
    relations::check_identities(local.events.iter())?;
    let plans = items
        .iter()
        .map(|i| {
            local
                .plan(i, kind, &retiring)
                .with_context(|| format!("cannot dispose {}", i.file))
        })
        .collect::<Result<Vec<_>>>()?;
    let observed = Utc::now();
    let issued = match apply {
        Some(token) => token
            .split_once('.')
            .context("invalid preview token")?
            .0
            .parse::<i64>()?,
        None => observed.timestamp(),
    };
    ensure!(
        (observed.timestamp() - LIFETIME..=observed.timestamp()).contains(&issued),
        "expired or future preview"
    );
    let mut result = json!({"schema":SCHEMA,"issued_at":issued,"expires_at":issued+LIFETIME,
        "project":local.project,"journal":local.dir,"binding":local.binding,"kind":kind,
        "repository_id":local.store.as_ref().map(|s|&s.repository_id),
        "journal_digest":local.journal_digest,
        "writer":RecordedIdentity::from(&local.writer),"on_behalf_of":local.writer.on_behalf_of,"items":plans});
    let token = format!("{issued}.{}", digest(&serde_json::to_string(&result)?));
    result["token"] = json!(token);
    result["ledger_observed_at"] = json!(observed);
    result["applied"] = json!(!dry_run);
    let mut records = Vec::new();
    if let Some(expected) = apply {
        ensure!(
            expected == token,
            "stale or mismatched disposition preview; preview again"
        );
        for (idx, item) in items.iter().enumerate() {
            let Some(outcome) = item.outcome() else {
                continue;
            };
            let mut event = local.writer.clone();
            event.ts = observed.to_rfc3339_opts(SecondsFormat::Nanos, true);
            event.topic = check_artifact_name(ctx, &item.file)?.0;
            event.file = Some(item.file.clone());
            event.outcome = Some(outcome.as_str().to_owned());
            event.note = Some(format!("{PREFIX}{}", serde_json::to_string(item)?));
            if let Some(file) = &item.decision {
                event.decision = Some(file.clone());
                event.decision_kind = series::bare_artifact_kind(file);
                event.decision_digest = result["items"][idx]["target"]["body_digest"]
                    .as_str()
                    .map(str::to_owned);
            }
            result["items"][idx]["consumption_id"] = json!(event
                .consumption_id()
                .context("missing consumption identity")?);
            records.push(event);
        }
    }
    let output = serde_json::to_string(&result)?;
    local.publish(&records)?;
    println!("{output}");
    Ok(0)
}

pub(super) fn reverse(ctx: &Ctx, file: &str, id: &str, reason: &str, dry_run: bool) -> Result<i32> {
    let (topic, _) = check_artifact_name(ctx, file)?;
    ensure!(!reason.trim().is_empty(), "--reason must not be empty");
    let local = Local::read(ctx, dry_run)?;
    local.body(file, false)?;
    let active = active_consumptions(&local.events, file);
    ensure!(
        active.iter().any(|a| a.id.as_deref() == Some(id)),
        "expected an exact active consumption on {file}"
    );
    let promotions = local_journal_promotions(&local.project, &local.dir);
    ensure!(
        local.store.is_none() || promotions.is_some(),
        "cannot verify structural handoffs"
    );
    if let Some(handoff) = handoff_evidence(&local.dir, &local.events, promotions.as_ref(), file) {
        bail!("cannot reopen {file}: structural handoff ({handoff})");
    }
    let mut event = local.writer.clone();
    event.ts = Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true);
    event.event = "reopened".into();
    event.topic = topic;
    event.file = Some(file.into());
    event.reopens = Some(id.into());
    event.note = Some(reason.trim().into());
    local.publish(&[event])?;
    let verb = if dry_run { "would reverse" } else { "reversed" };
    println!(
        "{verb}: {file} {id} ({} other active consumptions)",
        active.len() - 1
    );
    Ok(0)
}
