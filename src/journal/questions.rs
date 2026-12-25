use super::*;

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct OpenQuestion {
    pub(crate) file: String,
    pub(crate) topic: String,
    pub(crate) question: String,
    pub(crate) placement: String,
    /// Who may settle it: `person` when absent (the classic default),
    /// `anyone`, or `delegate:<name>`. An agent reading this view knows
    /// whether it may answer or must prompt; a delegate knows the question
    /// is waiting on it specifically.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) settle_by: Option<String>,
    /// The prose the question was posed with, so a prompt can show what is
    /// being asked without the caller opening the artifact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) heading: Option<String>,
    /// Who ran the command that posed it, when somebody declared an actor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) actor: Option<String>,
    /// The subject it was posed for, when the invocation represented one. A
    /// delegate reading this queue tells a question a lead posed for it from
    /// one the lead posed as itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) on_behalf_of: Option<String>,
    pub(crate) asked_at: String,
    /// Whether anybody was asked, which is a different fact from whether the
    /// question is answered: an unasked question needs a prompt, a delivered
    /// one needs patience, and a queue that cannot tell them apart reports
    /// both as work.
    pub(crate) delivery: DeliveryState,
    /// Every recorded delivery, oldest first. A repeat attempt is another row
    /// rather than a replacement: a question asked twice and still unanswered
    /// is more urgent than one asked once, and erasing the earlier attempt
    /// would hide exactly that.
    pub(crate) deliveries: Vec<QuestionDelivery>,
    /// The options to offer, each with how many positions argued that branch.
    /// A branch nobody argued is visible before the question is answered,
    /// which is the point of arguing them first.
    pub(crate) options: Vec<QuestionOption>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct QuestionOption {
    pub(super) option: String,
    pub(super) positions: usize,
}

/// One standing suggestion on an open question.
#[derive(Clone)]
pub(crate) struct Suggestion {
    /// The option suggested.
    pub(crate) option: String,
    /// The suggesting identity: `model via harness` when a model was
    /// declared, the actor when one was, and the harness otherwise.
    pub(crate) by: String,
    /// Who ran the command, when somebody declared an actor.
    pub(crate) actor: Option<String>,
    /// The subject the suggestion was recorded for, when the invocation
    /// represented one.
    pub(crate) on_behalf_of: Option<String>,
    /// The model that suggested it, when one was declared.
    pub(crate) model: Option<String>,
    /// The originating session used to validate the recorded model.
    session: Option<String>,
    pub(crate) at: String,
    /// The reason, recorded verbatim. Absent when the caller supplied none.
    pub(crate) note: Option<String>,
}

impl Serialize for Suggestion {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("option", &self.option)?;
        map.serialize_entry("by", &self.by)?;
        map.serialize_entry("at", &self.at)?;
        for (key, value) in [
            ("actor", &self.actor),
            ("on_behalf_of", &self.on_behalf_of),
            ("model", &self.model),
            ("note", &self.note),
        ] {
            if let Some(value) = value {
                map.serialize_entry(key, value)?;
            }
        }
        if !crate::coordinate::model_recorded(self.model.as_deref(), self.session.as_deref()) {
            map.serialize_entry("model_recorded", &false)?;
        }
        map.end()
    }
}

/// The suggestions standing on one question, oldest first. A suggestion is
/// input to a decision: it settles nothing and counts toward no branch, so
/// only the views built for the decider carry it.
pub(super) fn suggestions_from(
    events: &[JournalEvent],
    file: &str,
    question: &str,
) -> Vec<Suggestion> {
    events
        .iter()
        .filter(|event| {
            event.known()
                && event.event == "suggestion"
                && event.file.as_deref() == Some(file)
                && event.question_id.as_deref() == Some(question)
        })
        .filter_map(|event| {
            Some(Suggestion {
                option: event.option.clone()?,
                by: suggestion_identity(event),
                actor: event.actor.clone(),
                on_behalf_of: event.on_behalf_of.clone(),
                model: event.model.clone(),
                session: event.session().map(str::to_string),
                at: event.ts.clone(),
                note: event.note.clone(),
            })
        })
        .collect()
}

pub(super) fn suggestion_identity(event: &JournalEvent) -> String {
    crate::coordinate::display_model(
        event.harness(),
        event.model.as_deref(),
        event.session(),
        crate::coordinate::ModelStyle::Via,
    )
}

pub(super) fn is_zero_usize(value: &usize) -> bool {
    *value == 0
}

#[derive(Serialize)]
pub(super) struct QuestionViewJson<'a> {
    #[serde(flatten)]
    view: &'a QuestionView,
    #[serde(skip_serializing_if = "Option::is_none")]
    disposition: Option<QuestionDisposition>,
}

#[derive(Serialize)]
pub(super) struct OpenQuestions<'a> {
    schema: &'static str,
    dir: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    handle: Option<String>,
    /// Where this journal began recording deliveries. A reader cannot
    /// interpret `delivery: unknown` without it: the state means the question
    /// predates the record, and only the boundary says which questions those
    /// are. Absent until the first delivery is recorded, when every question
    /// predates it.
    #[serde(skip_serializing_if = "Option::is_none")]
    question_delivery: Option<Capability>,
    #[serde(skip_serializing_if = "is_zero_usize")]
    omitted_closed: usize,
    questions: Vec<QuestionViewJson<'a>>,
}

/// Settled answer carried on an answered slot in a handle-grouped ballot.
#[derive(Serialize)]
pub(super) struct QuestionAnswer {
    pub(super) option: String,
    pub(super) off_menu: bool,
    pub(super) settled_at: String,
}

#[derive(Serialize)]
pub(super) struct SuggestionCount {
    pub(super) option: String,
    pub(super) count: usize,
}

/// Consensus or split across standing suggestions on one question.
#[derive(Serialize)]
pub(super) struct SuggestionSummary {
    pub(super) kind: &'static str,
    pub(super) total: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) option: Option<String>,
    pub(super) counts: Vec<SuggestionCount>,
}

pub(super) fn summarize_suggestions(
    suggestions: &[Suggestion],
    offered: &[QuestionOption],
) -> Option<SuggestionSummary> {
    if suggestions.is_empty() {
        return None;
    }
    let mut tally: HashMap<&str, usize> = HashMap::new();
    for suggestion in suggestions {
        *tally.entry(suggestion.option.as_str()).or_default() += 1;
    }
    let mut counts: Vec<SuggestionCount> = Vec::new();
    for option in offered {
        if let Some(count) = tally.remove(option.option.as_str()) {
            counts.push(SuggestionCount {
                option: option.option.clone(),
                count,
            });
        }
    }
    for suggestion in suggestions {
        if let Some(count) = tally.remove(suggestion.option.as_str()) {
            counts.push(SuggestionCount {
                option: suggestion.option.clone(),
                count,
            });
        }
    }
    let (kind, option) = if counts.len() == 1 {
        ("consensus", Some(counts[0].option.clone()))
    } else {
        ("split", None)
    };
    Some(SuggestionSummary {
        kind,
        total: suggestions.len(),
        option,
        counts,
    })
}

pub(super) struct BallotSlot {
    slot: usize,
    pub(super) file: String,
    pub(super) question: String,
    pub(super) placement: Option<String>,
    pub(super) options: Vec<String>,
}

/// Every question in this journal with at least one `question-delivered` event
/// carrying exact `handle`, assigned immutable 1-based slots in order of each
/// question's first delivery under `handle`.
pub(super) fn ballot_slots(events: &[JournalEvent], handle: &str) -> Vec<BallotSlot> {
    let posed: HashMap<(&str, &str), &JournalEvent> = events
        .iter()
        .filter(|event| event.known() && event.event == "question")
        .filter_map(|event| {
            Some((
                (event.file.as_deref()?, event.question_id.as_deref()?),
                event,
            ))
        })
        .collect();
    let mut seen: HashSet<(&str, &str)> = HashSet::new();
    let mut slots = Vec::new();
    for event in events {
        if !(event.known()
            && event.event == "question-delivered"
            && event.handle.as_deref() == Some(handle))
        {
            continue;
        }
        let (Some(file), Some(question)) = (event.file.as_deref(), event.question_id.as_deref())
        else {
            continue;
        };
        let Some(posed_event) = posed.get(&(file, question)) else {
            continue;
        };
        if !seen.insert((file, question)) {
            continue;
        }
        slots.push(BallotSlot {
            slot: slots.len() + 1,
            file: file.to_string(),
            question: question.to_string(),
            placement: posed_event.placement.clone(),
            options: posed_event.options.clone().unwrap_or_default(),
        });
    }
    slots
}

/// Same-journal progress items and gated milestone waves waiting on one question.
#[derive(Default, Serialize)]
pub(super) struct QuestionWaitedBy {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) series_items: Vec<SeriesItemWaiter>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) milestone_waves: Vec<MilestoneWaveWaiter>,
}

impl QuestionWaitedBy {
    fn is_empty(&self) -> bool {
        self.series_items.is_empty() && self.milestone_waves.is_empty()
    }
}

/// One standing open progress item whose `waits_on` targets a question.
#[derive(Serialize)]
pub(super) struct SeriesItemWaiter {
    pub(super) series: String,
    pub(super) item: String,
    pub(super) title: String,
}

/// One gated wave of an open milestone whose `after_question` targets a question.
#[derive(Serialize)]
pub(super) struct MilestoneWaveWaiter {
    pub(super) milestone: String,
    pub(super) wave: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) title: Option<String>,
}

/// One question as the queue reports it: the question's own shape plus the
/// suggestions standing on it and any same-journal work waiting on it. The
/// shared question projections (inventory, catchup, and the workspace backlog)
/// keep their shape; suggestions and waits belong to the view a decider reads,
/// not to the artifact record.
#[derive(Serialize)]
pub(super) struct QuestionView {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) slot: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) status: Option<&'static str>,
    #[serde(flatten)]
    pub(super) question: OpenQuestion,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) answer: Option<QuestionAnswer>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) suggestions: Vec<Suggestion>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) suggestion_summary: Option<SuggestionSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) waited_by: Option<QuestionWaitedBy>,
}

impl QuestionView {
    pub(super) fn reply_letter(&self, idx: usize) -> Option<char> {
        if self.status != Some("open") {
            return None;
        }
        ballot_letter(idx, self.question.options.iter().map(|o| o.option.as_str()))
    }
}

pub(super) fn standing_series_waiter_matches(
    item: &series::Item,
    file: &str,
    question_id: &str,
) -> bool {
    item.stands()
        && item.state != series::ItemState::Done
        && item
            .waits_on
            .as_ref()
            .is_some_and(|wait| wait.file == file && wait.question == question_id)
}

pub(super) fn gated_milestone_wave_matches(
    ms: &milestone::Milestone,
    wave: &milestone::Wave,
    file: &str,
    question_id: &str,
) -> bool {
    wave.gated.unwrap_or(!ms.advisory_waves)
        && wave
            .after_question
            .as_ref()
            .is_some_and(|gate| gate.file == file && gate.question == question_id)
}

pub(super) fn short_artifact_topic(file: &str) -> String {
    parse_artifact_name(file)
        .map(|(_, topic, _)| topic)
        .unwrap_or_else(|| file.to_string())
}

pub(super) fn item_change_is_integrated(
    item: &series::Item,
    local_ledger: &crate::commands::progress::reader::Ledger,
    registry: &crate::commands::progress::reader::Registry,
    dir: &Path,
) -> bool {
    let Some(change) = item.change.as_deref() else {
        return false;
    };
    let foreign = item
        .project
        .as_deref()
        .filter(|slug| registry.slug_of(dir) != Some(*slug));
    let state = match foreign {
        None => local_ledger.state(change).ok().flatten(),
        Some(slug) => registry
            .get(slug)
            .and_then(|project| project.ledger.state(change).ok().flatten()),
    };
    state.is_some_and(|s| {
        s.closure
            .as_ref()
            .is_some_and(|c| c.outcome == crate::model::Closure::Integrated)
    })
}

/// Build the reverse index from `(discussion_file, question_id)` to every
/// active same-journal standing series item and open gated milestone wave
/// waiting on it, excluding items whose linked change is already integrated.
pub(super) fn waited_by_index(
    ctx: &Ctx,
    dir: &Path,
    events: &[JournalEvent],
) -> HashMap<(String, String), QuestionWaitedBy> {
    use crate::commands::progress::reader::{Ledger, Registry};

    let mut index: HashMap<(String, String), QuestionWaitedBy> = HashMap::new();
    let local_ledger = Ledger::local(ctx);
    let registry = Registry::lazy();
    for series in series::active_in(events) {
        for item in series.items {
            if !item.stands() || item.state == series::ItemState::Done {
                continue;
            }
            if item.waits_on.is_none() {
                continue;
            }
            if item_change_is_integrated(&item, &local_ledger, &registry, dir) {
                continue;
            }
            if let Some(wait) = item.waits_on {
                index
                    .entry((wait.file, wait.question))
                    .or_default()
                    .series_items
                    .push(SeriesItemWaiter {
                        series: series.file.clone(),
                        item: item.id,
                        title: item.title,
                    });
            }
        }
    }
    for ms in milestone::active_in(events) {
        for wave in ms.waves {
            if !wave.gated.unwrap_or(!ms.advisory_waves) {
                continue;
            }
            if let Some(gate) = wave.after_question {
                index
                    .entry((gate.file, gate.question))
                    .or_default()
                    .milestone_waves
                    .push(MilestoneWaveWaiter {
                        milestone: ms.file.clone(),
                        wave: wave.id,
                        title: wave.title,
                    });
            }
        }
    }
    index
}

pub(super) fn format_waited_by_line(waited_by: &QuestionWaitedBy) -> String {
    let mut parts =
        Vec::with_capacity(waited_by.series_items.len() + waited_by.milestone_waves.len());
    for waiter in &waited_by.series_items {
        let topic = short_artifact_topic(&waiter.series);
        if waiter.title.is_empty() {
            parts.push(format!("{topic}:{}", waiter.item));
        } else {
            parts.push(format!("{topic}:{} ({})", waiter.item, waiter.title));
        }
    }
    for waiter in &waited_by.milestone_waves {
        let topic = short_artifact_topic(&waiter.milestone);
        match waiter.title.as_deref().filter(|t| !t.is_empty()) {
            Some(title) => parts.push(format!("milestone {topic} wave {} ({title})", waiter.wave)),
            None => parts.push(format!("milestone {topic} wave {}", waiter.wave)),
        }
    }
    parts.join(", ")
}

/// Derive human-readable release lines for every active standing series item
/// and open gated milestone wave in the same journal whose wait named
/// `(filename, question_id)`, evaluated against `post_events`.
pub(super) fn released_wait_lines(
    ctx: &Ctx,
    dir: &Path,
    post_events: &[JournalEvent],
    filename: &str,
    question_id: &str,
    now: DateTime<Utc>,
) -> Result<Vec<String>> {
    use crate::commands::milestone::matrix;
    use crate::commands::progress::reader::{Ledger, PersonQuestions, Reader, Registry};

    let active_series = series::active_in(post_events);
    let matched_series: Vec<(&series::Series, Vec<&series::Item>)> = active_series
        .iter()
        .filter_map(|series| {
            let items: Vec<&series::Item> = series
                .items
                .iter()
                .filter(|item| standing_series_waiter_matches(item, filename, question_id))
                .collect();
            (!items.is_empty()).then_some((series, items))
        })
        .collect();

    let active_milestones = milestone::active_in(post_events);
    let matched_milestones: Vec<(&milestone::Milestone, Vec<usize>)> = active_milestones
        .iter()
        .filter_map(|ms| {
            let wave_indices: Vec<usize> = ms
                .waves
                .iter()
                .enumerate()
                .filter(|(_, wave)| gated_milestone_wave_matches(ms, wave, filename, question_id))
                .map(|(idx, _)| idx)
                .collect();
            (!wave_indices.is_empty()).then_some((ms, wave_indices))
        })
        .collect();

    if matched_series.is_empty() && matched_milestones.is_empty() {
        return Ok(Vec::new());
    }

    let matched_series_files: HashSet<&str> = matched_series
        .iter()
        .map(|(series, _)| series.file.as_str())
        .collect();

    let local_ledger = Ledger::local(ctx);
    let registry = Registry::lazy();
    registry.seed_events(dir, post_events.to_vec());
    let own_slug = registry.slug_of(dir).map(str::to_string);

    let need_milestones = !matched_milestones.is_empty()
        || active_milestones.iter().any(|ms| {
            ms.tracks.iter().any(|track| {
                track.role == milestone::TrackRole::Critical
                    && track
                        .reference
                        .project
                        .as_deref()
                        .is_none_or(|slug| own_slug.as_deref() == Some(slug))
                    && matched_series_files.contains(track.reference.file.as_str())
            })
        });

    let milestone_reports = if need_milestones {
        matrix::build_with_registry(
            dir,
            post_events,
            &local_ledger,
            &registry,
            None,
            false,
            false,
            now,
        )?
    } else {
        Vec::new()
    };

    let questions = PersonQuestions::new(dir, post_events);
    let reader = Reader::new(
        &local_ledger,
        dir,
        own_slug.as_deref(),
        post_events,
        &registry,
        &questions,
        now,
    );

    let mut lines = Vec::new();

    for (series, items) in matched_series {
        let mut rows = reader.rows(series)?;
        for report in &milestone_reports {
            for track in &report.tracks {
                let is_local_match = track.role == milestone::TrackRole::Critical
                    && track.unavailable.is_none()
                    && track
                        .project
                        .as_deref()
                        .is_none_or(|slug| own_slug.as_deref() == Some(slug))
                    && track.file == series.file;
                if !is_local_match {
                    continue;
                }
                for row in &mut rows {
                    if let Some(ms_row) = track.items.iter().find(|r| r.id == row.id) {
                        for blocker in &ms_row.blocked_by {
                            if !row.blocked_by.contains(blocker) {
                                row.blocked_by.push(blocker.clone());
                            }
                        }
                        if !row.blocked_by.is_empty()
                            && matches!(row.readiness, "ready" | "claimed")
                        {
                            row.readiness = "blocked";
                        }
                    }
                }
            }
        }

        let topic = short_artifact_topic(&series.file);
        for item in items {
            let Some(row) = rows.iter().find(|row| row.id == item.id) else {
                continue;
            };
            if row.stage == "integrated" {
                continue;
            }
            let label = if item.title.is_empty() {
                format!("{topic}:{}", item.id)
            } else {
                format!("{topic}:{} ({})", item.id, item.title)
            };
            let status = format_item_post_wait_readiness(row);
            lines.push(format!(
                "{label}: no longer waits on {question_id}; {status}"
            ));
        }
    }

    for (ms, wave_indices) in matched_milestones {
        let Some(report) = milestone_reports.iter().find(|r| r.file == ms.file) else {
            continue;
        };
        let topic = short_artifact_topic(&ms.file);
        for idx in wave_indices {
            let Some(wave) = report.waves.get(idx) else {
                continue;
            };
            let label = match wave.title.as_deref().filter(|t| !t.is_empty()) {
                Some(title) => format!("milestone {topic} wave {} ({title})", wave.id),
                None => format!("milestone {topic} wave {}", wave.id),
            };
            let status = format_milestone_wave_post_wait_readiness(report, idx);
            lines.push(format!(
                "{label}: no longer waits on {question_id}; {status}"
            ));
        }
    }

    Ok(lines)
}

pub(super) fn format_item_post_wait_readiness(
    row: &crate::commands::progress::reader::ItemRow,
) -> String {
    match row.readiness {
        "ready" => "ready".to_string(),
        "blocked" => {
            if row.blocked_by.is_empty() {
                "blocked".to_string()
            } else {
                let blockers: Vec<String> = row
                    .blocked_by
                    .iter()
                    .map(crate::commands::progress::reader::Blocker::display_short)
                    .collect();
                format!("still blocked by {}", blockers.join(", "))
            }
        }
        "claimed" => match &row.claimed {
            Some(claim) => format!("claimed by {}", claim.owner),
            None => "claimed".to_string(),
        },
        "in-flight" => match &row.change {
            Some(change) => format!("in-flight ({change}, {})", row.stage),
            None => format!("in-flight ({})", row.stage),
        },
        "complete" => format!("complete ({})", row.stage),
        other => other.to_string(),
    }
}

pub(super) fn format_milestone_wave_post_wait_readiness(
    report: &crate::commands::milestone::matrix::MilestoneReport,
    idx: usize,
) -> String {
    let mut blockers = Vec::new();
    for earlier in &report.waves[..idx] {
        let incomplete = earlier
            .critical
            .items
            .saturating_sub(earlier.critical.complete);
        if incomplete > 0 {
            blockers.push(format!(
                "wave {} ({incomplete} incomplete critical)",
                earlier.id
            ));
        }
        if earlier.effective_gated && earlier.question_answered == Some(false) {
            if let Some(gate) = &earlier.after_question {
                blockers.push(format!(
                    "wave {} (waiting on {})",
                    earlier.id, gate.question
                ));
            }
        }
    }
    if idx > 0 {
        for track in &report.tracks {
            if track.role == milestone::TrackRole::Critical {
                if let Some(reason) = &track.unavailable {
                    blockers.push(format!(
                        "critical track {} unavailable ({reason})",
                        track.display_name()
                    ));
                }
            }
        }
    }
    if blockers.is_empty() {
        "ready".to_string()
    } else {
        format!("still blocked by {}", blockers.join(", "))
    }
}

/// Every unanswered question across the journal, or a numbered ballot grouped
/// by delivery `--handle`.
pub(super) fn questions(
    ctx: &Ctx,
    handle: Option<&str>,
    include_closed: bool,
    json: bool,
    html_output: Option<page::QuestionsHtmlOutput<'_>>,
) -> Result<i32> {
    let handle = match handle {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                bail!("--handle must not be empty");
            }
            Some(trimmed)
        }
        None => None,
    };
    let dir = resolve_dir(&ctx.cwd)?;
    let events = read_events(&dir)?;
    let consumed = consumed_files(&events);
    let (archived, relocated) = archived_and_relocated_files(&events);
    let disposition_of =
        |file: &str| question_artifact_disposition(&dir, &consumed, &archived, &relocated, file);
    let mut waited_by_map = waited_by_index(ctx, &dir, &events);

    let (views, omitted_closed): (Vec<QuestionView>, usize) = if let Some(handle) = handle {
        let slots = ballot_slots(&events, handle);
        let mut by_key: HashMap<(String, String), OpenQuestion> =
            questions_from(&dir, &events, true)?
                .into_iter()
                .map(|question| ((question.file.clone(), question.question.clone()), question))
                .collect();
        let amendments_by_file = Amendments::collect_by_file(&events);
        let unamended = Amendments::default();
        let rows = slots
            .into_iter()
            .filter_map(|slot_info| {
                let question = by_key.remove(&(slot_info.file, slot_info.question))?;
                let amendments = amendments_by_file.get(&question.file).unwrap_or(&unamended);
                let answer = amendments.standing_answer(&question.question).map(
                    |(option, off_menu, settled_at)| QuestionAnswer {
                        option,
                        off_menu,
                        settled_at,
                    },
                );
                let status = if answer.is_some() { "answered" } else { "open" };
                let suggestions = suggestions_from(&events, &question.file, &question.question);
                let suggestion_summary = summarize_suggestions(&suggestions, &question.options);
                let waited_by = if answer.is_none() {
                    waited_by_map
                        .remove(&(question.file.clone(), question.question.clone()))
                        .filter(|waiters| !waiters.is_empty())
                } else {
                    None
                };
                Some(QuestionView {
                    slot: Some(slot_info.slot),
                    status: Some(status),
                    question,
                    answer,
                    suggestions,
                    suggestion_summary,
                    waited_by,
                })
            })
            .collect();
        (rows, 0)
    } else {
        let (list, omitted_closed) =
            questions_from_with_closed_count(&dir, &events, false, include_closed)?;
        let rows = list
            .into_iter()
            .map(|question| {
                let suggestions = suggestions_from(&events, &question.file, &question.question);
                let suggestion_summary = summarize_suggestions(&suggestions, &question.options);
                let waited_by = waited_by_map
                    .remove(&(question.file.clone(), question.question.clone()))
                    .filter(|waiters| !waiters.is_empty());
                QuestionView {
                    slot: None,
                    status: None,
                    question,
                    answer: None,
                    suggestions,
                    suggestion_summary,
                    waited_by,
                }
            })
            .collect();
        (rows, omitted_closed)
    };

    if json {
        let json_views: Vec<QuestionViewJson<'_>> = views
            .iter()
            .map(|view| {
                let disp = disposition_of(&view.question.file);
                QuestionViewJson {
                    view,
                    disposition: (disp != QuestionDisposition::Open).then_some(disp),
                }
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&OpenQuestions {
                schema: "arc-journal-questions/4",
                dir: dir.display().to_string(),
                handle: handle.map(str::to_string),
                question_delivery: capability(&events, QUESTION_DELIVERY_CAPABILITY),
                omitted_closed,
                questions: json_views,
            })?
        );
        return Ok(0);
    }

    if let Some(html_output) = html_output {
        return page::render_questions(ctx, &dir, handle, &views, html_output);
    }

    let disposition_tag = |file: &str| -> &'static str {
        match disposition_of(file) {
            QuestionDisposition::Open => "",
            QuestionDisposition::Consumed => " [consumed]",
            QuestionDisposition::Archived => " [archived]",
            QuestionDisposition::Missing => " [missing]",
        }
    };

    if let Some(handle) = handle {
        if views.is_empty() {
            println!("no questions recorded under handle {handle}");
            return Ok(0);
        }
        let answered_count = views
            .iter()
            .filter(|view| view.status == Some("answered"))
            .count();
        println!(
            "ballot {handle} ({answered_count} of {} answered):",
            views.len()
        );
        let mut has_letters = false;
        for view in &views {
            let slot = view.slot.unwrap_or(0);
            let question = &view.question;
            let status = view.status.unwrap_or("open");
            let disp_tag = disposition_tag(&question.file);
            if status == "answered" {
                println!(
                    "  {slot}. [answered]{disp_tag}  {}  {}  {}",
                    question.topic,
                    question.placement,
                    question.heading.as_deref().unwrap_or("")
                );
            } else {
                let settle_by = match &question.settle_by {
                    None => "person".to_string(),
                    Some(value) => value.clone(),
                };
                println!(
                    "  {slot}. [open]{disp_tag}  {}  {}  {}  settle by: {}",
                    question.topic,
                    question.placement,
                    question.heading.as_deref().unwrap_or(""),
                    settle_by
                );
            }
            println!("    {} in {}", question.question, question.file);
            for (idx, option) in question.options.iter().enumerate() {
                if let Some(letter) = view.reply_letter(idx) {
                    has_letters = true;
                    println!(
                        "    {letter}) {} ({} argued)",
                        option.option, option.positions
                    );
                } else {
                    println!("    - {} ({} argued)", option.option, option.positions);
                }
            }
            if let Some(ans) = &view.answer {
                if ans.off_menu {
                    println!("    answered: (other) {} ({})", ans.option, ans.settled_at);
                } else {
                    println!("    answered: {} ({})", ans.option, ans.settled_at);
                }
            }
            if let Some(summary) = &view.suggestion_summary {
                match summary.kind {
                    "consensus" => {
                        let opt = summary.option.as_deref().unwrap_or("");
                        println!("    suggestions: consensus on {opt} ({})", summary.total);
                    }
                    _ => {
                        let breakdown: Vec<String> = summary
                            .counts
                            .iter()
                            .map(|count| format!("{} {}", count.option, count.count))
                            .collect();
                        println!("    suggestions: split ({})", breakdown.join(", "));
                    }
                }
            }
            for suggestion in &view.suggestions {
                println!("    suggested: {} by {}", suggestion.option, suggestion.by);
            }
            if let Some(waited_by) = &view.waited_by {
                println!("    waited on by: {}", format_waited_by_line(waited_by));
            }
        }
        if answered_count < views.len() {
            let shortcut = if has_letters {
                "`<slot><letter>` where labeled, "
            } else {
                ""
            };
            println!(
                "answer batch: arc journal answer --handle {handle} --batch -  (lines: {shortcut}`<slot>=<option>` or `<slot> other <text>`)"
            );
        }
        return Ok(0);
    }

    if views.is_empty() {
        println!("no question is awaiting settlement");
        if omitted_closed > 0 {
            let word = if omitted_closed == 1 {
                "question"
            } else {
                "questions"
            };
            println!(
                "({omitted_closed} unanswered {word} on closed, archived, or relocated artifacts omitted; pass --include-closed to inspect)"
            );
        }
        return Ok(0);
    }
    println!("questions awaiting settlement ({}):", views.len());
    for view in &views {
        let question = &view.question;
        let settle_by = match &question.settle_by {
            None => "person".to_string(),
            Some(value) => value.clone(),
        };
        let disp_tag = if include_closed {
            disposition_tag(&question.file)
        } else {
            ""
        };
        println!(
            "  [{}]{disp_tag}  {}  {}  {}  {}  settle by: {}",
            question.delivery.label(),
            question.asked_at,
            question.topic,
            question.placement,
            question.heading.as_deref().unwrap_or(""),
            settle_by
        );
        println!("    {} in {}", question.question, question.file);
        for option in &question.options {
            println!("    - {} ({} argued)", option.option, option.positions);
        }
        for suggestion in &view.suggestions {
            println!("    suggested: {} by {}", suggestion.option, suggestion.by);
        }
        if let Some(waited_by) = &view.waited_by {
            println!("    waited on by: {}", format_waited_by_line(waited_by));
        }
        println!(
            "    answer: arc journal answer {} --question {} --option <choice> --body-file -",
            question.file, question.question
        );
    }
    if omitted_closed > 0 {
        let word = if omitted_closed == 1 {
            "question"
        } else {
            "questions"
        };
        println!(
            "({omitted_closed} unanswered {word} on closed, archived, or relocated artifacts omitted; pass --include-closed to inspect)"
        );
    }
    Ok(0)
}
