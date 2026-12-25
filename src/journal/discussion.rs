use super::*;

/// Derived summary of a discussion. Structural counts (positions, stances) come
/// from the artifact so hand-written positions are included; participation and
/// reply metrics come from the typed `position` events; resolution and the
/// resolver-participation flag come from the consumed event correlated against
/// those position events. Read-only.
pub(super) fn discussion_summary(ctx: &Ctx, filename: &str, json: bool) -> Result<i32> {
    let Some((ts, topic, kind)) = parse_artifact_name(filename) else {
        bail!("{filename:?} is not a journal artifact name (<timestamp>-<topic>-<kind>.md)");
    };
    // The view reads what the write allows: `journal position` accepts any
    // live artifact (only branch positions need a discussion), so the view
    // renders any artifact too. A feature request that collected stances is
    // legible as what it became; question and resolution sections simply
    // stay empty where the write side never created them.
    let body = read_artifact_body(ctx, filename)?;
    let dir = resolve_dir(&ctx.cwd)?;
    let events = read_events(&dir)?;

    let resolved = resolve_artifact_entries(&dir, &events, filename, Some(&body));
    let amendments = resolved.effective_amendments(&events, filename);
    let blocks = resolved.position_blocks(&events, filename);
    let (positions, stances) = stance_tally(&blocks, &amendments);
    let (unrecorded_question_blocks, unrecorded_answer_blocks) =
        unrecorded_question_blocks(&body, &events, filename);

    let indexed_positions = resolved.position_events_indexed();
    let position_events: Vec<&JournalEvent> =
        indexed_positions.iter().map(|(_, event)| *event).collect();
    let participants = discussion_participants(&position_events, &amendments);
    let reply_refs = position_references(&position_events, &amendments)
        .iter()
        .filter(|reference| reference.is_some())
        .count();
    let (rounds, unanswered, _) = discussion_rounds(&position_events, &amendments);
    // The tally reads the file and the graph reads the event log, so they can
    // disagree about how many positions exist. The difference is the honest
    // denominator gap, and reporting it is what keeps `unanswered` from reading
    // as the whole answer when it is only the part with ids.
    // Questions, oldest first. A question is only ever posed once, so the
    // event log order is the order they were asked.
    let delivery_marker = capability(&events, QUESTION_DELIVERY_CAPABILITY);
    let questions: Vec<DiscussionQuestion> = events
        .iter()
        .enumerate()
        .filter(|(_, event)| {
            event.known() && event.event == "question" && event.file.as_deref() == Some(filename)
        })
        .filter_map(|(posed_at, posed)| {
            let id = posed.question_id.clone()?;
            let options = posed.options.clone().unwrap_or_default();
            let answered = amendments
                .settlement(&id)
                .filter(|_| amendments.answer_stands(&id))
                .and_then(|settlement| {
                    Some(DiscussionAnswer {
                        option: amendments
                            .answer_field(&id, "option", settlement.option.as_deref())?
                            .to_string(),
                        actor: amendments
                            .answer_field(&id, "actor", settlement.actor.as_deref())
                            .map(str::to_string),
                        on_behalf_of: settlement.on_behalf_of.clone(),
                    })
                });
            let branches = options
                .iter()
                .map(|option| DiscussionBranch {
                    option: option.clone(),
                    positions: position_events
                        .iter()
                        .filter(|event| {
                            !amendments.position_retracted(event)
                                && event.question_id.as_deref() == Some(id.as_str())
                                && amendments.position_branch(event).as_deref()
                                    == Some(option.as_str())
                        })
                        .count(),
                })
                .collect();
            let argued_before_answered = posed.placement.as_deref() == Some("opening")
                && answered.is_none()
                && positions > 0;
            let deliveries = question_deliveries(&events, filename, &id);
            let suggestions = suggestions_from(&events, filename, &id);
            Some(DiscussionQuestion {
                delivery: delivery_state(
                    delivery_marker.as_ref(),
                    posed_at,
                    deliveries.len(),
                    answered.is_some(),
                ),
                deliveries,
                suggestions,
                id,
                placement: posed.placement.clone().unwrap_or_default(),
                options,
                branches,
                answered,
                argued_before_answered,
            })
        })
        .collect();

    let unplaced = resolved.unplaced_positions();
    let detached = resolved.detached_positions();

    // Resolution: the standing consumed event for this file, if any. The
    // resolver participated when a position event shares its harness-native
    // session.
    let resolution = standing_consumption(&events, filename).map(|event| Resolution {
        outcome: event.outcome.clone().unwrap_or_default(),
        resolver: position_author_label(event, None),
        decision: event.decision.clone(),
        resolver_participated: position_events.iter().any(|position| {
            event.harness().is_some()
                && event.session().is_some()
                && position.harness() == event.harness()
                && position.session() == event.session()
        }),
        decision_basis: derive_consumption_decision_basis_view(&dir, &events, event),
    });

    let (resolution_status, resolution_basis) = artifact_resolution(&events, filename);
    let (last_position_at, has_archived_positions) =
        position_metadata_from_events(&position_events);
    let convergence = derive_convergence_resolved(
        &events,
        filename,
        &resolved,
        &amendments,
        &indexed_positions,
        unplaced,
    );
    let storage = if dir.join(filename).try_exists()? {
        "hot"
    } else {
        "archived"
    };
    let parked = (storage == "hot")
        .then(|| park_info(&events, filename, &kind))
        .flatten();
    let summary = DiscussionSummary {
        cited_by: relations::backlinks(&events, filename, None),
        storage,
        parked,
        resolution_status,
        resolution_basis,
        last_position_at,
        has_archived_positions,
        schema: "journal-discussion/5",
        age_seconds: discussion_age_seconds(Utc::now(), &ts, filename, &events),
        file: filename.to_string(),
        topic,
        positions,
        stances,
        retracted: amendments.retracted,
        participants,
        reply_refs,
        unplaced,
        detached,
        questions,
        unrecorded_question_blocks,
        unrecorded_answer_blocks,
        rounds,
        unanswered,
        convergence,
        resolution,
    };

    if json {
        println!("{}", serde_json::to_string_pretty(&summary)?);
        return Ok(0);
    }

    println!("discussion: {} (topic {})", summary.file, summary.topic);
    if let Some(park) = &summary.parked {
        match park.reason.as_deref() {
            Some(reason) => println!("parked: {reason} ({})", park.park_id),
            None => println!("parked: {} ({})", park.basis, park.park_id),
        }
    }
    if let Some(age) = summary.age_seconds {
        println!("age: {} old", format_age(age));
    }
    println!(
        "positions: {} — for {}, against {}, amend {}, other {}",
        summary.positions,
        summary.stances.in_favor,
        summary.stances.against,
        summary.stances.amend,
        summary.stances.other
    );
    if summary.stances.unstated > 0 {
        let (blocks, verb) = if summary.stances.unstated == 1 {
            ("block", "states")
        } else {
            ("blocks", "state")
        };
        println!(
            "unstated: {} position {blocks} {verb} no stance, so the tally undercounts \
             (`journal position --stance <for|against|amend>` writes the line; a body \
             edited by hand opens with it)",
            summary.stances.unstated,
        );
    }
    if !summary.retracted.is_empty() {
        println!("retracted:");
        for entry in &summary.retracted {
            println!(
                "  {}: {}",
                entry.target,
                entry.note.lines().next().unwrap_or_default()
            );
        }
    }
    let participants = if summary.participants.is_empty() {
        "(none via journal position)".to_string()
    } else {
        summary.participants.join(", ")
    };
    println!(
        "participants: {participants} ({} reply-ref{})",
        summary.reply_refs,
        if summary.reply_refs == 1 { "" } else { "s" }
    );
    for question in &summary.questions {
        let state = match &question.answered {
            Some(answer) => format!("answered {}", answer.option),
            None => "open".to_string(),
        };
        println!(
            "question {} ({}, {state}):",
            question.id, question.placement
        );
        for branch in &question.branches {
            println!(
                "  {}: {} position{}",
                branch.option,
                branch.positions,
                if branch.positions == 1 { "" } else { "s" }
            );
        }
        for suggestion in &question.suggestions {
            println!("  suggested: {} by {}", suggestion.option, suggestion.by);
        }
        if question.argued_before_answered {
            println!(
                "  note: an opening question is meant to settle a premise before anyone \
                 argues, and positions were filed while this one was still open"
            );
        }
    }
    if !summary.unrecorded_question_blocks.is_empty() {
        println!(
            "unrecorded question blocks: {} — visible Markdown has no typed transition; run journal doctor",
            summary.unrecorded_question_blocks.join(", ")
        );
    }
    if !summary.unrecorded_answer_blocks.is_empty() {
        println!(
            "unrecorded answer blocks: {} — visible Markdown has no typed transition; run journal doctor",
            summary.unrecorded_answer_blocks.join(", ")
        );
    }
    println!("rounds (same-depth positions could not have read each other):");
    for round in &summary.rounds {
        println!(
            "  round {}: {} — {}",
            round.depth,
            round
                .positions
                .iter()
                .map(|position| position.id.as_str())
                .collect::<Vec<_>>()
                .join(", "),
            round.participants.join(", ")
        );
    }
    println!(
        "unanswered: {}",
        if summary.unanswered.is_empty() {
            "(none)".to_string()
        } else {
            summary.unanswered.join(", ")
        }
    );
    if summary.unplaced > 0 {
        println!(
            "unplaced: {} position{} in the file that no event carries, so \
             nothing can reference {} and nothing above counts {} as answered",
            summary.unplaced,
            if summary.unplaced == 1 { "" } else { "s" },
            if summary.unplaced == 1 { "it" } else { "them" },
            if summary.unplaced == 1 { "it" } else { "them" },
        );
    }
    if summary.detached > 0 {
        println!(
            "detached: {} recorded position{} with no recognized matching heading id, \
             counted in the rounds above; any unmatched text is reported as unplaced",
            summary.detached,
            if summary.detached == 1 { "" } else { "s" },
        );
    }
    match &summary.convergence.accepted_position {
        Some(accepted) => {
            let short_rev = accepted.revision.get(..19).unwrap_or(&accepted.revision);
            println!(
                "convergence: agreed — {} accepted {} ({short_rev}) in round {} (via {})",
                summary
                    .convergence
                    .accepted_by
                    .as_deref()
                    .unwrap_or("unknown"),
                accepted.id,
                summary.convergence.accepted_round.unwrap_or(0),
                summary
                    .convergence
                    .accepted_in_position
                    .as_deref()
                    .unwrap_or("unknown"),
            );
        }
        None => {
            println!("convergence: open");
        }
    }
    if let Some(next) = &summary.convergence.next_participant {
        println!("next turn: {next}");
    } else if let Some(reason) = summary.convergence.next_participant_uncertainty {
        if summary.convergence.state == "open" && summary.positions > 0 {
            println!("next turn: uncertain ({reason})");
        }
    }
    if summary.convergence.repeated_same_party_turns {
        for run in &summary.convergence.repeated_turns {
            println!(
                "repeated turns: {} posted {} consecutive positions without an intervening reply ({})",
                run.participant,
                run.count,
                run.position_ids.join(", ")
            );
        }
    }
    if !summary.convergence.last_positions.is_empty() {
        println!("last positions:");
        for last in &summary.convergence.last_positions {
            let mut meta = vec![format!("round {}", last.round)];
            if let Some(stance) = &last.stance {
                meta.push(format!("stance {stance}"));
            }
            if let Some(accepts) = &last.accepts {
                meta.push(format!("accepts {accepts}"));
            }
            println!(
                "  {}: {} ({})",
                last.participant,
                last.position_id,
                meta.join(", ")
            );
        }
    }
    for inactive in &summary.convergence.inactive_acceptances {
        println!(
            "inactive acceptance: {} accepted {} (round {}) — {}",
            inactive.position_id, inactive.accepts, inactive.round, inactive.reason
        );
    }
    match &summary.resolution {
        Some(resolution) => {
            println!(
                "resolution: {} by {} — resolver {}",
                resolution.outcome,
                resolution.resolver,
                if resolution.resolver_participated {
                    "also authored a position"
                } else {
                    "did not author a position"
                }
            );
            if let Some(decision) = &resolution.decision {
                println!("decision: {decision}");
            }
            if let Some(basis) = &resolution.decision_basis {
                for line in format_decision_basis_lines(basis) {
                    println!("{line}");
                }
            }
        }
        None => println!("resolution: open"),
    }
    Ok(0)
}

/// The journal house timestamp: RFC 3339 seconds in UTC with a `Z` suffix —
/// the exact spelling `JournalEvent.ts` uses, so an inline prose stamp and an
/// event-log stamp are lexically identical and cross-greppable. Dated inline
/// headings come from here: the tool computes `now`, an agent never authors
/// a clock value it could skip or fabricate.
pub(super) fn stamp() -> Result<i32> {
    println!("{}", Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true));
    Ok(0)
}

/// Question ids posed on this artifact that no `answer` event has settled.
///
/// Only typed questions are visible here. A question written as prose is
/// invisible to every derived view, which is the reason the guide asks for the
/// verb rather than the paragraph.
pub(super) fn unanswered_questions(events: &[JournalEvent], filename: &str) -> Vec<String> {
    let amendments = Amendments::collect(events, filename);
    let answered: HashSet<&str> = events
        .iter()
        .filter(|event| {
            event.known() && event.event == "answer" && event.file.as_deref() == Some(filename)
        })
        .filter_map(|event| event.question_id.as_deref())
        .filter(|question| amendments.answer_stands(question))
        .collect();
    let mut open = events
        .iter()
        .filter(|event| {
            event.known() && event.event == "question" && event.file.as_deref() == Some(filename)
        })
        .filter_map(|event| event.question_id.clone())
        .filter(|id| !answered.contains(id.as_str()))
        .collect::<Vec<_>>();
    open.sort();
    open.dedup();
    open
}
