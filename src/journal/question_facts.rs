use super::*;

/// The prose a question was posed with, read from its block in the artifact.
///
/// The artifact's first heading is the wrong thing to show: on a scaffolded
/// discussion it is whatever the scaffold opens with, and on any file with
/// several questions it is the same string for all of them. A prompt needs
/// what was actually asked.
/// The file holding an artifact's body, hot journal first and cold archive
/// second. Consumption is what makes an artifact archivable, so anything that
/// reads a body derived from the event stream must look in both: the events
/// outlive the move and the reader would otherwise see the artifact vanish.
///
/// Only a bare artifact filename names a body, judged from its characters
/// before anything is read, and only a regular file there is one: a symbolic
/// link is not followed. A name an event records, or a caller passes, never
/// leads a reader out of the journal's directories.
pub(crate) fn artifact_body_path(hot: &Path, filename: &str) -> Option<PathBuf> {
    series::bare_artifact_kind(filename)?;
    [hot.join(filename), archive_dir(hot).join(filename)]
        .into_iter()
        .find(|path| std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file()))
}

pub(super) fn question_text(
    path: &Path,
    question_id: &str,
    events: &[JournalEvent],
    filename: &str,
) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut scan = EntryScan::default();
    let mut lines = text.lines().skip_while(|line| {
        quoted_entry_line(line, &mut scan, events, filename)
            || !markdown_syntax_line(line)
                .and_then(|line| line.strip_prefix("### Question "))
                .and_then(|rest| rest.strip_prefix(question_id))
                .is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
    });
    lines.next()?;
    lines
        .find(|line| !line.trim().is_empty())
        .map(|line| line.trim().to_string())
}

/// List the scaffolds a write can add to its body, or print one.
///
/// `--no-scaffold` implies kinds carry defaults and `--scaffold` names
/// built-ins, but neither said which exist or what any contains. A journal
/// artifact is append-only, so a caller choosing between them was guessing at
/// something it could not undo.
pub(super) fn scaffolds(ctx: &Ctx, show: Option<&str>, json: bool) -> Result<i32> {
    if let Some(name) = show {
        let raw = crate::commands::scaffold_resolve(ctx, name)?;
        let parsed = crate::commands::scaffold::parse(&raw)
            .with_context(|| format!("invalid scaffold {name:?}"))?;
        if json {
            let mut value = serde_json::json!({
                "schema": "arc-journal-scaffolds/2",
                "scaffold": name,
                "body": parsed.body,
            });
            if !parsed.meta.required.is_empty() {
                value["required"] = serde_json::json!(parsed.meta.required);
            }
            if let Some(siblings) = parsed.meta.siblings {
                value["siblings"] = serde_json::json!(siblings);
            }
            println!("{}", serde_json::to_string_pretty(&value)?);
        } else {
            let has_meta = !parsed.meta.required.is_empty() || parsed.meta.siblings.is_some();
            if !parsed.meta.required.is_empty() {
                println!("required: {}", parsed.meta.required.join(", "));
            }
            if let Some(siblings) = parsed.meta.siblings {
                println!("siblings: {}", siblings.as_str());
            }
            if has_meta && !parsed.body.is_empty() {
                println!();
            }
            print!("{}", parsed.body);
        }
        return Ok(0);
    }

    let defaults: Vec<(&str, &str)> = recognized_journal_kinds()
        .filter_map(|kind| {
            crate::commands::scaffold_default_for_kind(kind).map(|name| (kind, name))
        })
        .collect();
    let available = crate::commands::scaffolds_available(ctx);
    if json {
        let rows: Vec<serde_json::Value> = available
            .iter()
            .map(|(name, from_repo)| {
                let meta = crate::commands::scaffold_resolve(ctx, name)
                    .and_then(|raw| crate::commands::scaffold::parse(&raw))
                    .map(|parsed| parsed.meta)
                    .unwrap_or_default();
                let mut row = serde_json::json!({
                    "name": name,
                    "source": if *from_repo { "repository" } else { "built-in" },
                    "purpose": crate::commands::SCAFFOLD_BUILT_IN
                        .iter()
                        .find(|(known, _)| known == name)
                        .map(|(_, purpose)| *purpose),
                });
                if !meta.required.is_empty() {
                    row["required"] = serde_json::json!(meta.required);
                }
                if let Some(siblings) = meta.siblings {
                    row["siblings"] = serde_json::json!(siblings);
                }
                row
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "schema": "arc-journal-scaffolds/2",
                "scaffolds": rows,
                "kind_defaults": defaults
                    .iter()
                    .map(|(kind, name)| serde_json::json!({"kind": kind, "scaffold": name}))
                    .collect::<Vec<_>>(),
            }))?
        );
        return Ok(0);
    }

    println!("scaffolds (`--scaffold <name>` on any write):");
    for (name, from_repo) in &available {
        let purpose = crate::commands::SCAFFOLD_BUILT_IN
            .iter()
            .find(|(known, _)| known == name)
            .map(|(_, purpose)| *purpose)
            .unwrap_or("repository template");
        let source = if *from_repo {
            "  [.arc/templates, shadows any built-in of this name]"
        } else {
            ""
        };
        println!("  {name}  {purpose}{source}");
    }
    println!();
    if defaults.is_empty() {
        println!("no kind adds one unless asked.");
    } else {
        println!("added unless `--no-scaffold`:");
        for (kind, name) in &defaults {
            println!("  --kind {kind}  {name}");
        }
        println!("  every other kind records the body alone.");
    }
    println!();
    println!("read one before writing: `arc journal scaffolds --show <name>`");
    Ok(0)
}

/// Every `(discussion_file, question_id)` pair whose settlement currently
/// stands in `events` (i.e., an `answer` event exists and has not been
/// retracted).
pub(crate) fn answered_questions_in(events: &[JournalEvent]) -> HashSet<(&str, &str)> {
    let by_file = Amendments::collect_by_file(events);
    let unamended = Amendments::default();
    let amendments = |file: &str| by_file.get(file).unwrap_or(&unamended);
    events
        .iter()
        .filter(|event| event.event == "answer" && event.known())
        .filter_map(|event| Some((event.file.as_deref()?, event.question_id.as_deref()?)))
        .filter(|(file, question)| amendments(file).answer_stands(question))
        .collect()
}

/// Automatic joins may use only this project's regular local journal.
pub(crate) fn local_events(dir: &Path) -> Result<Option<Vec<JournalEvent>>> {
    anyhow::ensure!(
        crate::config::resolved(dir)
            != crate::config::resolved(&crate::config::global_journal_dir()?),
        "global journal"
    );
    anyhow::ensure!(
        !std::env::var_os("ARC_JOURNAL_DIR").is_some_and(|s| s.is_empty()),
        "empty journal override"
    );
    for path in [dir, &dir.join("events.jsonl")] {
        if let Ok(meta) = std::fs::symlink_metadata(path) {
            anyhow::ensure!(!meta.is_symlink(), "redirected journal");
        }
    }
    read_events_strict_in(dir)
}

/// A local person settlement explicitly attributed to the operator. A
/// correction to the question or the standing answer needs a fresh basis.
pub(crate) fn operator_answer(
    dir: &Path,
    events: &[JournalEvent],
    file: &str,
    question: &str,
    digest: &str,
) -> Result<Option<(String, String)>> {
    use std::io::Read;
    anyhow::ensure!(
        series::bare_artifact_kind(file).as_deref() == Some("discussion")
            && valid_question_id(question)
            && valid_digest(digest),
        "invalid operator answer reference"
    );
    ensure_storage_settled(dir, events, file)?;
    anyhow::ensure!(
        !pending_transition(dir, events, file) && relocation(events, file).is_none(),
        "operator source unavailable"
    );
    let held: Vec<_> = events
        .iter()
        .filter(|e| e.file.as_deref() == Some(file))
        .cloned()
        .collect();
    let mut amendments = Amendments::default();
    let mut posed = None;
    let mut answer = None;
    for event in &held {
        if event.question_id.as_deref() == Some(question) {
            match event.event.as_str() {
                "question"
                    if posed.is_none()
                        && event.known()
                        && matches!(event.settle_by.as_deref(), None | Some("person")) =>
                {
                    posed = Some(event)
                }
                "answer"
                    if posed.is_some() && event.known() && !amendments.answer_stands(question) =>
                {
                    answer = Some(event);
                }
                "question" | "answer" => return Ok(None),
                _ => {}
            }
        }
        amendments.observe(event);
    }
    let Some(answer) = answer else {
        return Ok(None);
    };
    let Some(actor) = answer.actor.as_ref().filter(|s| !s.trim().is_empty()) else {
        return Ok(None);
    };
    if answer.on_behalf_of.as_ref().unwrap_or(actor) != "operator"
        || answer.digest.as_deref() != Some(digest)
        || !amendments.answer_stands(question)
        || !amendments.corrected_fields(question).is_empty()
        || !amendments
            .corrected_fields(&format!("answer:{question}"))
            .is_empty()
    {
        return Ok(None);
    }
    let settlement = answer
        .settlement_id()
        .context("missing operator settlement")?;
    let mut body = String::new();
    open_artifact_body_nofollow(dir, file)?
        .context("missing discussion")?
        .read_to_string(&mut body)?;
    let sections = crate::journal_exchange::sections(&body, &held)?;
    let key = format!("answer:{question}:{settlement}");
    anyhow::ensure!(
        sections.iter().any(|s| s.id == key
            && crate::journal_exchange::body_digest(&body[s.start..s.end]) == digest),
        "operator source bytes unavailable"
    );
    Ok(Some((settlement, actor.clone())))
}

/// Settlement and delivery facts without looking up the question's prose.
#[derive(Serialize)]
pub(crate) struct QuestionFacts {
    // Startup compares successive settlements without exposing the choice.
    #[serde(skip)]
    pub(crate) settlement: Option<String>,
    #[serde(skip)]
    pub(crate) choice: Option<(String, bool, String)>,
    question_event: usize,
    pub(super) state: &'static str,
    pub(crate) delivery: DeliveryState,
    deliveries: usize,
    pub(super) settle_by: &'static str,
}

pub(crate) fn question_facts(
    events: &[JournalEvent],
    file: &str,
    id: &str,
) -> Option<QuestionFacts> {
    let (position, posed) = events.iter().enumerate().find(|(_, e)| {
        e.event == "question"
            && e.file.as_deref() == Some(file)
            && e.question_id.as_deref() == Some(id)
            && e.known()
    })?;
    let amendments = Amendments::collect(events, file);
    let answered = amendments.answer_stands(id);
    let deliveries = question_deliveries(events, file, id).len();
    Some(QuestionFacts {
        settlement: amendments.settlement_id(id).map(str::to_owned),
        choice: amendments.standing_answer(id),
        question_event: position,
        state: if answered {
            "answered"
        } else if amendments.settlement(id).is_some() {
            "retracted"
        } else {
            "open"
        },
        delivery: delivery_state(
            capability(events, QUESTION_DELIVERY_CAPABILITY).as_ref(),
            position,
            deliveries,
            answered,
        ),
        deliveries,
        settle_by: match posed.settle_by.as_deref() {
            None | Some("person") => "person",
            Some("anyone") => "anyone",
            Some(by) if by.starts_with("delegate:") => "delegate",
            _ => "unknown",
        },
    })
}

/// Question records for exactly one file, including withdrawn settlements.
pub(crate) fn question_facts_in<'a>(
    events: &'a [JournalEvent],
    file: &'a str,
) -> impl Iterator<Item = QuestionFacts> + 'a {
    events
        .iter()
        .filter(move |e| e.event == "question" && e.file.as_deref() == Some(file))
        .filter_map(move |e| question_facts(events, file, e.question_id.as_deref()?))
}

pub(super) fn archived_and_relocated_files(
    events: &[JournalEvent],
) -> (HashSet<&str>, HashSet<&str>) {
    let mut archived = HashSet::new();
    let mut relocated = HashSet::new();
    for event in events {
        if !event.known() {
            continue;
        }
        let Some(file) = event.file.as_deref() else {
            continue;
        };
        match event.event.as_str() {
            "archived" => {
                archived.insert(file);
            }
            "unarchived" => {
                archived.remove(file);
            }
            "storage-completed" => match event.storage_operation.as_deref() {
                Some("archive") => {
                    archived.insert(file);
                }
                Some("unarchive") => {
                    archived.remove(file);
                }
                _ => {}
            },
            "relocated" => {
                relocated.insert(file);
            }
            _ => {}
        }
    }
    (archived, relocated)
}

pub(super) fn question_artifact_disposition(
    dir: &Path,
    consumed: &HashSet<&str>,
    archived: &HashSet<&str>,
    relocated: &HashSet<&str>,
    file: &str,
) -> QuestionDisposition {
    if consumed.contains(file) {
        QuestionDisposition::Consumed
    } else if relocated.contains(file) {
        QuestionDisposition::Missing
    } else if archived.contains(file)
        || (!dir.join(file).is_file() && archive_dir(dir).join(file).is_file())
    {
        QuestionDisposition::Archived
    } else if dir.join(file).is_file() {
        QuestionDisposition::Open
    } else {
        QuestionDisposition::Missing
    }
}

pub(super) fn questions_from(
    dir: &Path,
    events: &[JournalEvent],
    include_answered: bool,
) -> Result<Vec<OpenQuestion>> {
    questions_from_with_closed_count(dir, events, include_answered, include_answered)
        .map(|(list, _)| list)
}

pub(super) fn questions_from_with_closed_count(
    dir: &Path,
    events: &[JournalEvent],
    include_answered: bool,
    include_closed: bool,
) -> Result<(Vec<OpenQuestion>, usize)> {
    let by_file = Amendments::collect_by_file(events);
    let unamended = Amendments::default();
    let amendments = |file: &str| by_file.get(file).unwrap_or(&unamended);
    let answered = answered_questions_in(events);
    let consumed = consumed_files(events);
    let (archived, relocated) = archived_and_relocated_files(events);
    let cold = archive_dir(dir);
    let marker = capability(events, QUESTION_DELIVERY_CAPABILITY);

    let mut positions_by_question: HashMap<(&str, &str), Vec<&JournalEvent>> = HashMap::new();
    let mut deliveries_by_question: HashMap<(&str, &str), Vec<QuestionDelivery>> = HashMap::new();
    for event in events {
        if !event.known() {
            continue;
        }
        let (Some(file), Some(question)) = (event.file.as_deref(), event.question_id.as_deref())
        else {
            continue;
        };
        match event.event.as_str() {
            "position" => {
                positions_by_question
                    .entry((file, question))
                    .or_default()
                    .push(event);
            }
            "question-delivered" => {
                deliveries_by_question
                    .entry((file, question))
                    .or_default()
                    .push(QuestionDelivery {
                        to: event.delivered_to.clone().unwrap_or_default(),
                        handle: event.handle.clone(),
                        actor: event.actor.clone(),
                        harness: event.harness().map(str::to_string),
                        session: event.session().map(str::to_string),
                        session_link: event.session_link.clone(),
                        ts: event.ts.clone(),
                    });
            }
            _ => {}
        }
    }

    let mut open = Vec::new();
    let mut omitted_closed = 0usize;
    for (posed_at, event) in events
        .iter()
        .enumerate()
        .filter(|(_, event)| event.event == "question" && event.known())
    {
        let (Some(file), Some(question)) = (event.file.as_deref(), event.question_id.as_deref())
        else {
            continue;
        };
        if !include_answered && answered.contains(&(file, question)) {
            continue;
        }
        if !include_closed {
            let is_closed_artifact = consumed.contains(file)
                || archived.contains(file)
                || relocated.contains(file)
                || (!dir.join(file).is_file() && cold.join(file).is_file());
            if is_closed_artifact {
                omitted_closed += 1;
                continue;
            }
        }
        let file_amendments = amendments(file);
        let q_positions = positions_by_question
            .get(&(file, question))
            .map_or(&[][..], Vec::as_slice);
        // The same `known()` gate the answered set and the question scan use.
        // This is the number an agent shows a person to say whether a branch
        // was argued, so a malformed event must not inflate it.
        let argued = |option: &str| {
            q_positions
                .iter()
                .filter(|event| {
                    !file_amendments.position_retracted(event)
                        && file_amendments.position_branch(event).as_deref() == Some(option)
                })
                .count()
        };
        let deliveries = deliveries_by_question
            .get(&(file, question))
            .cloned()
            .unwrap_or_default();
        open.push(OpenQuestion {
            delivery: delivery_state(
                marker.as_ref(),
                posed_at,
                deliveries.len(),
                answered.contains(&(file, question)),
            ),
            deliveries,
            heading: artifact_body_path(dir, file)
                .and_then(|path| question_text(&path, question, events, file)),
            file: file.to_string(),
            topic: event.topic.clone(),
            question: question.to_string(),
            placement: event.placement.clone().unwrap_or_default(),
            settle_by: event.settle_by.clone(),
            actor: event.actor.clone(),
            on_behalf_of: event.on_behalf_of.clone(),
            asked_at: event.ts.clone(),
            options: event
                .options
                .clone()
                .unwrap_or_default()
                .into_iter()
                .map(|option| QuestionOption {
                    positions: argued(&option),
                    option,
                })
                .collect(),
        });
    }
    open.sort_by(|left, right| right.asked_at.cmp(&left.asked_at));
    Ok((open, omitted_closed))
}

/// Where the artifact a question sits on stands in its lifecycle.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum QuestionDisposition {
    /// The artifact is still in the hot queue.
    Open,
    /// The artifact was consumed with an outcome; the question is an
    /// unresolved record on a closed file, not permission to reopen it.
    Consumed,
    /// The hot file is gone and the cold archive does not hold it either.
    Missing,
    /// The file sits in the cold archive.
    Archived,
}

/// One unanswered question projected for a cross-project view, with the
/// disposition of the artifact it sits on.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct WorkspaceQuestion {
    #[serde(flatten)]
    pub(crate) question: OpenQuestion,
    pub(crate) disposition: QuestionDisposition,
}

/// Which side of the offered menu an answer came from.
#[derive(Clone, Copy)]
pub(super) enum Chosen<'a> {
    Offered(&'a str),
    OffMenu(&'a str),
}

pub(super) fn events(ctx: &Ctx, limit: Option<usize>) -> Result<i32> {
    let dir = resolve_dir(&ctx.cwd)?;
    for event in read_events(&dir)?
        .into_iter()
        .take(limit.unwrap_or(usize::MAX))
    {
        println!("{}", serde_json::to_string(&event)?);
    }
    Ok(0)
}
