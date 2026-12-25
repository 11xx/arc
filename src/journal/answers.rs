use super::*;

/// Pose a question only a person can settle.
///
/// Placement is the whole design. An `opening` question is answered before any
/// position exists, so every participant argues from the same premise. A
/// `closing` question is answered once the argument is in, so the answer is
/// made with the reasoning in front of it. There is no mid-argument placement,
/// because a question that blocks mid-run turns a delegated argument into
/// something the caller has to watch.
pub(super) fn question(
    ctx: &Ctx,
    filename: &str,
    placement: &str,
    options: &[String],
    body_file: &str,
    settle_by: Option<&str>,
    delegate: Option<&str>,
) -> Result<i32> {
    let mut seen = HashSet::new();
    for option in options {
        if option.trim().is_empty() {
            bail!("an option cannot be empty");
        }
        if !seen.insert(option.as_str()) {
            bail!("option {option:?} is offered twice; a choice needs distinct answers");
        }
    }
    if options.len() < 2 {
        bail!("a question needs at least two options; one option is a statement");
    }
    open_discussion(ctx, filename)?;
    let body = read_body_verbatim(body_file)?;
    let resolution = resolve(&ctx.cwd)?;
    let anchor = resolution.anchor.clone();
    let _transition = lock_journal_transition(&resolution.directory)?;
    let (dir, path, topic) = open_discussion(ctx, filename)?;

    let now = Utc::now();
    // Posing records a question whose delivery this build can report, so the
    // facility is marked here as well as at the first delivery. Without it the
    // first question in a journal would read as predating the record, and a
    // project that has never delivered anything could never say that nobody
    // has been asked.
    ensure_capability(
        ctx,
        &dir,
        now,
        anchor.as_deref(),
        &read_events(&dir)?,
        QUESTION_DELIVERY_CAPABILITY,
    )?;
    let ts = now.to_rfc3339_opts(SecondsFormat::Secs, true);
    let question_id = format!("q-{}", ulid::Ulid::new().to_string().to_ascii_lowercase());
    let settle_by = match (settle_by, delegate) {
        (Some("person"), None) | (None, None) => None,
        (Some("anyone"), None) => Some("anyone".to_string()),
        (Some("delegate"), Some(name)) if name.trim().is_empty() => {
            bail!("--delegate <name> cannot be empty")
        }
        (Some("delegate"), Some(name)) => Some(format!("delegate:{}", name.trim())),
        (Some("delegate"), None) => {
            bail!("--settle-by delegate needs --delegate <name>: name who may answer")
        }
        (Some(other), _) if other != "person" && other != "anyone" => {
            bail!("unknown --settle-by value {other:?}; expected person, anyone, or delegate")
        }
        _ => bail!("--delegate is valid only with --settle-by delegate"),
    };
    // The heading carries the settle-by when it is not the default, so the
    // artifact itself answers "who may settle this" where the prose reads.
    let settle_label = match &settle_by {
        Some(value) if value != "person" => format!(" — settle by {value}"),
        _ => String::new(),
    };
    let heading = format!(
        "### Question {question_id} ({placement}, {ts}){settle_label} — {}",
        options.join(" | ")
    );
    let mut contents = read_to_string_nofollow(&path)?;
    let basis = crate::journal_exchange::body_digest(&contents);
    contents.push_str(&block_bytes(&heading, &body));

    let mut event = JournalEvent::base(ctx, now, &topic, "question");
    event.file = Some(filename.to_string());
    event.question_id = Some(question_id);
    event.placement = Some(placement.to_string());
    event.options = Some(options.to_vec());
    // Absent means the classic default: a person. Recording it explicitly
    // would rewrite the meaning of every event already on disk.
    event.settle_by = settle_by;
    commit_body_and_event(ctx, &dir, filename, Some(basis), contents, &event, &[])?;
    println!("{}", path.display());
    Ok(0)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn answer_dispatch(
    ctx: &Ctx,
    filename: Option<&str>,
    question_id: Option<&str>,
    option: Option<&str>,
    other: Option<&str>,
    body_file: Option<&str>,
    handle: Option<&str>,
    batch: Option<&str>,
) -> Result<i32> {
    if handle.is_some() || batch.is_some() {
        let Some(handle) = handle else {
            bail!("--batch requires --handle <opaque>");
        };
        let Some(batch) = batch else {
            bail!("--handle requires --batch <file|->");
        };
        let handle = handle.trim();
        if handle.is_empty() {
            bail!("--handle must not be empty");
        }
        if filename.is_some() {
            bail!(
                "do not pass a filename with --handle and --batch; target discussions come from the handle's slots"
            );
        }
        if question_id.is_some() || option.is_some() || other.is_some() {
            bail!(
                "do not combine --question, --option, or --other with --batch; put each slot's reply in the batch input"
            );
        }
        if batch == "-" && body_file == Some("-") {
            bail!(
                "--batch - and --body-file - cannot both read stdin; pass a file path for one of them"
            );
        }
        return batch_answer(ctx, handle, batch, body_file);
    }

    let Some(filename) = filename else {
        bail!(
            "pass <filename> and --question <id> to answer one question, or --handle <opaque> --batch <file|-> for a batch"
        );
    };
    let Some(question_id) = question_id else {
        bail!("--question <id> is required when answering a single question");
    };
    if option.is_none() && other.is_none() {
        bail!("--option or --other is required when answering a single question");
    }
    let Some(body_file) = body_file else {
        bail!("--body-file <file|-> is required when answering a single question");
    };
    answer(ctx, filename, question_id, option, other, body_file)
}

pub(super) fn unargued_closing_branches(
    events: &[JournalEvent],
    filename: &str,
    question_id: &str,
    placement: Option<&str>,
    offered: &[String],
) -> Vec<String> {
    if placement != Some("closing") {
        return Vec::new();
    }
    let argued: HashSet<&str> = events
        .iter()
        .filter(|event| {
            event.event == "position"
                && event.file.as_deref() == Some(filename)
                && event.question_id.as_deref() == Some(question_id)
        })
        .filter_map(|event| event.option.as_deref())
        .collect();
    offered
        .iter()
        .filter(|offered| !argued.contains(offered.as_str()))
        .cloned()
        .collect()
}

pub(super) fn print_answer_advisories(
    question_id: &str,
    chosen_display: &str,
    unargued: &[String],
    departed: &[Suggestion],
) {
    if !unargued.is_empty() {
        let branches = if unargued.len() == 1 {
            "one branch"
        } else {
            "branches"
        };
        println!(
            "warning: {question_id} was answered with {branches} never argued ({})",
            unargued.join(", ")
        );
    }
    if !departed.is_empty() {
        let named = departed
            .iter()
            .map(|suggestion| format!("{} by {}", suggestion.option, suggestion.by))
            .collect::<Vec<_>>()
            .join(", ");
        println!(
            "warning: {question_id} was answered with {chosen_display}, departing from standing suggestions ({named})"
        );
    }
}

/// Settle an open question by choosing one of the options it offered.
///
/// The losing branches are not deleted. A branch that was argued and not taken
/// is evidence about the one that was, and it is the only record that the
/// alternative was explored rather than never considered.
pub(super) fn answer(
    ctx: &Ctx,
    filename: &str,
    question_id: &str,
    option: Option<&str>,
    other: Option<&str>,
    body_file: &str,
) -> Result<i32> {
    open_discussion_for_answer(ctx, filename)?;
    let body = read_body_verbatim(body_file)?;
    let dir = resolve_dir(&ctx.cwd)?;
    let _transition = lock_journal_transition(&dir)?;
    let (dir, path, topic) = open_discussion_for_answer(ctx, filename)?;
    let events = read_events(&dir)?;
    let artifact = read_to_string_nofollow(&path)?;
    let (_, unrecorded_answers) = unrecorded_question_blocks(&artifact, &events, filename);
    if unrecorded_answers.iter().any(|id| id == question_id) {
        bail!(
            "{question_id} has a visible answer block with no typed event; repair the journal before settling it again"
        );
    }

    let Some(posed) = events.iter().find(|event| {
        event.known()
            && event.event == "question"
            && event.file.as_deref() == Some(filename)
            && event.question_id.as_deref() == Some(question_id)
    }) else {
        bail!("no question {question_id} on {filename}");
    };
    let offered = posed.options.clone().unwrap_or_default();
    // An answerer who steps outside the menu is settling the question, not
    // failing to answer it — every harness prompt offers that path, and
    // refusing it would send the answer back through prose arc cannot read.
    // It stays a separate flag so a mistyped option cannot become one
    // silently: a typo would then look like a decision.
    let chosen = match (option, other) {
        (Some(option), None) => {
            if !offered.iter().any(|value| value == option) {
                bail!(
                    "{option:?} is not one of the options {question_id} offered ({}); \
                     pass --other to answer outside them",
                    offered.join(", ")
                );
            }
            Chosen::Offered(option)
        }
        (None, Some(other)) if other.trim().is_empty() => {
            bail!("--other must say what the answer is")
        }
        // It is interpolated into a single-line `### Answer` heading, so a
        // newline would let the answer impersonate the next block heading at
        // exactly the point a parser resumes. Reasoning belongs in the body,
        // which is verbatim and unconstrained.
        (None, Some(other)) if other.contains(['\n', '\r']) => {
            bail!("--other must be a single line; put the reasoning in --body-file")
        }
        (None, Some(other)) => Chosen::OffMenu(other.trim()),
        _ => bail!("pass exactly one of --option or --other"),
    };
    if Amendments::collect(&events, filename).answer_stands(question_id) {
        bail!("{question_id} is already answered; open a successor question to revisit it");
    }
    // A warning, like every other thing this surface says about
    // participation. Enforcing it would measure the typed binding rather
    // than the arguing: a discussion whose positions argue every branch on
    // the merits without carrying the two flags would be refused, while a
    // thin position filed under each losing branch would satisfy it —
    // which is the choice-between-labels the requirement exists to
    // prevent. The answerer is told what was never argued and decides
    // whether that matters.
    let unargued = unargued_closing_branches(
        &events,
        filename,
        question_id,
        posed.placement.as_deref(),
        &offered,
    );

    let now = Utc::now();
    let ts = now.to_rfc3339_opts(SecondsFormat::Nanos, true);
    let (harness, _) = identity(ctx);
    let who = heading_stamp(attribution(ctx, harness.as_deref()), &ts);
    // A standing suggestion is advice the answerer may follow or leave. The
    // answer is still theirs to give; naming what it departed from keeps a
    // reader from reconstructing the standing advice out of branch prose.
    let suggestions = suggestions_from(&events, filename, question_id);
    let chosen_option = match chosen {
        Chosen::Offered(option) => Some(option),
        Chosen::OffMenu(_) => None,
    };
    let departed: Vec<Suggestion> = suggestions
        .into_iter()
        .filter(|suggestion| chosen_option != Some(suggestion.option.as_str()))
        .collect();
    let heading = match chosen {
        Chosen::Offered(option) => format!("### Answer {question_id} = {option} ({who})"),
        Chosen::OffMenu(answer) => {
            format!("### Answer {question_id} = (none offered) {answer} ({who})")
        }
    };
    let block = block_bytes(&heading, &body);
    let basis = crate::journal_exchange::body_digest(&artifact);
    let mut contents = String::with_capacity(artifact.len() + block.len());
    contents.push_str(&artifact);
    contents.push_str(&block);
    let cold = path.parent() != Some(dir.as_path());

    let mut event = JournalEvent::base(ctx, now, &topic, "answer");
    event.file = Some(filename.to_string());
    event.question_id = Some(question_id.to_string());
    event.digest = Some(crate::journal_exchange::body_digest(&block));
    match chosen {
        Chosen::Offered(option) => event.option = Some(option.to_string()),
        Chosen::OffMenu(answer) => {
            event.option = Some(answer.to_string());
            event.off_menu = Some(true);
        }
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
    let mut post_events = events;
    post_events.push(event);
    drop(_transition);
    println!("{}", path.display());
    let chosen_display = match chosen {
        Chosen::Offered(option) => option,
        Chosen::OffMenu(answer) => answer,
    };
    print_answer_advisories(question_id, chosen_display, &unargued, &departed);
    match released_wait_lines(ctx, &dir, &post_events, filename, question_id, now) {
        Ok(lines) => {
            for line in lines {
                println!("{line}");
            }
        }
        Err(error) => {
            eprintln!("warning: could not report released waits: {error:#}");
        }
    }
    Ok(0)
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum BatchChoice {
    Letter(char),
    ExactOption(String),
    Other(String),
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct BatchEntry {
    pub(super) line_no: usize,
    pub(super) slot: usize,
    pub(super) choice: BatchChoice,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ResolvedChoice {
    Offered(String),
    OffMenu(String),
}

impl ResolvedChoice {
    fn display_text(&self) -> &str {
        match self {
            Self::Offered(option) | Self::OffMenu(option) => option.as_str(),
        }
    }

    fn display_summary(&self) -> String {
        match self {
            Self::Offered(option) => option.clone(),
            Self::OffMenu(text) => format!("(other) {text}"),
        }
    }
}

/// Parse batch answer lines (`<slot><letter>`, `<slot>=<option>`, or
/// `<slot> other <single-line answer>`), ignoring blank lines and `#` comments.
pub(super) fn parse_batch_entries(input: &str) -> Result<Vec<BatchEntry>> {
    let mut entries = Vec::new();
    let mut seen_slots: HashMap<usize, usize> = HashMap::new();
    for (idx, raw_line) in input.lines().enumerate() {
        let line_no = idx + 1;
        if raw_line.contains('\r') {
            bail!("batch line {line_no}: line must not contain bare carriage returns");
        }
        let line = raw_line.trim_start();
        let trimmed = line.trim_end();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let digit_len = trimmed
            .bytes()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        if digit_len == 0 {
            bail!(
                "batch line {line_no}: expected `<slot><letter>`, `<slot>=<option>`, or `<slot> other <text>`, got {trimmed:?}"
            );
        }
        let slot: usize = trimmed[..digit_len].parse().with_context(|| {
            format!(
                "batch line {line_no}: invalid slot number {:?}",
                &trimmed[..digit_len]
            )
        })?;
        if slot == 0 {
            bail!("batch line {line_no}: slot numbers start at 1, got 0");
        }
        let rest = &trimmed[digit_len..];
        let choice = if let Some(option) = line[digit_len..].strip_prefix('=') {
            if option.trim().is_empty() {
                bail!("batch line {line_no}: missing option name after `{slot}=`");
            }
            BatchChoice::ExactOption(option.to_string())
        } else if rest.len() == 1 && rest.as_bytes()[0].is_ascii_alphabetic() {
            BatchChoice::Letter(rest.as_bytes()[0].to_ascii_lowercase() as char)
        } else if rest.starts_with(char::is_whitespace) {
            let after_ws = rest.trim_start();
            if after_ws == "other" {
                bail!("batch line {line_no}: `<slot> other <text>` must say what the answer is");
            } else if let Some(text_raw) = after_ws
                .strip_prefix("other")
                .filter(|tail| tail.starts_with(char::is_whitespace))
            {
                let text = text_raw.trim();
                if text.is_empty() {
                    bail!(
                        "batch line {line_no}: `<slot> other <text>` must say what the answer is"
                    );
                }
                BatchChoice::Other(text.to_string())
            } else {
                bail!(
                    "batch line {line_no}: expected `<slot><letter>`, `<slot>=<option>`, or `<slot> other <text>`, got {trimmed:?}"
                );
            }
        } else {
            bail!(
                "batch line {line_no}: expected `<slot><letter>`, `<slot>=<option>`, or `<slot> other <text>`, got {trimmed:?}"
            );
        };
        if let Some(prev_line) = seen_slots.insert(slot, line_no) {
            bail!(
                "batch line {line_no}: duplicate entry for slot {slot} (already given on line {prev_line})"
            );
        }
        entries.push(BatchEntry {
            line_no,
            slot,
            choice,
        });
    }
    if entries.is_empty() {
        bail!("batch input contains no answers");
    }
    Ok(entries)
}

/// A positional shortcut is ambiguous only when its letter also names a
/// different option. Both renderers and the batch resolver use this test.
pub(super) fn ballot_letter<'a>(
    idx: usize,
    offered: impl ExactSizeIterator<Item = &'a str>,
) -> Option<char> {
    if offered.len() > 26 || idx >= offered.len() {
        return None;
    }
    let letter = b'a' + idx as u8;
    let collides = offered
        .enumerate()
        .any(|(other, name)| other != idx && name.as_bytes().eq_ignore_ascii_case(&[letter]));
    (!collides).then_some(letter as char)
}

pub(super) fn resolve_letter_option(
    slot: usize,
    letter: char,
    offered: &[String],
) -> Result<String> {
    let idx = (letter as u8 - b'a') as usize;
    if ballot_letter(idx, offered.iter().map(String::as_str)).is_some() {
        return Ok(offered[idx].clone());
    }
    if offered.len() > 26 {
        bail!(
            "slot {slot}: letter shorthand `{slot}{letter}` is unavailable for questions with more than 26 options ({}); use `{slot}=<option>` instead",
            offered.len()
        );
    }
    if idx >= offered.len() {
        bail!("slot {slot}: letter `{letter}` is out of range; use `{slot}=<option>` instead");
    }
    bail!("slot {slot}: shorthand `{slot}{letter}` is ambiguous because another option is named `{letter}` ignoring case; use `{slot}=<option>` instead")
}

/// Answer one or more slots of a handle-grouped ballot.
///
/// Validated as a whole before any write, applied in ascending slot order, and
/// safe to re-run: already-settled slots carrying the exact same choice are
/// skipped cleanly, while any conflict or invalid line refuses with zero writes.
pub(super) fn batch_answer(
    ctx: &Ctx,
    handle: &str,
    batch_file: &str,
    body_file: Option<&str>,
) -> Result<i32> {
    let batch_text = read_body_verbatim(batch_file)?;
    let body = match body_file {
        Some(path) => read_body_verbatim(path)?,
        None => String::new(),
    };
    let mut entries = parse_batch_entries(&batch_text)?;
    entries.sort_by_key(|entry| entry.slot);

    let dir = resolve_dir(&ctx.cwd)?;
    let _transition = lock_journal_transition(&dir)?;
    let events = read_events(&dir)?;
    let slots = ballot_slots(&events, handle);
    if slots.is_empty() {
        bail!("no questions recorded under handle {handle:?}");
    }

    let amendments_by_file = Amendments::collect_by_file(&events);
    let unamended = Amendments::default();
    let mut targets: HashMap<String, (PathBuf, String, Vec<String>)> = HashMap::new();

    enum PlannedAction {
        AlreadySettled {
            slot: usize,
            question_id: String,
            choice: ResolvedChoice,
        },
        Apply {
            slot: usize,
            filename: String,
            path: PathBuf,
            topic: String,
            question_id: String,
            placement: Option<String>,
            offered: Vec<String>,
            choice: ResolvedChoice,
        },
    }

    let mut plan = Vec::with_capacity(entries.len());
    for entry in entries {
        let Some(slot_info) = slots.get(entry.slot - 1) else {
            bail!(
                "batch line {}: slot {} does not exist on handle {handle:?} (valid slots: 1..={})",
                entry.line_no,
                entry.slot,
                slots.len()
            );
        };
        if !targets.contains_key(&slot_info.file) {
            let (_hot, path, topic) = open_discussion_for_answer(ctx, &slot_info.file)?;
            let artifact = read_to_string_nofollow(&path)?;
            let (_, unrecorded_answers) =
                unrecorded_question_blocks(&artifact, &events, &slot_info.file);
            targets.insert(slot_info.file.clone(), (path, topic, unrecorded_answers));
        }
        let (path, topic, unrecorded_answers) = &targets[&slot_info.file];
        if unrecorded_answers
            .iter()
            .any(|id| id == &slot_info.question)
        {
            bail!(
                "slot {} ({}) has a visible answer block with no typed event; repair the journal before settling it again",
                entry.slot,
                slot_info.question
            );
        }

        let choice = match entry.choice {
            BatchChoice::Letter(ch) => {
                ResolvedChoice::Offered(resolve_letter_option(entry.slot, ch, &slot_info.options)?)
            }
            BatchChoice::ExactOption(opt) => {
                if !slot_info.options.iter().any(|value| value == &opt) {
                    bail!(
                        "slot {} ({}): {opt:?} is not one of the options offered ({}); use `{} other <answer>` to answer outside them",
                        entry.slot,
                        slot_info.question,
                        slot_info.options.join(", "),
                        entry.slot
                    );
                }
                ResolvedChoice::Offered(opt)
            }
            BatchChoice::Other(text) => ResolvedChoice::OffMenu(text),
        };

        let amendments = amendments_by_file
            .get(&slot_info.file)
            .unwrap_or(&unamended);
        if let Some((existing_option, existing_off_menu, _ts)) =
            amendments.standing_answer(&slot_info.question)
        {
            let matches = match &choice {
                ResolvedChoice::Offered(opt) => !existing_off_menu && existing_option == *opt,
                ResolvedChoice::OffMenu(text) => existing_off_menu && existing_option == *text,
            };
            if matches {
                plan.push(PlannedAction::AlreadySettled {
                    slot: entry.slot,
                    question_id: slot_info.question.clone(),
                    choice,
                });
            } else {
                let existing_display = if existing_off_menu {
                    format!("(other) {existing_option}")
                } else {
                    existing_option
                };
                bail!(
                    "slot {} ({}) is already answered with {existing_display}; cannot change it to {} (retract the existing answer or open a successor question)",
                    entry.slot,
                    slot_info.question,
                    choice.display_summary()
                );
            }
        } else {
            plan.push(PlannedAction::Apply {
                slot: entry.slot,
                filename: slot_info.file.clone(),
                path: path.clone(),
                topic: topic.clone(),
                question_id: slot_info.question.clone(),
                placement: slot_info.placement.clone(),
                offered: slot_info.options.clone(),
                choice,
            });
        }
    }

    enum BatchOutcome {
        AlreadySettled {
            slot: usize,
            question_id: String,
            choice: ResolvedChoice,
        },
        Applied {
            slot: usize,
            filename: String,
            path: PathBuf,
            question_id: String,
            choice: ResolvedChoice,
            unargued: Vec<String>,
            departed: Vec<Suggestion>,
            now: DateTime<Utc>,
        },
    }

    let mut post_events = events;
    let mut landed: Vec<usize> = Vec::new();
    let mut outcomes: Vec<BatchOutcome> = Vec::with_capacity(plan.len());
    let (harness, _) = identity(ctx);
    let attr = attribution(ctx, harness.as_deref());

    let landed_context = |slot: usize, landed: &[usize]| -> String {
        let done: Vec<String> = landed.iter().map(ToString::to_string).collect();
        format!(
            "batch stopped at slot {slot} after landing slot(s) {}; re-run the same batch to apply remaining slots",
            done.join(", ")
        )
    };

    for action in plan {
        match action {
            PlannedAction::AlreadySettled {
                slot,
                question_id,
                choice,
            } => {
                outcomes.push(BatchOutcome::AlreadySettled {
                    slot,
                    question_id,
                    choice,
                });
            }
            PlannedAction::Apply {
                slot,
                filename,
                path,
                topic,
                question_id,
                placement,
                offered,
                choice,
            } => {
                let unargued = unargued_closing_branches(
                    &post_events,
                    &filename,
                    &question_id,
                    placement.as_deref(),
                    &offered,
                );
                let suggestions = suggestions_from(&post_events, &filename, &question_id);
                let chosen_option = match &choice {
                    ResolvedChoice::Offered(option) => Some(option.as_str()),
                    ResolvedChoice::OffMenu(_) => None,
                };
                let departed: Vec<Suggestion> = suggestions
                    .into_iter()
                    .filter(|suggestion| chosen_option != Some(suggestion.option.as_str()))
                    .collect();

                let now = Utc::now();
                let ts = now.to_rfc3339_opts(SecondsFormat::Nanos, true);
                let who = heading_stamp(attr.clone(), &ts);
                let heading = match &choice {
                    ResolvedChoice::Offered(option) => {
                        format!("### Answer {question_id} = {option} ({who})")
                    }
                    ResolvedChoice::OffMenu(text) => {
                        format!("### Answer {question_id} = (none offered) {text} ({who})")
                    }
                };
                let block = block_bytes(&heading, &body);
                let mut event = JournalEvent::base(ctx, now, &topic, "answer");
                event.file = Some(filename.clone());
                event.question_id = Some(question_id.clone());
                event.digest = Some(crate::journal_exchange::body_digest(&block));
                match &choice {
                    ResolvedChoice::Offered(option) => event.option = Some(option.clone()),
                    ResolvedChoice::OffMenu(text) => {
                        event.option = Some(text.clone());
                        event.off_menu = Some(true);
                    }
                }
                let cold = path.parent() != Some(dir.as_path());
                let commit = read_to_string_nofollow(&path).and_then(|artifact| {
                    let basis = crate::journal_exchange::body_digest(&artifact);
                    let mut contents = String::with_capacity(artifact.len() + block.len());
                    contents.push_str(&artifact);
                    contents.push_str(&block);
                    commit_body_and_event_in(
                        ctx,
                        &dir,
                        &filename,
                        Some(basis),
                        contents,
                        &event,
                        &[],
                        cold,
                    )
                });
                if let Err(err) = commit {
                    return if landed.is_empty() {
                        Err(err)
                    } else {
                        Err(err.context(landed_context(slot, &landed)))
                    };
                }
                post_events.push(event);
                landed.push(slot);
                outcomes.push(BatchOutcome::Applied {
                    slot,
                    filename,
                    path,
                    question_id,
                    choice,
                    unargued,
                    departed,
                    now,
                });
            }
        }
    }
    drop(_transition);

    for outcome in outcomes {
        match outcome {
            BatchOutcome::AlreadySettled {
                slot,
                question_id,
                choice,
            } => {
                println!(
                    "slot {slot} ({question_id}): already settled with {}",
                    choice.display_summary()
                );
            }
            BatchOutcome::Applied {
                slot,
                filename,
                path,
                question_id,
                choice,
                unargued,
                departed,
                now,
            } => {
                println!(
                    "slot {slot} ({question_id}): answered with {} ({})",
                    choice.display_summary(),
                    path.display()
                );
                print_answer_advisories(&question_id, choice.display_text(), &unargued, &departed);
                match released_wait_lines(ctx, &dir, &post_events, &filename, &question_id, now) {
                    Ok(lines) => {
                        for line in lines {
                            println!("{line}");
                        }
                    }
                    Err(error) => {
                        eprintln!("warning: could not report released waits: {error:#}");
                    }
                }
            }
        }
    }
    Ok(0)
}

/// Record a suggestion without settling the question.
///
/// A suggestion is input to a decision, not the decision: it never closes a
/// question and never counts toward the stance tally. The event carries the
/// suggesting identity and the reason, and every question view shows it
/// beside the options, so a decider does not have to read every branch to
/// find the standing advice.
pub(super) fn suggest(
    ctx: &Ctx,
    filename: &str,
    question_id: &str,
    option: &str,
    body_file: &str,
) -> Result<i32> {
    open_discussion_for_answer(ctx, filename)?;
    let body = read_body_verbatim(body_file)?;
    let dir = resolve_dir(&ctx.cwd)?;
    let _transition = lock_journal_transition(&dir)?;
    let (dir, path, topic) = open_discussion_for_answer(ctx, filename)?;
    let events = read_events(&dir)?;
    let Some(posed) = events.iter().find(|event| {
        event.known()
            && event.event == "question"
            && event.file.as_deref() == Some(filename)
            && event.question_id.as_deref() == Some(question_id)
    }) else {
        bail!("no question {question_id} on {filename}");
    };
    let offered = posed.options.clone().unwrap_or_default();
    if !offered.iter().any(|value| value == option) {
        bail!(
            "{option:?} is not one of the options {question_id} offered ({}); a \
             suggestion must name one of them",
            offered.join(", ")
        );
    }
    let amendments = Amendments::collect(&events, filename);
    if amendments.answer_stands(question_id) {
        bail!(
            "{question_id} is already answered; a suggestion is input to a decision, \
             not a way to reopen one"
        );
    }
    let now = Utc::now();
    let mut event = JournalEvent::base(ctx, now, &topic, "suggestion");
    event.file = Some(filename.to_string());
    event.question_id = Some(question_id.to_string());
    event.option = Some(option.to_string());
    event.note = Some(body.trim().to_string()).filter(|reason| !reason.is_empty());
    append_event(ctx, &dir, &event)?;
    println!("{}", path.display());
    Ok(0)
}

/// One question's replay state. Branch coverage is not tracked here: whether
/// every option was argued is advice at answer time, not a condition on the
/// answer being real, so the reader must not discard an answer for lacking it.
pub(super) struct QuestionProgress {
    options: Vec<String>,
    /// Options a position has argued under, so a repeated branch position does
    /// not count twice.
    argued: HashSet<String>,
    pub(super) answered: bool,
    /// The identity of the answer that settled the question, while it stands.
    settlement: Option<String>,
}

#[derive(Default)]
pub(super) struct QuestionMachine {
    pub(super) questions: HashMap<(String, String), QuestionProgress>,
}

impl QuestionMachine {
    /// Accept events in journal order while preserving the question state
    /// machine. Structurally valid JSON is still advisory input: a dangling
    /// answer or a mutation after settlement is ignored and reported by
    /// `journal doctor`, never promoted into derived state.
    pub(super) fn accept(&mut self, event: &JournalEvent) -> bool {
        if !event.known() {
            return false;
        }
        match event.event.as_str() {
            "question" => {
                let key = (
                    event.file.clone().expect("known question has a file"),
                    event.question_id.clone().expect("known question has an id"),
                );
                if self.questions.contains_key(&key) {
                    return false;
                }
                self.questions.insert(
                    key,
                    QuestionProgress {
                        options: event.options.clone().expect("known question has options"),
                        argued: HashSet::new(),
                        answered: false,
                        settlement: None,
                    },
                );
                true
            }
            "position" => {
                let (Some(question), Some(option)) =
                    (event.question_id.as_deref(), event.option.as_deref())
                else {
                    return true;
                };
                let key = (
                    event.file.clone().expect("known position has a file"),
                    question.to_string(),
                );
                let Some(progress) = self.questions.get_mut(&key) else {
                    return false;
                };
                if progress.answered || !progress.options.iter().any(|offered| offered == option) {
                    return false;
                }
                progress.argued.insert(option.to_string());
                true
            }
            // A suggestion adds advice to a question that is still open and
            // offered the option. It never moves the question's state, so one
            // after settlement, or naming an option the question never
            // offered, is ignored rather than promoted into a derived view.
            "suggestion" => {
                let (Some(question), Some(option)) =
                    (event.question_id.as_deref(), event.option.as_deref())
                else {
                    return true;
                };
                let key = (
                    event.file.clone().expect("known suggestion has a file"),
                    question.to_string(),
                );
                self.questions.get(&key).is_some_and(|progress| {
                    !progress.answered && progress.options.iter().any(|offered| offered == option)
                })
            }
            "answer" => {
                let key = (
                    event.file.clone().expect("known answer has a file"),
                    event.question_id.clone().expect("known answer has an id"),
                );
                let Some(progress) = self.questions.get_mut(&key) else {
                    return false;
                };
                let option = event.option.as_deref().expect("known answer has an option");
                // An off-menu answer carries the answerer's words rather than
                // a branch, so it is not checked against the options — being
                // outside them is the whole content of the event.
                let off_menu = event.off_menu.unwrap_or(false);
                if progress.answered
                    || (!off_menu && !progress.options.iter().any(|offered| offered == option))
                {
                    return false;
                }
                progress.answered = true;
                progress.settlement = event.settlement_id();
                true
            }
            // A delivery is a fact about a question that exists and is still
            // open. One naming no question resolves to nothing, and one after
            // settlement reports prompting for an answer already given.
            "question-delivered" => {
                let key = (
                    event.file.clone().expect("a known delivery has a file"),
                    event
                        .question_id
                        .clone()
                        .expect("a known delivery has a question id"),
                );
                self.questions
                    .get(&key)
                    .is_some_and(|progress| !progress.answered)
            }
            // A retracted answer leaves its question open, so the branches
            // reopen and one further settlement is in order — the state the
            // question was in before anyone answered it.
            "retraction" => {
                let Some(AmendTarget::Answer(question)) = event.amend_target() else {
                    return true;
                };
                let key = (
                    event.file.clone().expect("a known retraction has a file"),
                    question,
                );
                let Some(progress) = self.questions.get_mut(&key) else {
                    return false;
                };
                // A retraction bound to an earlier settlement withdraws what
                // is no longer the answer, and leaves the standing one alone.
                if event
                    .settlement
                    .as_ref()
                    .is_none_or(|bound| progress.settlement.as_ref() == Some(bound))
                {
                    progress.answered = false;
                    progress.settlement = None;
                }
                true
            }
            _ => true,
        }
    }
}
