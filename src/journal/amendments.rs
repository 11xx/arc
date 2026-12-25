use super::*;

/// The corrections and retractions in force on one artifact.
///
/// A correction replaces one field of one entry and a retraction withdraws
/// one; neither rewrites what was recorded. Every derived view resolves the
/// current value through here, so the artifact keeps reading as the argument
/// that happened while the views read as what is true. The latest correction
/// of a given target and field wins, in event order.
///
/// A question can be settled again after its answer is retracted, so
/// `answer:<question id>` names a succession of settlements. An amendment of
/// it belongs to one of them; the settlement a question has is its latest, and
/// only amendments bound to that one apply to it.
#[derive(Default)]
pub(super) struct Amendments {
    corrections: Vec<Correction>,
    pub(super) retracted: Vec<Retracted>,
    /// Every settlement each question has taken, oldest first.
    settlements: HashMap<String, Vec<Settlement>>,
}

pub(super) struct Correction {
    /// The amendment ID the correction's block and event share, when it
    /// recorded one.
    pub(super) id: Option<String>,
    target: String,
    field: String,
    pub(super) value: String,
    /// The settlement an answer correction was made against.
    settlement: Option<String>,
}

/// One withdrawn entry and the reason it no longer holds.
#[derive(Serialize)]
pub(super) struct Retracted {
    pub(super) target: String,
    pub(super) note: String,
    #[serde(skip)]
    settlement: Option<String>,
}

/// One answer event, as the settlement of its question.
pub(super) struct Settlement {
    pub(super) id: String,
    pub(super) option: Option<String>,
    off_menu: bool,
    ts: String,
    pub(super) actor: Option<String>,
    pub(super) on_behalf_of: Option<String>,
}

impl Amendments {
    pub(super) fn collect(events: &[JournalEvent], filename: &str) -> Self {
        let mut amendments = Self::default();
        for event in events
            .iter()
            .filter(|event| event.file.as_deref() == Some(filename))
        {
            amendments.observe(event);
        }
        amendments
    }

    /// The amendments in force on every artifact one is recorded against, so a
    /// view spanning the journal resolves each artifact against its own.
    pub(super) fn collect_by_file(events: &[JournalEvent]) -> HashMap<String, Self> {
        let mut by_file: HashMap<String, Self> = HashMap::new();
        for event in events {
            if let Some(file) = event.file.clone() {
                by_file.entry(file).or_default().observe(event);
            }
        }
        by_file
    }

    /// Take one event of the artifact, in log order.
    pub(super) fn observe(&mut self, event: &JournalEvent) {
        if !event.known() {
            return;
        }
        match event.event.as_str() {
            "answer" => {
                if let (Some(question), Some(id)) =
                    (event.question_id.clone(), event.settlement_id())
                {
                    self.settlements
                        .entry(question)
                        .or_default()
                        .push(Settlement {
                            id,
                            option: event.option.clone(),
                            off_menu: event.off_menu.unwrap_or(false),
                            ts: event.ts.clone(),
                            actor: event.actor.clone(),
                            on_behalf_of: event.on_behalf_of.clone(),
                        });
                }
            }
            "correction" | "retraction" => self.absorb(event),
            _ => {}
        }
    }

    /// The settlement an amendment of this target is bound to: the one it
    /// names, else the one standing at this point in the log.
    fn bound_settlement(&self, target: &str, named: Option<&String>) -> Option<String> {
        let question = target.strip_prefix("answer:")?;
        named.cloned().or_else(|| {
            self.settlements
                .get(question)
                .and_then(|all| all.last())
                .map(|settlement| settlement.id.clone())
        })
    }

    fn absorb(&mut self, event: &JournalEvent) {
        let target = event
            .target
            .clone()
            .expect("a known amendment names a target");
        let settlement = self.bound_settlement(&target, event.settlement.as_ref());
        if event.event == "correction" {
            self.corrections.push(Correction {
                id: event.amendment_id.clone(),
                target,
                field: event
                    .field
                    .clone()
                    .expect("a known correction names a field"),
                value: event
                    .value
                    .clone()
                    .expect("a known correction carries a value"),
                settlement,
            });
        } else if !self
            .retracted
            .iter()
            .any(|entry| entry.target == target && entry.settlement == settlement)
        {
            self.retracted.push(Retracted {
                note: event
                    .note
                    .clone()
                    .expect("a known retraction carries a note"),
                target,
                settlement,
            });
        }
    }

    /// The settlement a target's amendments must be bound to for them to
    /// apply: the question's latest for an answer, none for any other entry.
    fn current_settlement(&self, target: &str) -> Option<&str> {
        let question = target.strip_prefix("answer:")?;
        self.settlements
            .get(question)
            .and_then(|all| all.last())
            .map(|settlement| settlement.id.as_str())
    }

    /// Whether an amendment bound to `settlement` applies to `target` as it
    /// stands now.
    fn applies(&self, target: &str, settlement: Option<&str>) -> bool {
        !target.starts_with("answer:") || settlement == self.current_settlement(target)
    }

    /// The correction in force on one field of one target.
    pub(super) fn latest(&self, target: &str, field: &str) -> Option<&Correction> {
        self.corrections.iter().rev().find(|correction| {
            correction.target == target
                && correction.field == field
                && self.applies(target, correction.settlement.as_deref())
        })
    }

    /// A field's value after corrections: the latest correction of it, or what
    /// was recorded.
    pub(super) fn field<'a>(
        &'a self,
        target: &str,
        field: &str,
        recorded: Option<&'a str>,
    ) -> Option<&'a str> {
        self.latest(target, field)
            .map(|correction| correction.value.as_str())
            .or(recorded)
    }

    /// Each field of `target` a correction replaced, with the value in force,
    /// in the order the fields were first corrected.
    pub(super) fn corrected_fields(&self, target: &str) -> Vec<(&str, &str)> {
        let mut fields: Vec<&str> = Vec::new();
        for correction in self.corrections.iter().filter(|c| c.target == target) {
            if !fields.contains(&correction.field.as_str()) {
                fields.push(&correction.field);
            }
        }
        fields
            .into_iter()
            .filter_map(|field| Some((field, self.latest(target, field)?.value.as_str())))
            .collect()
    }

    /// The reason `target` was withdrawn, when a retraction in force names it.
    pub(super) fn retraction(&self, target: &str) -> Option<&str> {
        self.retracted
            .iter()
            .find(|entry| {
                entry.target == target && self.applies(target, entry.settlement.as_deref())
            })
            .map(|entry| entry.note.as_str())
    }

    pub(super) fn is_retracted(&self, target: &str) -> bool {
        self.retraction(target).is_some()
    }

    /// The artifact's own title, when a correction replaced it.
    pub(super) fn title(&self) -> Option<&str> {
        self.field("artifact", "title", None)
    }

    /// The question's latest settlement, withdrawn or not.
    pub(super) fn settlement(&self, question: &str) -> Option<&Settlement> {
        self.settlements.get(question).and_then(|all| all.last())
    }

    /// The identity of the settlement a new amendment of the question's answer
    /// binds to.
    pub(super) fn settlement_id(&self, question: &str) -> Option<&str> {
        self.settlement(question)
            .map(|settlement| settlement.id.as_str())
    }

    /// Whether the question stands settled: it has been answered and its
    /// latest answer was not withdrawn. A retracted answer leaves the question
    /// open, which is the state it was in before anyone answered it.
    pub(super) fn answer_stands(&self, question: &str) -> bool {
        self.settlement(question).is_some() && !self.is_retracted(&format!("answer:{question}"))
    }

    /// A field of that question's latest answer, after corrections.
    pub(super) fn answer_field<'a>(
        &'a self,
        question: &str,
        field: &str,
        recorded: Option<&'a str>,
    ) -> Option<&'a str> {
        self.field(&format!("answer:{question}"), field, recorded)
    }

    /// The standing settlement's effective choice, off-menu flag, and timestamp
    /// when the question is currently settled.
    pub(super) fn standing_answer(&self, question: &str) -> Option<(String, bool, String)> {
        if !self.answer_stands(question) {
            return None;
        }
        let settlement = self.settlement(question)?;
        let target = format!("answer:{question}");
        if let Some(corrected) = self.latest(&target, "option") {
            Some((corrected.value.clone(), false, settlement.ts.clone()))
        } else {
            Some((
                settlement.option.clone()?,
                settlement.off_menu,
                settlement.ts.clone(),
            ))
        }
    }

    /// Whether the position an event recorded was withdrawn.
    pub(super) fn position_retracted(&self, event: &JournalEvent) -> bool {
        event
            .position_id
            .as_deref()
            .is_some_and(|id| self.is_retracted(id))
    }

    /// The branch a position argues, after corrections.
    pub(super) fn position_branch(&self, event: &JournalEvent) -> Option<String> {
        match event.position_id.as_deref() {
            Some(id) => self
                .field(id, "option", event.option.as_deref())
                .map(str::to_string),
            None => event.option.clone(),
        }
    }

    /// The identity a position is attributed to, after corrections: its model
    /// qualified by harness when established, or the proven represented
    /// subject, actor, and harness/session alongside any bounded unavailable
    /// cause when the model was not recorded.
    pub(super) fn identity_label(&self, event: &JournalEvent) -> String {
        position_author_label(event, Some(self))
    }
}

/// Each position's reply target after corrections, parallel to `positions`.
pub(super) fn position_references(
    positions: &[&JournalEvent],
    amendments: &Amendments,
) -> Vec<Option<String>> {
    positions
        .iter()
        .map(|event| {
            let recorded = event.reference.as_deref().or(event.accepts.as_deref());
            match event.position_id.as_deref() {
                Some(id) => amendments.field(id, "ref", recorded).map(str::to_string),
                None => recorded.map(str::to_string),
            }
        })
        .collect()
}

/// Every `correction` and `retraction` recorded against one artifact.
pub(super) fn amendment_events<'a>(
    events: &'a [JournalEvent],
    filename: &str,
) -> Vec<&'a JournalEvent> {
    events
        .iter()
        .filter(|event| {
            event.known()
                && matches!(event.event.as_str(), "correction" | "retraction")
                && event.file.as_deref() == Some(filename)
        })
        .collect()
}

/// Whether the entry an amendment names was recorded on its artifact.
///
/// A position is recorded either as a typed event or as a heading carrying its
/// ID, because the stance tally reads the artifact and the reply graph reads
/// the log; an amendment that either one can resolve is not dangling.
pub(super) fn amend_target_exists(
    events: &[JournalEvent],
    filename: &str,
    target: &AmendTarget,
    body: Option<&str>,
) -> bool {
    match target {
        AmendTarget::Artifact => true,
        AmendTarget::Position(id) | AmendTarget::Evidence(id) => {
            let kind = if matches!(target, AmendTarget::Position(_)) {
                "position"
            } else {
                "evidence"
            };
            target.record(events, filename).is_some()
                || body.is_some_and(|body| {
                    artifact_entry_blocks(body, events, filename)
                        .iter()
                        .any(|block| block.kind == kind && block.id.as_deref() == Some(id))
                })
        }
        AmendTarget::Question(_) | AmendTarget::Answer(_) => {
            target.record(events, filename).is_some()
        }
    }
}

/// Shared preflight for amending an artifact's record.
///
/// Unlike an append, an amendment stays open for as long as the record is
/// read: a consumed artifact is closed to new work, but a wrong entry inside
/// it stays wrong. The cold archive is searched after the hot journal, because
/// consumption is what makes an artifact archivable and its events remain in
/// the hot journal whichever directory holds the body.
pub(super) fn open_artifact_for_amendment(
    ctx: &Ctx,
    filename: &str,
) -> Result<(PathBuf, PathBuf, String)> {
    let (topic, _kind) = check_artifact_name(ctx, filename)?;
    let hot = resolve_dir(&ctx.cwd)?;
    ensure_storage_settled(&hot, &read_events(&hot)?, filename)?;
    let Some(path) = artifact_body_path(&hot, filename) else {
        return Err(missing_write_target(&hot, filename));
    };
    Ok((hot, path, topic))
}

/// One line of replacement text. Every correctable field is a single-line
/// scalar, and a newline in one would let the value impersonate the next block
/// heading at exactly the point a reader resumes.
pub(super) fn amendment_value(value: &str) -> Result<&str> {
    if value.contains(['\n', '\r']) {
        bail!("--value must be a single line; put the reasoning in --note");
    }
    let trimmed = value.trim();
    if trimmed.is_empty() {
        bail!("--value must say what the field should have said");
    }
    Ok(trimmed)
}

/// A corrected branch still has to name a branch the question offered, which
/// is what the position had to satisfy when it was filed. An answer is exempt:
/// settling a question outside its menu is allowed, so a corrected answer may
/// carry words the menu never did.
pub(super) fn check_branch_correction(
    events: &[JournalEvent],
    filename: &str,
    target: &AmendTarget,
    value: &str,
) -> Result<()> {
    let AmendTarget::Position(id) = target else {
        return Ok(());
    };
    let question = position_events(events, filename)
        .into_iter()
        .find(|event| event.position_id.as_deref() == Some(id.as_str()))
        .and_then(|event| event.question_id.clone());
    let Some(question) = question else {
        bail!("{id} argues under no question, so it has no branch to correct");
    };
    let offered = events
        .iter()
        .find(|event| {
            event.known()
                && event.event == "question"
                && event.file.as_deref() == Some(filename)
                && event.question_id.as_deref() == Some(question.as_str())
        })
        .and_then(|event| event.options.clone())
        .unwrap_or_default();
    if !offered.iter().any(|option| option == value) {
        bail!(
            "{value:?} is not one of the options {question} offered ({})",
            offered.join(", ")
        );
    }
    Ok(())
}

/// Replace one field of one recorded entry.
///
/// The entry is never rewritten. A `### Correction` block records what the
/// field should have said, the typed event carries the same fact, and every
/// derived view resolves the field through the latest correction of it — so
/// the artifact still reads as the argument that happened, and the views still
/// read as what is true.
pub(super) fn correct(
    ctx: &Ctx,
    filename: &str,
    target: &str,
    field: &str,
    value: &str,
    note: Option<&str>,
) -> Result<i32> {
    let Some(parsed) = AmendTarget::parse(target) else {
        bail!(
            "{target:?} is not an entry to correct: pass `artifact`, a position ID, an evidence ID, \
             a question ID, or `answer:<question id>`"
        );
    };
    if !parsed.correctable_fields().contains(&field) {
        bail!(
            "{target} has no {field} to correct; it carries {}",
            parsed.correctable_fields().join(", ")
        );
    }
    let value = amendment_value(value)?;
    if field == "stance" && PositionStance::parse(value).is_none() {
        bail!("--field stance takes for, against, or amend, not {value:?}");
    }
    // A corrected identity is recorded as fresh as any other write's.
    let defect = match field {
        "actor" => crate::coordinate::actor_defect(value),
        _ => None,
    };
    if let Some(defect) = defect {
        bail!(
            "--field {field} {value:?}: {}; name the value the entry should carry",
            defect.reason()
        );
    }
    if field == "planners" {
        if check_artifact_name(ctx, filename)?.1 != "plan" {
            bail!("planner corrections apply only to plans");
        }
        if note.is_none_or(|note| note.trim().is_empty()) {
            bail!("planner corrections require --note <reason>");
        }
        let planners = planners_from_correction(value)?;
        ensure_fresh_planners(&planners, ctx.session.as_deref(), "omit the field")?;
    }
    if field == "scope" {
        if check_artifact_name(ctx, filename)?.1 != JournalKind::Decision.as_str() {
            bail!("scope corrections apply only to decisions");
        }
        validate_decision_scope(value)?;
    }
    let note = note.map(str::trim).filter(|note| !note.is_empty());

    let dir = resolve_dir(&ctx.cwd)?;
    let _transition = lock_journal_transition(&dir)?;
    let (dir, path, topic) = open_artifact_for_amendment(ctx, filename)?;
    let events = read_events(&dir)?;
    let body = read_to_string_nofollow(&path)?;
    if !amend_target_exists(&events, filename, &parsed, Some(&body)) {
        bail!("no {target} on {filename}");
    }
    if field == "model" {
        let session = parsed
            .record(&events, filename)
            .and_then(|event| event.session());
        if let Some(defect) = crate::coordinate::model_defect(value, session)
            .or_else(|| crate::coordinate::model_defect(value, ctx.session.as_deref()))
        {
            bail!(
                "--field model {value:?}: {}; name the value the entry should carry",
                defect.reason()
            );
        }
    }
    if field == "option" {
        check_branch_correction(&events, filename, &parsed, value)?;
    }
    if field == "stance" && matches!(value, "amend" | "against") {
        if let Some(record) = parsed.record(&events, filename) {
            if let Some(accepted) = record.accepts.as_deref() {
                bail!(
                    "cannot correct stance of {target} to {value:?}: {target} accepts {accepted}"
                );
            }
        }
    }
    let settlement = settlement_of(&events, filename, &parsed);

    let now = Utc::now();
    let ts = now.to_rfc3339_opts(SecondsFormat::Secs, true);
    let (harness, _) = identity(ctx);
    let amendment_id = format!("cor-{}", ulid::Ulid::new().to_string().to_ascii_lowercase());
    let heading = format!(
        "### Correction {amendment_id} ({})",
        heading_stamp(attribution(ctx, harness.as_deref()), &ts)
    );
    let mut block = format!("Target: {target}\nField: {field}\nValue: {value}\n");
    if let Some(note) = note {
        block.push_str(&format!("\n{note}\n"));
    }
    let rendered = block_bytes(&heading, &block);
    let basis = crate::journal_exchange::body_digest(&body);
    let mut contents = String::with_capacity(body.len() + rendered.len());
    contents.push_str(&body);
    contents.push_str(&rendered);
    let cold = path.parent() != Some(dir.as_path());

    let mut event = JournalEvent::base(ctx, now, &topic, "correction");
    event.file = Some(filename.to_string());
    event.amendment_id = Some(amendment_id);
    event.target = Some(target.to_string());
    event.settlement = settlement;
    event.field = Some(field.to_string());
    event.value = Some(value.to_string());
    event.note = note.map(str::to_string);
    commit_body_and_event_in(
        ctx,
        &dir,
        filename,
        Some(basis),
        contents,
        &event,
        &[],
        cold,
    )?;
    println!("{}", path.display());
    Ok(0)
}

/// The settlement an amendment of an answer is made against: the question's
/// latest answer. Every other target has none.
pub(super) fn settlement_of(
    events: &[JournalEvent],
    filename: &str,
    target: &AmendTarget,
) -> Option<String> {
    let AmendTarget::Answer(question) = target else {
        return None;
    };
    Amendments::collect(events, filename)
        .settlement_id(question)
        .map(str::to_string)
}

/// Withdraw a recorded entry while leaving it visible.
///
/// A retracted position leaves the stance tally and the branches argued under
/// a question, and a retracted answer reopens the question it settled. The
/// block stays where it was filed, because an argument withdrawn and an
/// argument never made are different records and only one of them shows that
/// somebody changed their mind.
pub(super) fn retract(ctx: &Ctx, filename: &str, target: &str, body_file: &str) -> Result<i32> {
    let Some(parsed) = AmendTarget::parse(target).filter(AmendTarget::retractable) else {
        bail!(
            "{target:?} is not an entry to retract: pass a position ID, an evidence ID, or \
             `answer:<question id>`"
        );
    };
    // Target and artifact preflight precede any wait on the body source.
    open_artifact_for_amendment(ctx, filename)?;
    let body = read_body_verbatim(body_file)?;
    if body.trim().is_empty() {
        bail!("a retraction must say why the entry no longer holds");
    }

    let dir = resolve_dir(&ctx.cwd)?;
    let _transition = lock_journal_transition(&dir)?;
    let (dir, path, topic) = open_artifact_for_amendment(ctx, filename)?;
    let events = read_events(&dir)?;
    let artifact = read_to_string_nofollow(&path)?;
    if !amend_target_exists(&events, filename, &parsed, Some(&artifact)) {
        bail!("no {target} on {filename}");
    }
    let amendments = Amendments::collect(&events, filename);
    let already = match &parsed {
        AmendTarget::Answer(question) => !amendments.answer_stands(question),
        _ => amendments.is_retracted(target),
    };
    if already {
        bail!("{target} is already retracted");
    }
    let settlement = settlement_of(&events, filename, &parsed);

    let now = Utc::now();
    let ts = now.to_rfc3339_opts(SecondsFormat::Secs, true);
    let (harness, _) = identity(ctx);
    let amendment_id = format!("ret-{}", ulid::Ulid::new().to_string().to_ascii_lowercase());
    let heading = format!(
        "### Retraction {amendment_id} ({})",
        heading_stamp(attribution(ctx, harness.as_deref()), &ts)
    );
    let text = format!("Target: {target}\n\n{body}");

    let mut event = JournalEvent::base(ctx, now, &topic, "retraction");
    event.file = Some(filename.to_string());
    event.amendment_id = Some(amendment_id);
    event.target = Some(target.to_string());
    event.settlement = settlement;
    event.note = Some(body.trim().to_string());
    let cold = path.parent() != Some(dir.as_path());
    let basis = crate::journal_exchange::body_digest(&artifact);
    let block = block_bytes(&heading, &text);
    let contents = artifact + &block;
    if events
        .iter()
        .any(|e| e.file == event.file && e.evidence_id == event.target && e.typed_evidence())
    {
        if !relations::attributable(&event) {
            bail!("withdrawing typed evidence requires a declared actor or harness and session");
        }
        let mut history = read_events_strict_in(&dir)?.context("missing evidence history")?;
        check_evidence_keys(&history)?;
        event.digest = Some(crate::journal_exchange::body_digest(&block));
        event.storage_at_write = Some(if cold { "archived" } else { "hot" }.into());
        history.push(event.clone());
        check_evidence_blocks_in(Some(&dir), &contents, &history, filename)?;
    }
    commit_body_and_event_in(
        ctx,
        &dir,
        filename,
        Some(basis),
        contents,
        &event,
        &[],
        cold,
    )?;
    println!("{}", path.display());
    Ok(0)
}
