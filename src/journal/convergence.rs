use super::*;

/// One question on a discussion, with what has been argued under it.
///
/// `branches` counts positions per option rather than listing them, because
/// the position ids are already in `rounds`; what a reader needs here is
/// whether an option was explored at all. An option with no positions is a
/// branch nobody argued, which is the difference between a choice made between
/// two explored futures and one made between two labels.
#[derive(Serialize)]
pub(super) struct DiscussionQuestion {
    pub(super) id: String,
    pub(super) placement: String,
    pub(super) options: Vec<String>,
    pub(super) branches: Vec<DiscussionBranch>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) answered: Option<DiscussionAnswer>,
    /// Whether anybody was asked. `answered` wins once the question is
    /// settled; before that the distinction between a question nobody
    /// prompted and one whose reply is pending is the whole of what is left
    /// to do.
    pub(crate) delivery: DeliveryState,
    /// Every recorded delivery, oldest first, including those made before an
    /// answer arrived.
    pub(crate) deliveries: Vec<QuestionDelivery>,
    /// Suggestions standing on this question when the view was derived. A
    /// suggestion never settles anything; it is here so the decider sees the
    /// advice beside the branches.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) suggestions: Vec<Suggestion>,
    /// An opening question is meant to settle a premise before anyone argues.
    /// Set when it is still open and positions exist anyway — the argument
    /// started without the premise it was supposed to rest on.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(super) argued_before_answered: bool,
}

#[derive(Serialize)]
pub(super) struct DiscussionBranch {
    pub(super) option: String,
    pub(super) positions: usize,
}

/// The branch a question settled on, and who settled it.
///
/// `actor` is whoever ran the command; `on_behalf_of` is the subject they ran
/// it for. Both are carried because collapsing them would credit a delegated
/// answer to the wrong side of the delegation, and a reader asking whether a
/// question was answered by someone who argued it needs the pair.
#[derive(Serialize)]
pub(super) struct DiscussionAnswer {
    pub(super) option: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) actor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) on_behalf_of: Option<String>,
}

/// One position in a round: its stable id, identity provenance, and optional
/// exact acceptance binding.
#[derive(Serialize)]
pub(super) struct DiscussionPosition {
    pub(super) id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) actor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) on_behalf_of: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    harness: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model_unavailable: Option<crate::model::ModelUnavailable>,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_resolution: Option<crate::model::SessionResolution>,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_resolution_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    accepts: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    accepts_revision: Option<String>,
}

/// The exact position and revision digest currently agreed upon.
#[derive(Clone, Serialize)]
pub(crate) struct AcceptedPosition {
    pub(crate) id: String,
    pub(crate) revision: String,
}

/// One standing participant's latest non-retracted position in the discussion.
#[derive(Clone, Serialize)]
pub(super) struct ParticipantLastPosition {
    pub(super) participant: String,
    pub(super) position_id: String,
    pub(super) round: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) stance: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) accepts: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    revision: Option<String>,
}

/// A contiguous run of two or more standing positions by the same participant
/// with no intervening reply from another participant.
#[derive(Clone, Serialize)]
pub(super) struct RepeatedTurn {
    pub(super) participant: String,
    pub(super) position_ids: Vec<String>,
    pub(super) count: usize,
}

/// A recorded typed acceptance that does not currently establish agreement.
#[derive(Clone, Serialize)]
pub(super) struct InactiveAcceptance {
    pub(super) position_id: String,
    pub(super) accepts: String,
    accepts_revision: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    current_revision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    accepted_by: Option<String>,
    pub(super) round: usize,
    pub(super) reason: &'static str,
}

/// Derived convergence state of a discussion, computed solely from typed
/// position and acceptance events and exact revision digests — never from prose.
#[derive(Clone, Serialize)]
pub(super) struct DiscussionConvergence {
    pub(super) state: &'static str,
    pub(super) accepted_position: Option<AcceptedPosition>,
    pub(super) accepted_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    accepted_actor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    accepted_on_behalf_of: Option<String>,
    pub(super) accepted_in_position: Option<String>,
    pub(super) accepted_round: Option<usize>,
    pub(super) last_positions: Vec<ParticipantLastPosition>,
    pub(super) repeated_same_party_turns: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) repeated_turns: Vec<RepeatedTurn>,
    pub(super) next_participant: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) next_participant_uncertainty: Option<&'static str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) inactive_acceptances: Vec<InactiveAcceptance>,
}

#[derive(Serialize)]
pub(super) struct DiscussionSummary {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) cited_by: Vec<serde_json::Value>,
    pub(super) storage: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) parked: Option<ParkInfo>,
    pub(super) resolution_status: Option<String>,
    pub(super) resolution_basis: Option<String>,
    pub(super) last_position_at: Option<String>,
    pub(super) has_archived_positions: Option<bool>,
    pub(super) schema: &'static str,
    pub(super) file: String,
    pub(super) topic: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) age_seconds: Option<u64>,
    /// `### Position` headings in the file that still stand — every position,
    /// however added, less the retracted ones.
    pub(super) positions: usize,
    pub(super) stances: StanceTally,
    /// Entries withdrawn on this artifact, with the reason each no longer
    /// holds. Their blocks stay in the file: an argument withdrawn and an
    /// argument never made are different records.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) retracted: Vec<Retracted>,
    /// Distinct `<model via harness>` identities from typed `position` events.
    /// Hand-written positions that never ran `journal position` are not counted
    /// here (they still count toward `positions` and `stances`).
    pub(super) participants: Vec<String>,
    /// Typed `position` events that named a `--ref`.
    pub(super) reply_refs: usize,
    /// Position blocks in the file that no `position` event carries: written by
    /// hand, recorded before ids existed, or carrying an id the log never saw.
    /// They are real positions — counted in `positions` and `stances` — that
    /// nothing can reference and therefore nothing can report as answered.
    pub(super) unplaced: usize,
    /// Positions the event log records whose ID has no recognized matching
    /// heading. The heading may be gone or malformed; only the mismatch is
    /// established. These positions still appear in `rounds` and `unanswered`.
    pub(super) detached: usize,
    /// Questions posed on this discussion, oldest first, each with the branches
    /// argued under it and the answer if one has been given.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) questions: Vec<DiscussionQuestion>,
    /// Visible question and answer blocks whose typed transition never landed.
    /// A command can be interrupted between the Markdown and JSONL appends;
    /// surfacing the IDs keeps that partial write out of silent derived state.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) unrecorded_question_blocks: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) unrecorded_answer_blocks: Vec<String>,
    pub(super) rounds: Vec<DiscussionRound>,
    pub(super) unanswered: Vec<String>,
    pub(super) convergence: DiscussionConvergence,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) resolution: Option<Resolution>,
}

#[derive(Default)]
pub(super) struct QuestionBlockIds {
    pub(super) questions: HashSet<String>,
    pub(super) answers: HashSet<String>,
}

pub(super) fn question_heading(line: &str) -> Option<(&'static str, &str)> {
    let line = markdown_syntax_line(line)?;
    for (kind, prefix, separator) in [
        ("question", "### Question ", " ("),
        ("answer", "### Answer ", " = "),
    ] {
        if let Some(id) = line
            .strip_prefix(prefix)
            .and_then(|rest| rest.split_once(separator).map(|(id, _)| id))
            .filter(|id| valid_question_id(id))
        {
            return Some((kind, id));
        }
    }
    None
}

pub(super) fn question_block_ids(
    body: &str,
    events: &[JournalEvent],
    filename: &str,
) -> QuestionBlockIds {
    let mut ids = QuestionBlockIds::default();
    let mut scan = EntryScan::default();
    for line in body.lines() {
        if quoted_entry_line(line, &mut scan, events, filename) {
            continue;
        }
        if let Some((kind, id)) = question_heading(line) {
            match kind {
                "question" => {
                    ids.questions.insert(id.to_string());
                }
                "answer" => {
                    ids.answers.insert(id.to_string());
                }
                _ => unreachable!(),
            }
        }
    }
    ids
}

pub(super) fn unrecorded_question_blocks(
    body: &str,
    events: &[JournalEvent],
    filename: &str,
) -> (Vec<String>, Vec<String>) {
    let blocks = question_block_ids(body, events, filename);
    let questions: HashSet<&str> = events
        .iter()
        .filter(|event| event.event == "question" && event.file.as_deref() == Some(filename))
        .filter_map(|event| event.question_id.as_deref())
        .collect();
    let answers: HashSet<&str> = events
        .iter()
        .filter(|event| event.event == "answer" && event.file.as_deref() == Some(filename))
        .filter_map(|event| event.question_id.as_deref())
        .collect();
    let mut unrecorded_questions = blocks
        .questions
        .into_iter()
        .filter(|id| !questions.contains(id.as_str()))
        .collect::<Vec<_>>();
    let mut unrecorded_answers = blocks
        .answers
        .into_iter()
        .filter(|id| !answers.contains(id.as_str()))
        .collect::<Vec<_>>();
    unrecorded_questions.sort();
    unrecorded_answers.sort();
    (unrecorded_questions, unrecorded_answers)
}

#[derive(Serialize)]
pub(super) struct DiscussionRound {
    pub(super) depth: usize,
    pub(super) positions: Vec<DiscussionPosition>,
    pub(super) participants: Vec<String>,
}

/// Maximum character count for a bounded unavailable-model cause inline inside
/// a position heading or discussion participant label.
pub(super) const POSITION_UNAVAILABLE_CAUSE_LIMIT: usize = 96;

/// Collapse newlines and repeated whitespace and bound a cause string to
/// `max_chars` characters, preserving single-line readability.
pub(super) fn compact_unavailable_cause(reason: &str, max_chars: usize) -> String {
    let normalized = reason.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.chars().count() <= max_chars {
        normalized
    } else {
        let prefix: String = normalized
            .chars()
            .take(max_chars.saturating_sub(1))
            .collect();
        format!("{prefix}…")
    }
}

/// Bounded cause explaining why a recorded event carries no model, derived from
/// `model_unavailable` first and `session_resolution` second.
pub(super) fn position_unavailable_cause(
    event: &JournalEvent,
    include_no_store: bool,
) -> Option<String> {
    if let Some(unavailable) = &event.model_provenance.model_unavailable {
        if !include_no_store && unavailable.kind == crate::model::ModelUnavailableKind::NoStore {
            return None;
        }
        return Some(format!(
            "{}: {}",
            unavailable.kind.as_str(),
            compact_unavailable_cause(&unavailable.reason, POSITION_UNAVAILABLE_CAUSE_LIMIT)
        ));
    }
    match event.session_resolution {
        Some(crate::model::SessionResolution::Unresolved) => {
            Some(match event.session_resolution_reason.as_deref() {
                Some(reason) if !reason.trim().is_empty() => format!(
                    "session unresolved: {}",
                    compact_unavailable_cause(reason, POSITION_UNAVAILABLE_CAUSE_LIMIT)
                ),
                _ => "session unresolved".to_string(),
            })
        }
        Some(crate::model::SessionResolution::Uncorroborated) => {
            let reason = event
                .session_resolution_reason
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty());
            if !include_no_store
                && reason.is_some_and(|value| value.starts_with("arc reads no session store"))
            {
                return None;
            }
            Some(match reason {
                Some(reason) => format!(
                    "session uncorroborated: {}",
                    compact_unavailable_cause(reason, POSITION_UNAVAILABLE_CAUSE_LIMIT)
                ),
                None => "session uncorroborated".to_string(),
            })
        }
        Some(crate::model::SessionResolution::Corroborated) | None => None,
    }
}

/// Proven non-model identity established by an event's actor, harness, and
/// session without inventing a model or reading any planned route.
pub(super) fn proven_filer_label(
    actor: Option<&str>,
    harness: Option<&str>,
    session: Option<&str>,
) -> Option<String> {
    let actor = actor
        .map(str::trim)
        .filter(|value| !value.is_empty() && !crate::coordinate::is_placeholder(value));
    let harness = harness
        .map(str::trim)
        .filter(|value| !value.is_empty() && !crate::coordinate::is_placeholder(value));
    let session = session
        .map(str::trim)
        .filter(|value| !value.is_empty() && !crate::coordinate::is_placeholder(value));
    let session_ref = match (harness, session) {
        (Some(harness), Some(session)) => Some(format!("{harness}/{session}")),
        (Some(harness), None) => Some(harness.to_string()),
        (None, Some(session)) => Some(format!("session {session}")),
        (None, None) => None,
    };
    match (actor, session_ref) {
        (Some(actor), Some(sref)) => {
            if harness
                .zip(session)
                .is_some_and(|(h, s)| actor == format!("{h}:{s}"))
            {
                Some(actor.to_string())
            } else {
                Some(format!("{actor} via {sref}"))
            }
        }
        (Some(actor), None) => Some(actor.to_string()),
        (None, Some(sref)) => Some(sref),
        (None, None) => None,
    }
}

/// Author label for a position or resolution in derived views (`journal
/// discussion` and `journal render`). Keeps the proven actor, represented
/// subject, or harness/session visible alongside any bounded unavailable cause
/// when no model was recorded, and never substitutes a planned route.
pub(super) fn position_author_label(
    event: &JournalEvent,
    amendments: Option<&Amendments>,
) -> String {
    let id = event.position_id.as_deref();
    let model = match (amendments, id) {
        (Some(amendments), Some(id)) => amendments.field(id, "model", event.model.as_deref()),
        _ => event.model.as_deref(),
    };
    let actor = match (amendments, id) {
        (Some(amendments), Some(id)) => amendments.field(id, "actor", event.actor.as_deref()),
        _ => event.actor.as_deref(),
    };
    let harness = event.harness();
    let session = event.session();
    let on_behalf_of = event
        .on_behalf_of
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());

    if let Some(subject) = on_behalf_of {
        if let Some(parsed) = crate::coordinate::ModelSubject::parse(subject) {
            let subject_session = parsed.session.or(session);
            if crate::coordinate::model_recorded(model, subject_session) {
                return crate::coordinate::display_model(
                    Some(parsed.harness),
                    model,
                    subject_session,
                    crate::coordinate::ModelStyle::Via,
                );
            }
            let filer = proven_filer_label(actor, harness, session);
            let author = match filer {
                Some(filer) if filer != subject => format!("{subject} (filed by {filer})"),
                _ => subject.to_string(),
            };
            return match position_unavailable_cause(event, true) {
                Some(cause) => format!("{author} [model unavailable: {cause}]"),
                None => format!("{author} (model not recorded)"),
            };
        }
        let has_model = crate::coordinate::model_recorded(model, session);
        let filer = if has_model {
            Some(crate::coordinate::display_model(
                harness,
                model,
                session,
                crate::coordinate::ModelStyle::Via,
            ))
        } else {
            proven_filer_label(actor, harness, session)
        };
        let author = match filer {
            Some(filer) if filer != subject => format!("{subject} (filed by {filer})"),
            _ => subject.to_string(),
        };
        return if has_model {
            author
        } else {
            match position_unavailable_cause(event, true) {
                Some(cause) => format!("{author} [model unavailable: {cause}]"),
                None => format!("{author} (model not recorded)"),
            }
        };
    }

    if crate::coordinate::model_recorded(model, session) {
        return crate::coordinate::display_model(
            harness,
            model,
            session,
            crate::coordinate::ModelStyle::Via,
        );
    }

    let filer = proven_filer_label(actor, harness, session);
    let cause = position_unavailable_cause(event, true);
    match (filer, cause) {
        (Some(who), Some(cause)) => format!("{who} [model unavailable: {cause}]"),
        (Some(who), None) => format!("{who} (model not recorded)"),
        (None, Some(cause)) => format!("{UNATTRIBUTED} [model unavailable: {cause}]"),
        (None, None) => format!("{UNATTRIBUTED} (model not recorded)"),
    }
}

/// Attribution for a Markdown `### Position` heading.
///
/// When `--on-behalf-of` names a represented subject, shows the represented
/// subject first (using the subject's own harness, never the filer's) and
/// names the filer beside it as `(filed by ...)`, matching
/// [`position_author_label`]. When no model was established, keeps the proven
/// actor or harness/session visible and attaches any non-storeless bounded
/// unavailable cause with local paths stripped so the heading stays
/// publishable and never collapses to a bare timestamp.
pub(super) fn position_heading_who(
    event: &JournalEvent,
    ctx: &Ctx,
    local_roots: &[PathBuf],
) -> String {
    let strip_cause = |raw: Option<String>| {
        raw.map(|cause| {
            let scanner = private_text::Scanner::new(local_roots.iter().cloned());
            scanner.strip(&cause)
        })
    };
    let on_behalf_of = event
        .on_behalf_of
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if let Some(subject) = on_behalf_of {
        let parsed = crate::coordinate::ModelSubject::parse(subject);
        let filer_model = if parsed.is_some() {
            ctx.invoker_attribution
                .get()
                .and_then(|invoker| invoker.model.as_deref())
        } else {
            event.model.as_deref()
        };
        let filer = if crate::coordinate::model_recorded(filer_model, event.session()) {
            Some(crate::coordinate::display_model(
                event.harness(),
                filer_model,
                event.session(),
                crate::coordinate::ModelStyle::Via,
            ))
        } else {
            proven_filer_label(event.actor.as_deref(), event.harness(), event.session())
        };
        let (subject_label, subject_has_model) = if let Some(parsed) = parsed {
            let subject_session = parsed.session.or(event.session());
            if crate::coordinate::model_recorded(event.model.as_deref(), subject_session) {
                (
                    crate::coordinate::display_model(
                        Some(parsed.harness),
                        event.model.as_deref(),
                        subject_session,
                        crate::coordinate::ModelStyle::Via,
                    ),
                    true,
                )
            } else {
                (subject.to_string(), false)
            }
        } else {
            (
                subject.to_string(),
                crate::coordinate::model_recorded(event.model.as_deref(), event.session()),
            )
        };
        let combined = match filer {
            Some(filer) if filer != subject_label => format!("{subject_label} (filed by {filer})"),
            _ => subject_label,
        };
        if subject_has_model {
            return combined;
        }
        return match strip_cause(position_unavailable_cause(event, false)) {
            Some(cause) => format!("{combined} [model unavailable: {cause}]"),
            None => combined,
        };
    }

    if crate::coordinate::model_recorded(event.model.as_deref(), event.session()) {
        return crate::coordinate::display_model(
            event.harness(),
            event.model.as_deref(),
            event.session(),
            crate::coordinate::ModelStyle::Via,
        );
    }
    let cause = strip_cause(position_unavailable_cause(event, false));
    if let Some(actor) = event
        .actor
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty() && !crate::coordinate::is_placeholder(value))
    {
        if cause.is_none()
            && event.session_resolution != Some(crate::model::SessionResolution::Unresolved)
        {
            return actor.to_string();
        }
    }
    let who = proven_filer_label(event.actor.as_deref(), event.harness(), event.session())
        .unwrap_or_else(|| UNATTRIBUTED.to_string());
    match cause {
        Some(cause) => format!("{who} [model unavailable: {cause}]"),
        None => who,
    }
}

/// The identity label a position or resolution carries: `<model> via <harness>`
/// when the model is established; missing models name the harness when present.
pub(super) fn event_identity_label(event: &JournalEvent) -> String {
    crate::coordinate::display_model(
        event.harness(),
        event.model.as_deref(),
        event.session(),
        crate::coordinate::ModelStyle::Via,
    )
}

/// What a view prints for an identity an event does not record: no harness to
/// name and no model to name it by.
pub(super) const UNATTRIBUTED: &str = "unattributed";

/// The recording an event names, `<harness>/<session>`, as far as it records
/// one.
pub(super) fn session_label(harness: Option<&str>, session: Option<&str>) -> String {
    match (harness, session) {
        (Some(harness), Some(session)) => format!("{harness}/{session}"),
        (Some(only), None) | (None, Some(only)) => only.to_string(),
        (None, None) => UNATTRIBUTED.to_string(),
    }
}

pub(super) const MAX_DISCUSSION_DEPTH: usize = 256;

pub(super) fn position_depth(
    start: usize,
    references: &[Option<String>],
    positions_by_id: &HashMap<&str, usize>,
) -> usize {
    let mut current = start;
    let mut depth = 1;
    let mut visited = HashMap::new();

    loop {
        if let Some(entry_depth) = visited.insert(current, depth) {
            return entry_depth;
        }
        let Some(parent) = references[current]
            .as_deref()
            .and_then(|reference| positions_by_id.get(reference))
            .copied()
        else {
            return depth;
        };
        if depth >= MAX_DISCUSSION_DEPTH {
            return MAX_DISCUSSION_DEPTH;
        }
        depth += 1;
        current = parent;
    }
}

/// Typed `position` events for one artifact, in ledger order.
pub(super) fn position_events<'a>(
    events: &'a [JournalEvent],
    filename: &str,
) -> Vec<&'a JournalEvent> {
    events
        .iter()
        .filter(|event| {
            event.event == "position" && event.file.as_deref() == Some(filename) && event.known()
        })
        .collect()
}

/// Distinct identities that filed a position, first appearance first.
pub(super) fn discussion_participants(
    positions: &[&JournalEvent],
    amendments: &Amendments,
) -> Vec<String> {
    let mut participants: Vec<String> = Vec::new();
    for event in positions {
        let label = amendments.identity_label(event);
        if !participants.contains(&label) {
            participants.push(label);
        }
    }
    participants
}

/// The two facts that say a decision was never actually tested: one voice
/// argued it, and no position answered another position.
///
/// Derived here rather than at each caller so the warning `consume` prints and
/// the view `discussion` renders cannot drift apart — a warning that disagreed
/// with the view a resolver just read would be worse than none.
pub(super) fn untested_discussion_from(
    positions: &[&JournalEvent],
    amendments: &Amendments,
) -> Vec<String> {
    if positions.is_empty() {
        return Vec::new();
    }
    let mut warnings = Vec::new();
    let participants = discussion_participants(positions, amendments);
    if participants.len() == 1 {
        warnings.push(format!(
            "every position came from one participant ({})",
            participants[0]
        ));
    }
    let (_, _, answered) = discussion_rounds(positions, amendments);
    if answered.is_empty() {
        warnings.push("no position answered another position".to_string());
    }
    warnings
}

pub(super) fn untested_discussion(events: &[JournalEvent], filename: &str) -> Vec<String> {
    let positions = position_events(events, filename);
    let amendments = Amendments::collect(events, filename);
    untested_discussion_from(&positions, &amendments)
}

pub(super) fn untested_discussion_in(
    dir: &Path,
    events: &[JournalEvent],
    filename: &str,
) -> Vec<String> {
    let body =
        artifact_body_path(dir, filename).and_then(|path| std::fs::read_to_string(path).ok());
    let resolved = resolve_artifact_entries(dir, events, filename, body.as_deref());
    let amendments = resolved.effective_amendments(events, filename);
    let positions: Vec<&JournalEvent> = resolved
        .position_events_indexed()
        .into_iter()
        .map(|(_, event)| event)
        .collect();
    untested_discussion_from(&positions, &amendments)
}

pub(super) fn discussion_rounds(
    positions: &[&JournalEvent],
    amendments: &Amendments,
) -> (Vec<DiscussionRound>, Vec<String>, HashSet<String>) {
    let positions_by_id: HashMap<&str, usize> = positions
        .iter()
        .enumerate()
        .filter_map(|(index, event)| event.position_id.as_deref().map(|id| (id, index)))
        .collect();
    let references = position_references(positions, amendments);
    let mut rounds: Vec<DiscussionRound> = Vec::new();

    for (index, event) in positions.iter().enumerate() {
        let Some(position_id) = event.position_id.as_ref() else {
            continue;
        };
        let depth = position_depth(index, &references, &positions_by_id);
        if !rounds.iter().any(|round| round.depth == depth) {
            rounds.push(DiscussionRound {
                depth,
                positions: Vec::new(),
                participants: Vec::new(),
            });
            rounds.sort_by_key(|round| round.depth);
        }
        let round = rounds
            .iter_mut()
            .find(|round| round.depth == depth)
            .expect("round was inserted");
        let effective_model = amendments.field(position_id, "model", event.model.as_deref());
        let has_model = crate::coordinate::model_recorded(effective_model, event.session());
        round.positions.push(DiscussionPosition {
            actor: amendments
                .field(position_id, "actor", event.actor.as_deref())
                .map(str::to_string),
            id: position_id.clone(),
            on_behalf_of: event.on_behalf_of.clone(),
            harness: event.harness().map(str::to_string),
            session: event.session().map(str::to_string),
            model_unavailable: (!has_model)
                .then(|| event.model_provenance.model_unavailable.clone())
                .flatten(),
            session_resolution: event.session_resolution,
            session_resolution_reason: event.session_resolution_reason.clone(),
            accepts: event.accepts.clone(),
            accepts_revision: event.accepts_revision.clone(),
        });
        let participant = amendments.identity_label(event);
        if !round.participants.contains(&participant) {
            round.participants.push(participant);
        }
    }

    let answered: HashSet<&str> = references
        .iter()
        .enumerate()
        .filter_map(|(index, reference)| {
            let reference = reference.as_deref()?;
            let target = positions_by_id.get(reference)?;
            (*target != index).then_some(reference)
        })
        .collect();
    let unanswered = positions
        .iter()
        .filter_map(|event| event.position_id.as_ref())
        .filter(|position_id| !answered.contains(position_id.as_str()))
        .cloned()
        .collect();

    let answered = answered
        .into_iter()
        .map(str::to_string)
        .collect::<HashSet<_>>();

    (rounds, unanswered, answered)
}

/// Canonical participant identity for discussion convergence and turn tracking.
///
/// Follows Arc's attribution precedence: a represented subject (`--on-behalf-of`)
/// identifies the party being represented; otherwise a validly recorded model
/// (qualified by harness when present) is primary; otherwise a declared actor
/// (qualified by harness when present); otherwise harness or session. Returns
/// `None` when no participant identity is established.
pub(super) fn position_party(event: &JournalEvent, amendments: &Amendments) -> Option<String> {
    if let Some(subject) = event
        .on_behalf_of
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return Some(subject.to_string());
    }
    let id = event.position_id.as_deref();
    let model = id
        .and_then(|id| amendments.field(id, "model", event.model.as_deref()))
        .or(event.model.as_deref())
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if let Some(model) = model {
        if crate::coordinate::model_defect(model, event.session()).is_none() {
            return Some(crate::coordinate::display_model(
                event.harness(),
                Some(model),
                event.session(),
                crate::coordinate::ModelStyle::Via,
            ));
        }
    }
    let actor = id
        .and_then(|id| amendments.field(id, "actor", event.actor.as_deref()))
        .or(event.actor.as_deref())
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if let Some(actor) = actor {
        return Some(match event.harness() {
            Some(harness) => format!("{actor} via {harness}"),
            None => actor.to_string(),
        });
    }
    match (
        event.harness(),
        event
            .session()
            .map(str::trim)
            .filter(|value| !value.is_empty()),
    ) {
        (Some(harness), Some(session)) => Some(format!("{harness}/{session}")),
        (Some(harness), None) => Some(harness.to_string()),
        (None, Some(session)) => Some(session.to_string()),
        (None, None) => None,
    }
}

/// Effective stance of a recorded position after amendments and block parsing.
pub(super) fn effective_position_stance(
    event: &JournalEvent,
    block_body: Option<&str>,
    amendments: &Amendments,
    events: &[JournalEvent],
    filename: &str,
) -> Option<String> {
    let block_stance = block_body.and_then(|body| block_stance_word(body, events, filename));
    let recorded = block_stance.or(event.stance.as_deref());
    match event.position_id.as_deref() {
        Some(id) => amendments.field(id, "stance", recorded).map(str::to_string),
        None => recorded.map(str::to_string),
    }
}

/// Content-addressed digest of a position's resolution at its current revision.
///
/// Binds the position ID, exact body text, effective stance, question branch,
/// and effective reply reference. Any body edit (via `journal redact` or manual
/// rewrite) or resolution-affecting correction (`stance`, `option`, `ref`)
/// produces a new digest so prior acceptances do not carry forward silently.
pub(super) fn position_revision(
    event: &JournalEvent,
    block_body: &str,
    amendments: &Amendments,
    events: &[JournalEvent],
    filename: &str,
) -> Result<String> {
    let id = event
        .position_id
        .as_deref()
        .context("position event missing position_id")?;
    let effective_stance =
        effective_position_stance(event, Some(block_body), amendments, events, filename);
    let effective_option = amendments.field(id, "option", event.option.as_deref());
    let effective_ref = amendments.field(id, "ref", event.reference.as_deref());
    let payload = serde_json::to_string(&(
        id,
        block_body,
        effective_stance.as_deref(),
        event.question_id.as_deref(),
        effective_option,
        effective_ref,
    ))?;
    Ok(crate::journal_exchange::body_digest(&payload))
}

pub(super) struct StandingPositionInfo<'a> {
    pos_idx: usize,
    log_idx: usize,
    event: &'a JournalEvent,
    id: String,
    party: Option<String>,
    depth: usize,
    stance: Option<String>,
    revision: Option<String>,
}

/// Derive convergence state, participant last positions, repeated same-party
/// turns, and next-turn attribution from direct typed journal events and
/// current artifact blocks.
pub(super) fn derive_convergence(
    events: &[JournalEvent],
    filename: &str,
    body: &str,
    amendments: &Amendments,
    _position_events: &[&JournalEvent],
    unplaced: usize,
) -> DiscussionConvergence {
    let direct = resolve_direct_artifact_entries(events, filename, Some(body));
    let indexed = direct.position_events_indexed();
    derive_convergence_resolved(events, filename, &direct, amendments, &indexed, unplaced)
}

/// Derive convergence state, participant last positions, repeated same-party
/// turns, and next-turn attribution from resolved direct and inherited entry
/// blocks.
pub(super) fn derive_convergence_resolved(
    events: &[JournalEvent],
    filename: &str,
    resolved: &ResolvedArtifactEntries<'_>,
    amendments: &Amendments,
    indexed_positions: &[(usize, &JournalEvent)],
    unplaced: usize,
) -> DiscussionConvergence {
    let position_events: Vec<&JournalEvent> =
        indexed_positions.iter().map(|(_, event)| *event).collect();
    let reopened_indices: Vec<usize> = events
        .iter()
        .enumerate()
        .filter(|(_, event)| {
            event.event == "reopened" && event.file.as_deref() == Some(filename) && event.known()
        })
        .map(|(idx, _)| idx)
        .collect();

    let positions_by_id: HashMap<&str, usize> = position_events
        .iter()
        .enumerate()
        .filter_map(|(index, event)| event.position_id.as_deref().map(|id| (id, index)))
        .collect();
    let references = position_references(&position_events, amendments);

    let mut all_info: Vec<StandingPositionInfo<'_>> = Vec::with_capacity(indexed_positions.len());
    for (pos_idx, (log_idx, event)) in indexed_positions.iter().enumerate() {
        let Some(id) = event.position_id.clone() else {
            continue;
        };
        let block_body = resolved.position_block_body(id.as_str());
        let party = position_party(event, amendments);
        let depth = position_depth(pos_idx, &references, &positions_by_id);
        let stance = effective_position_stance(event, block_body, amendments, events, filename);
        let revision = block_body
            .and_then(|body| position_revision(event, body, amendments, events, filename).ok());
        all_info.push(StandingPositionInfo {
            pos_idx,
            log_idx: *log_idx,
            event,
            id,
            party,
            depth,
            stance,
            revision,
        });
    }

    let info_by_id: HashMap<&str, usize> = all_info
        .iter()
        .enumerate()
        .map(|(i, info)| (info.id.as_str(), i))
        .collect();

    let standing: Vec<&StandingPositionInfo<'_>> = all_info
        .iter()
        .filter(|info| !amendments.position_retracted(info.event))
        .collect();

    // Each participant's latest standing position, in first-appearance order.
    let mut last_positions: Vec<ParticipantLastPosition> = Vec::new();
    for info in &standing {
        let Some(participant) = info.party.as_ref() else {
            continue;
        };
        let entry = ParticipantLastPosition {
            participant: participant.clone(),
            position_id: info.id.clone(),
            round: info.depth,
            stance: info.stance.clone(),
            accepts: info.event.accepts.clone(),
            revision: info.revision.clone(),
        };
        if let Some(existing) = last_positions
            .iter_mut()
            .find(|item| item.participant == *participant)
        {
            *existing = entry;
        } else {
            last_positions.push(entry);
        }
    }

    // Consecutive same-party turns among standing positions (in ledger order).
    let mut repeated_turns: Vec<RepeatedTurn> = Vec::new();
    let mut run_party: Option<String> = None;
    let mut run_ids: Vec<String> = Vec::new();
    for info in &standing {
        match (&run_party, &info.party) {
            (Some(prev), Some(curr)) if prev == curr => {
                run_ids.push(info.id.clone());
            }
            _ => {
                if let Some(prev) = run_party.take() {
                    if run_ids.len() >= 2 {
                        repeated_turns.push(RepeatedTurn {
                            participant: prev,
                            count: run_ids.len(),
                            position_ids: std::mem::take(&mut run_ids),
                        });
                    }
                }
                run_ids.clear();
                if let Some(curr) = &info.party {
                    run_party = Some(curr.clone());
                    run_ids.push(info.id.clone());
                }
            }
        }
    }
    if let Some(prev) = run_party {
        if run_ids.len() >= 2 {
            repeated_turns.push(RepeatedTurn {
                participant: prev,
                count: run_ids.len(),
                position_ids: run_ids,
            });
        }
    }
    let repeated_same_party_turns = !repeated_turns.is_empty();

    // Evaluate standing typed acceptances against exact target revisions and
    // subsequent challenges/amendments.
    let mut active_acceptance: Option<&StandingPositionInfo<'_>> = None;
    let mut inactive_acceptances: Vec<InactiveAcceptance> = Vec::new();

    for (standing_idx, info) in standing.iter().enumerate() {
        let (Some(target_id), Some(recorded_rev)) = (
            info.event.accepts.as_deref(),
            info.event.accepts_revision.as_deref(),
        ) else {
            continue;
        };

        let mut inactive_reason: Option<(&'static str, Option<String>)> = None;
        if info.party.is_none() || matches!(info.stance.as_deref(), Some("amend" | "against")) {
            inactive_reason = Some(("invalid-acceptance", None));
        } else if let Some(&target_idx) = info_by_id.get(target_id) {
            let target = &all_info[target_idx];
            if amendments.is_retracted(target_id) {
                inactive_reason = Some(("target-retracted", target.revision.clone()));
            } else if target.event.accepts.is_some() || target.party == info.party {
                inactive_reason = Some(("invalid-acceptance", target.revision.clone()));
            } else if target.revision.is_none() {
                inactive_reason = Some(("target-missing", None));
            } else if target.revision.as_deref() != Some(recorded_rev) {
                inactive_reason = Some(("target-edited", target.revision.clone()));
            } else {
                // Check whether any later standing position supersedes or challenges this acceptance.
                let superseded = standing[standing_idx + 1..].iter().any(|later| {
                    let corroborates = later.event.accepts.as_deref() == Some(target_id)
                        && later.event.accepts_revision.as_deref() == Some(recorded_rev);
                    if corroborates {
                        return false;
                    }
                    let challenges_stance =
                        matches!(later.stance.as_deref(), Some("amend" | "against"));
                    let accepts_other = later.event.accepts.is_some();
                    let new_root = references[later.pos_idx].is_none();
                    let after_reopen = reopened_indices
                        .iter()
                        .any(|&r| r > info.log_idx && r < later.log_idx);
                    challenges_stance || accepts_other || new_root || after_reopen
                });
                if superseded {
                    inactive_reason =
                        Some(("superseded-by-later-position", target.revision.clone()));
                }
            }
        } else {
            inactive_reason = Some(("target-missing", None));
        }

        if let Some((reason, current_revision)) = inactive_reason {
            inactive_acceptances.push(InactiveAcceptance {
                position_id: info.id.clone(),
                accepts: target_id.to_string(),
                accepts_revision: recorded_rev.to_string(),
                current_revision,
                accepted_by: info.party.clone(),
                round: info.depth,
                reason,
            });
        } else {
            active_acceptance = Some(info);
        }
    }

    let (
        state,
        accepted_position,
        accepted_by,
        accepted_actor,
        accepted_on_behalf_of,
        accepted_in_position,
        accepted_round,
    ) = match active_acceptance {
        Some(info) => (
            "agreed",
            Some(AcceptedPosition {
                id: info.event.accepts.clone().unwrap_or_default(),
                revision: info.event.accepts_revision.clone().unwrap_or_default(),
            }),
            info.party.clone(),
            amendments
                .field(&info.id, "actor", info.event.actor.as_deref())
                .map(str::to_string),
            info.event.on_behalf_of.clone(),
            Some(info.id.clone()),
            Some(info.depth),
        ),
        None => ("open", None, None, None, None, None, None),
    };

    // Determine next_participant strictly when two-party alternation uniquely
    // identifies one; otherwise report explicit uncertainty.
    let (next_participant, next_participant_uncertainty) = if state == "agreed" {
        (None, Some("agreed"))
    } else if unplaced > 0 {
        (None, Some("unplaced-positions"))
    } else if standing.is_empty() {
        (None, Some("no-positions"))
    } else if standing.iter().any(|info| info.party.is_none()) {
        (None, Some("unattributed-participant"))
    } else {
        let mut distinct_parties: Vec<&str> = Vec::new();
        for info in &standing {
            if let Some(p) = info.party.as_deref() {
                if !distinct_parties.contains(&p) {
                    distinct_parties.push(p);
                }
            }
        }
        if distinct_parties.len() == 1 {
            (None, Some("single-participant"))
        } else if distinct_parties.len() > 2 {
            (None, Some("multi-party"))
        } else if repeated_same_party_turns {
            (None, Some("repeated-same-party-turns"))
        } else {
            let max_depth = standing.iter().map(|info| info.depth).max().unwrap_or(0);
            let at_max_depth = standing
                .iter()
                .filter(|info| info.depth == max_depth)
                .count();
            let standing_ids: HashSet<&str> =
                standing.iter().map(|info| info.id.as_str()).collect();
            let answered_standing: HashSet<&str> = standing
                .iter()
                .filter_map(|info| {
                    let r = references[info.pos_idx].as_deref()?;
                    (r != info.id && standing_ids.contains(r)).then_some(r)
                })
                .collect();
            let mut unanswered_parties: Vec<&str> = Vec::new();
            for info in &standing {
                if !answered_standing.contains(info.id.as_str()) {
                    if let Some(p) = info.party.as_deref() {
                        if !unanswered_parties.contains(&p) {
                            unanswered_parties.push(p);
                        }
                    }
                }
            }
            if at_max_depth > 1 || unanswered_parties.len() > 1 {
                (None, Some("simultaneous-positions"))
            } else {
                let last_party = standing
                    .last()
                    .and_then(|info| info.party.as_deref())
                    .unwrap_or_default();
                let other = distinct_parties
                    .iter()
                    .copied()
                    .find(|&p| p != last_party)
                    .map(str::to_string);
                match other {
                    Some(next) => (Some(next), None),
                    None => (None, Some("single-participant")),
                }
            }
        }
    };

    DiscussionConvergence {
        state,
        accepted_position,
        accepted_by,
        accepted_actor,
        accepted_on_behalf_of,
        accepted_in_position,
        accepted_round,
        last_positions,
        repeated_same_party_turns,
        repeated_turns,
        next_participant,
        next_participant_uncertainty,
        inactive_acceptances,
    }
}

/// A thematic break, or the underline of a setext heading. Either one ends the
/// block above it, so a stance below belongs to the next section. Markdown
/// allows the marks to be spaced (`* * *`), so spacing is not what separates a
/// rule from prose.
pub(super) fn is_horizontal_rule(trimmed: &str) -> bool {
    let marks: Vec<u8> = trimmed
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    marks.len() >= 3
        && matches!(marks[0], b'-' | b'=' | b'_' | b'*')
        && marks.iter().all(|b| *b == marks[0])
}

/// Block syntax permits at most three columns of indentation. Tabs advance
/// to the next four-column stop, so a leading tab belongs to indented code.
pub(super) fn markdown_syntax_line(line: &str) -> Option<&str> {
    let mut columns = 0;
    let mut bytes = 0;
    for byte in line.bytes() {
        match byte {
            b' ' => columns += 1,
            b'\t' => columns += 4 - columns % 4,
            _ => break,
        }
        if columns >= 4 {
            return None;
        }
        bytes += 1;
    }
    Some(&line[bytes..])
}

/// A fence marker: its character, the length of its run, and whether anything
/// follows it.
///
/// A fence closes only on its own character, only on a run at least as long as
/// the one that opened it, and only when nothing follows the run — an opener
/// may carry an info string, and a closer may not, so a `` ```rust `` line
/// inside a fence is content rather than its end.
pub(super) fn fence_marker(line: &str) -> Option<(u8, usize, bool)> {
    let trimmed = markdown_syntax_line(line)?;
    let first = trimmed.as_bytes().first().copied()?;
    if !matches!(first, b'`' | b'~') {
        return None;
    }
    let run = trimmed.bytes().take_while(|b| *b == first).count();
    let bare = trimmed[run..].trim().is_empty();
    (run >= 3).then_some((first, run, bare))
}

/// The reading state of an entry scan: the open fence, and the entries whose
/// headings have already been met.
///
/// An entry ID names one entry. Its first heading is the entry; a later
/// heading carrying the same ID is a quotation of it and stays prose, so
/// quoting a recorded entry can neither close a fence nor become a second
/// entry.
#[derive(Default)]
pub(super) struct EntryScan {
    fence: Option<(u8, usize)>,
    seen: HashSet<(&'static str, String)>,
}

impl EntryScan {
    /// A scan that has already met every entry the log records on `filename`,
    /// for judging text that will be appended after them.
    pub(super) fn after_recorded(events: &[JournalEvent], filename: &str) -> Self {
        let mut scan = Self::default();
        for event in events
            .iter()
            .filter(|event| event.known() && event.file.as_deref() == Some(filename))
        {
            let key = match event.event.as_str() {
                "position" | "evidence" => entry_id(event).map(|id| (event_kind(event), id)),
                "question" => event.question_id.as_deref().map(|id| ("question", id)),
                _ => None,
            };
            if let Some((kind, id)) = key {
                scan.seen.insert((kind, id.to_string()));
            }
        }
        scan
    }
}

pub(super) fn event_kind(event: &JournalEvent) -> &'static str {
    if event.event == "position" {
        "position"
    } else {
        "evidence"
    }
}

/// The identity of the entry a heading line opens, when its ID is unique to it.
/// Answers are not keyed: a reopened question takes several.
pub(super) fn entry_key(line: &str) -> Option<(&'static str, String)> {
    if let Some((kind, Some(id))) = entry_heading(line) {
        return Some((kind, id));
    }
    match question_heading(line) {
        Some(("question", id)) => Some(("question", id.to_string())),
        _ => None,
    }
}

/// Whether a line is quoted rather than entry structure. Only a typed entry
/// recorded on this artifact, met for the first time, can recover from an
/// unterminated fence; a repeated heading is a quotation.
pub(super) fn quoted_entry_line(
    line: &str,
    scan: &mut EntryScan,
    events: &[JournalEvent],
    filename: &str,
) -> bool {
    match (scan.fence, fence_marker(line)) {
        (None, Some((marker, run, _))) => {
            scan.fence = Some((marker, run));
            true
        }
        (Some((marker, opened)), Some((closing, run, bare)))
            if marker == closing && run >= opened && bare =>
        {
            scan.fence = None;
            true
        }
        (Some(_), _) => {
            let recorded_question = question_heading(line).is_some_and(|(kind, id)| {
                events.iter().any(|event| {
                    event.known()
                        && event.file.as_deref() == Some(filename)
                        && event.event == kind
                        && event.question_id.as_deref() == Some(id)
                })
            });
            let recorded = recorded_question
                || entry_heading(line).is_some_and(|(kind, id)| {
                    id.is_some()
                        && events.iter().any(|event| {
                            event.known()
                                && event.file.as_deref() == Some(filename)
                                && event.event == kind
                                && entry_id(event) == id.as_deref()
                        })
                });
            let repeated = entry_key(line).is_some_and(|key| scan.seen.contains(&key));
            if recorded && !repeated {
                scan.fence = None;
                if let Some(key) = entry_key(line) {
                    scan.seen.insert(key);
                }
                return false;
            }
            true
        }
        (None, None) => match entry_key(line) {
            Some(key) => !scan.seen.insert(key),
            None => false,
        },
    }
}

pub(super) fn is_position_heading(line: &str) -> bool {
    matches!(entry_heading(line), Some(("position", _)))
}

pub(super) fn position_blocks(
    body: &str,
    events: &[JournalEvent],
    filename: &str,
) -> Vec<PositionBlock> {
    resolve_direct_artifact_entries(events, filename, Some(body)).position_blocks(events, filename)
}

/// One `### Position` block as the artifact carries it.
pub(super) struct PositionBlock {
    /// The ID its heading names, when the heading names one the reply graph
    /// can resolve.
    pub(super) id: Option<String>,
    pub(super) stance: BlockStance,
}

/// What a position block's first line said.
#[derive(Clone, Copy)]
pub(super) enum BlockStance {
    Stated(PositionStance),
    /// A first line shaped like a stance, naming one that does not exist.
    Other,
    /// A block that argues instead of voting, kept apart so a tally that
    /// undercounts says so instead of reading as a settled result.
    Unstated,
}

pub(super) fn parse_block_stance(value: &str) -> BlockStance {
    match PositionStance::parse(value) {
        Some(stance) => BlockStance::Stated(stance),
        None => BlockStance::Other,
    }
}

/// The stance each standing position states, after amendments.
///
/// A retracted position leaves the tally entirely: it was withdrawn, and a
/// withdrawn argument counted as a vote is what retraction exists to prevent,
/// so the count of positions and the tally over them stay the same set. A
/// corrected stance is the stance counted.
pub(super) fn stance_tally(
    blocks: &[PositionBlock],
    amendments: &Amendments,
) -> (usize, StanceTally) {
    let mut positions = 0;
    let mut tally = StanceTally::default();
    for block in blocks {
        let id = block.id.as_deref();
        if id.is_some_and(|id| amendments.is_retracted(id)) {
            continue;
        }
        positions += 1;
        let stance = match id.and_then(|id| amendments.field(id, "stance", None)) {
            Some(corrected) => parse_block_stance(corrected),
            None => block.stance,
        };
        match stance {
            BlockStance::Stated(PositionStance::For) => tally.in_favor += 1,
            BlockStance::Stated(PositionStance::Against) => tally.against += 1,
            BlockStance::Stated(PositionStance::Amend) => tally.amend += 1,
            BlockStance::Other => tally.other += 1,
            BlockStance::Unstated => tally.unstated += 1,
        }
    }
    (positions, tally)
}
