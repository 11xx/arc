use super::*;

fn event(kind: &str) -> JournalEvent {
    serde_json::from_value(serde_json::json!({
        "schema": "journal-events/2", "ts": "2026-01-01T00:00:00Z",
        "topic": "work", "actor": "holder", "harness": "test",
        "session": "holder", "event": kind,
        "file": "20260101T000000Z-work-todo.md", "claim_id": "claim-a",
        "ttl_seconds": 60, "scope": [], "stage": "implementing",
        "outcome": if kind == "claim-released" { "paused" } else { "done" }, "checkpoint_id": "cp-a", "digest": format!("sha256:{}", "a".repeat(64))
    })).unwrap()
}

#[test]
fn owned_claim_lifecycle_rejects_missing_and_foreign_identity() {
    for kind in [
        "claim-renewed",
        "claim-stage",
        "checkpoint",
        "claim-released",
    ] {
        for identity in [
            "actor",
            "harness",
            "session",
            "foreign-actor",
            "foreign-harness",
            "foreign-session",
        ] {
            let initial = event("claim-set");
            assert!(initial.known());
            let mut update = event(kind);
            assert!(update.known(), "{kind}");
            update.ts = "2026-01-01T00:00:30Z".into();
            match identity {
                "actor" => update.actor = None,
                "harness" => update.recorded_harness = None,
                "session" => update.recorded_session = None,
                "foreign-actor" => update.actor = Some("other".into()),
                "foreign-harness" => update.recorded_harness = Some("other".into()),
                _ => update.recorded_session = Some("other".into()),
            }
            assert_eq!(
                update.known(),
                identity.starts_with("foreign"),
                "{kind}: {identity}"
            );
            let claims = artifact_claims(&[initial, update], "20260101T000000Z-work-todo.md");
            assert!(claims[0].is_open(), "{kind}: {identity}");
            assert!(claims[0].state.progress.is_none(), "{kind}: {identity}");
            assert!(claims[0].checkpoints.is_empty(), "{kind}: {identity}");
            assert_eq!(
                claims[0].state.last_activity_at.to_rfc3339(),
                "2026-01-01T00:00:00+00:00",
                "{kind}: {identity}"
            );
        }
    }
}

/// Activity is the latest observed, so an older record reaching the log
/// late leaves a claim as recently active as it was.
#[test]
fn a_late_older_record_never_lowers_claim_or_discussion_activity() {
    let file = "20260101T000000Z-work-todo.md";
    for kind in ["claim-renewed", "claim-stage", "checkpoint"] {
        let initial = event("claim-set");
        let mut fresh = event(kind);
        fresh.ts = "2026-01-01T00:00:50Z".into();
        let mut late = event(kind);
        late.ts = "2026-01-01T00:00:20Z".into();
        let claims = artifact_claims(&[initial, fresh, late], file);
        assert_eq!(
            claims[0].state.last_activity_at.to_rfc3339(),
            "2026-01-01T00:00:50+00:00",
            "{kind}"
        );
    }
    let position = |ts: &str| {
        let mut position = event("position");
        position.ts = ts.into();
        position.file = Some("20260101T000000Z-debate-discussion.md".into());
        position
    };
    let events = [
        position("2026-01-01T00:10:00Z"),
        position("2026-01-01T00:02:00Z"),
    ];
    let now = DateTime::parse_from_rfc3339("2026-01-01T00:12:00Z")
        .unwrap()
        .with_timezone(&Utc);
    assert_eq!(
        discussion_age_seconds(
            now,
            "20260101T000000Z",
            "20260101T000000Z-debate-discussion.md",
            &events
        ),
        Some(120)
    );
}

#[test]
fn owned_lane_lifecycle_rejects_missing_and_foreign_identity() {
    for kind in ["lane-renewed", "lane-closed"] {
        for identity in ["harness", "session", "foreign-harness", "foreign-session"] {
            let initial = event("lane-opened");
            assert!(initial.known());
            let mut update = event(kind);
            assert!(update.known(), "{kind}");
            update.ttl_seconds = Some(900);
            match identity {
                "harness" => update.recorded_harness = None,
                "session" => update.recorded_session = None,
                "foreign-harness" => update.recorded_harness = Some("other".into()),
                _ => update.recorded_session = Some("other".into()),
            }
            assert_eq!(
                update.known(),
                identity.starts_with("foreign"),
                "{kind}: {identity}"
            );
            let lanes = lanes_from_journal(&[initial, update], Utc::now());
            assert_eq!(lanes.len(), 1, "{kind}: {identity}");
            assert_eq!(lanes[0].ttl_seconds, 60, "{kind}: {identity}");
        }
    }
}

#[test]
fn foreign_lane_expiry_requires_elapsed_lease() {
    for (seconds, remaining) in [(30, 1), (60, 0)] {
        let opened = event("lane-opened");
        let mut closed = event("lane-closed");
        closed.recorded_session = Some("other".into());
        closed.outcome = Some("expired".into());
        closed.ts = (opened.timestamp().unwrap() + chrono::Duration::seconds(seconds)).to_rfc3339();
        assert_eq!(
            lanes_from_journal(&[opened, closed], Utc::now()).len(),
            remaining
        );
    }
}

#[test]
fn recorded_questions_and_answers_recover_open_fences() {
    let file = "20260101T000000Z-work-discussion.md";
    let question: JournalEvent = serde_json::from_value(serde_json::json!({
        "schema": "journal-events/2", "ts": "2026-01-01T00:00:00Z", "topic": "work",
        "file": file, "event": "question", "question_id": "q-a", "placement": "opening", "options": ["a", "b"]
    })).unwrap();
    let answer: JournalEvent = serde_json::from_value(serde_json::json!({
        "schema": "journal-events/2", "ts": "2026-01-01T00:00:00Z", "topic": "work",
        "file": file, "event": "answer", "question_id": "q-a", "option": "a"
    }))
    .unwrap();
    assert!(question.known() && answer.known());
    for fence in ["```md", "~~~md"] {
        let body = format!("{fence}\n### Question q-example (opening, t)\n   ### Question q-a (opening, t)\nWhich?\n{fence}\n### Answer q-example = a (t)\n   ### Answer q-a = a (t)\nChosen.\n");
        let ids = question_block_ids(&body, &[question.clone(), answer.clone()], file);
        assert_eq!(ids.questions, HashSet::from(["q-a".into()]));
        assert_eq!(ids.answers, HashSet::from(["q-a".into()]));
        let wrong_file = question_block_ids(
            &body,
            &[question.clone(), answer.clone()],
            "20260101T000000Z-other-discussion.md",
        );
        assert!(wrong_file.questions.is_empty() && wrong_file.answers.is_empty());
    }
}

/// Replay and readers agree on which settlement an amendment withdrew,
/// however the amendments reached the log.
#[test]
fn an_amendment_bound_to_an_earlier_settlement_leaves_the_standing_answer() {
    let file = "20260101T000000Z-work-discussion.md";
    let event = |value: serde_json::Value| -> JournalEvent {
        let mut base = serde_json::json!({
            "schema": "journal-events/2", "topic": "work", "file": file,
            "ts": "2026-01-01T00:00:00Z"
        });
        base.as_object_mut()
            .unwrap()
            .extend(value.as_object().unwrap().clone());
        serde_json::from_value(base).unwrap()
    };
    let question = event(serde_json::json!({
        "event": "question", "question_id": "q-a", "placement": "opening",
        "options": ["a", "b"]
    }));
    let first = event(serde_json::json!({
        "event": "answer", "question_id": "q-a", "option": "a", "ts": "2026-01-01T00:01:00Z"
    }));
    let second = event(serde_json::json!({
        "event": "answer", "question_id": "q-a", "option": "b", "ts": "2026-01-01T00:03:00Z"
    }));
    let first_id = first.settlement_id().unwrap();
    let second_id = second.settlement_id().unwrap();
    assert_ne!(first_id, second_id);
    let retraction = |settlement: &str| {
        event(serde_json::json!({
            "event": "retraction", "target": "answer:q-a", "amendment_id": "ret-a",
            "note": "withdrawn", "settlement": settlement, "ts": "2026-01-01T00:02:00Z"
        }))
    };
    let correction = |settlement: &str, value: &str| {
        event(serde_json::json!({
            "event": "correction", "target": "answer:q-a", "amendment_id": "cor-a",
            "field": "option", "value": value, "settlement": settlement
        }))
    };
    // Withdrawn, answered again, then a late record of the first
    // withdrawal and of a correction to the first answer.
    let log = [
        question,
        first.clone(),
        correction(&first_id, "b"),
        retraction(&first_id),
        second.clone(),
        retraction(&first_id),
        correction(&first_id, "a"),
    ];
    let mut machine = QuestionMachine::default();
    assert!(log.iter().all(|event| machine.accept(event)));
    assert!(machine.questions.values().all(|progress| progress.answered));
    let amendments = Amendments::collect(&log, file);
    assert!(amendments.answer_stands("q-a"));
    assert_eq!(
        amendments.answer_field("q-a", "option", Some("b")),
        Some("b")
    );
    let settlement = amendments.settlement("q-a").unwrap();
    assert_eq!(settlement.id, second_id);
    // Withdrawing the standing answer reopens the question.
    let mut reopened = log.to_vec();
    reopened.push(retraction(&second_id));
    let mut machine = QuestionMachine::default();
    assert!(reopened.iter().all(|event| machine.accept(event)));
    assert!(machine
        .questions
        .values()
        .all(|progress| !progress.answered));
    assert!(!Amendments::collect(&reopened, file).answer_stands("q-a"));
}

#[test]
fn question_presence_ignores_quoted_examples() {
    for quote in ["```md\n", "~~~md\n", "    ", "\t"] {
        let body = if quote.ends_with('\n') {
            format!(
                "{quote}### Question q-example (opening, t)\n### Answer q-example = a (t)\n{}\n",
                quote.trim().trim_end_matches("md")
            )
        } else {
            format!(
                "{quote}### Question q-example (opening, t)\n{quote}### Answer q-example = a (t)\n"
            )
        };
        let ids = question_block_ids(&body, &[], "");
        assert!(ids.questions.is_empty(), "{body}");
        assert!(ids.answers.is_empty(), "{body}");
    }
}

#[test]
fn batch_parser_and_letter_disambiguation_rules() {
    let entries = parse_batch_entries("# comment\n\n1A\n2=exact opt\n3 other custom line\n")
        .expect("valid batch");
    assert_eq!(
        entries,
        vec![
            BatchEntry {
                line_no: 3,
                slot: 1,
                choice: BatchChoice::Letter('a'),
            },
            BatchEntry {
                line_no: 4,
                slot: 2,
                choice: BatchChoice::ExactOption("exact opt".to_string()),
            },
            BatchEntry {
                line_no: 5,
                slot: 3,
                choice: BatchChoice::Other("custom line".to_string()),
            },
        ]
    );
    assert!(parse_batch_entries("3 other bad\rline\n").is_err());
    assert!(parse_batch_entries("0a\n").is_err());
    assert!(parse_batch_entries("1=\n").is_err());

    // Single-letter options matching their own positional letter are unambiguous.
    let matching = vec!["a".to_string(), "b".to_string()];
    assert_eq!(resolve_letter_option(1, 'a', &matching).unwrap(), "a");
    assert_eq!(resolve_letter_option(1, 'b', &matching).unwrap(), "b");

    // A letter naming a different option is ambiguous.
    let swapped = vec!["b".to_string(), "a".to_string()];
    let err = resolve_letter_option(1, 'a', &swapped)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("ambiguous") && err.contains("1=<option>"),
        "{err}"
    );

    // Questions with >26 options disable letter shorthand.
    let many: Vec<String> = (1..=27).map(|i| format!("opt-{i}")).collect();
    let err = resolve_letter_option(2, 'a', &many)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("more than 26") && err.contains("2=<option>"),
        "{err}"
    );
}

#[test]
fn questions_from_excludes_consumed_archived_and_relocated_by_default_and_counts_omitted() {
    let dir = tempfile::tempdir().unwrap();
    let open_file = "20260101T000000Z-open-discussion.md";
    let consumed_file = "20260102T000000Z-done-discussion.md";
    let archived_file = "20260103T000000Z-cold-discussion.md";
    let relocated_file = "20260104T000000Z-moved-discussion.md";
    std::fs::write(dir.path().join(open_file), "# Open\n").unwrap();
    std::fs::write(dir.path().join(consumed_file), "# Consumed\n").unwrap();

    let mk = |value: serde_json::Value| -> JournalEvent { serde_json::from_value(value).unwrap() };
    let q = |file: &str, qid: &str, ts: &str| {
        mk(serde_json::json!({
            "schema": "journal-events/2",
            "ts": ts,
            "topic": "t",
            "file": file,
            "event": "question",
            "question_id": qid,
            "placement": "opening",
            "options": ["a", "b"]
        }))
    };
    let events = vec![
        q(open_file, "q-open", "2026-01-01T00:00:00Z"),
        q(consumed_file, "q-consumed", "2026-01-02T00:00:00Z"),
        mk(serde_json::json!({
            "schema": "journal-events/2",
            "ts": "2026-01-02T01:00:00Z",
            "topic": "t",
            "file": consumed_file,
            "event": "consumed",
            "outcome": "done"
        })),
        q(archived_file, "q-archived", "2026-01-03T00:00:00Z"),
        mk(serde_json::json!({
            "schema": "journal-events/2",
            "ts": "2026-01-03T01:00:00Z",
            "topic": "t",
            "file": archived_file,
            "event": "archived"
        })),
        q(relocated_file, "q-relocated", "2026-01-04T00:00:00Z"),
        mk(serde_json::json!({
            "schema": "journal-events/2",
            "ts": "2026-01-04T01:00:00Z",
            "topic": "t",
            "file": relocated_file,
            "event": "relocated",
            "storage_destination": "/tmp/elsewhere",
            "storage_digest": format!("sha256:{}", "a".repeat(64)),
            "note": "moved"
        })),
    ];

    let (default_list, omitted) =
        questions_from_with_closed_count(dir.path(), &events, false, false).unwrap();
    assert_eq!(default_list.len(), 1);
    assert_eq!(default_list[0].question, "q-open");
    assert_eq!(omitted, 3);

    let (with_closed, omitted_all) =
        questions_from_with_closed_count(dir.path(), &events, false, true).unwrap();
    assert_eq!(with_closed.len(), 4);
    assert_eq!(omitted_all, 0);

    let all_for_handle = questions_from(dir.path(), &events, true).unwrap();
    assert_eq!(all_for_handle.len(), 4);
}

#[test]
fn queue_preview_ranking_floats_thread_handoff_then_thread_item_then_cited_then_newest() {
    let entry = |file: &str, kind: &str, age_days: u64| ArtifactEntry {
        file: file.to_string(),
        timestamp: "20260101T000000Z".to_string(),
        filed_at: None,
        timestamp_status: "canonical",
        topic: "t".to_string(),
        kind: Some(kind.to_string()),
        heading: Some(file.to_string()),
        age_seconds: Some(age_days * 86_400),
        lane: None,
        change: None,
        verification: None,
        amendments: None,
        sources: None,
        claims: Vec::new(),
        availability: None,
        claim_history: None,
        storage: "hot".to_string(),
        resolution: None,
        resolution_basis: None,
        last_position_at: None,
        has_archived_positions: None,
        questions: Vec::new(),
        promotions: None,
        promotion_state: None,
        concluded_by: None,
        feedback_key: None,
        route: None,
        parked: None,
        facts: InventoryFacts::default(),
    };

    let open = vec![
        entry("20260105T000000Z-newest-todo.md", "todo", 1),
        entry("20260104T000000Z-cited-plan.md", "plan", 2),
        entry("20260103T000000Z-thread-plan.md", "plan", 3),
        entry("20260102T000000Z-thread-handoff.md", "handoff", 4),
    ];
    let thread_files = BTreeSet::from([
        "20260103T000000Z-thread-plan.md".to_string(),
        "20260102T000000Z-thread-handoff.md".to_string(),
    ]);
    let cited = BTreeSet::from(["20260104T000000Z-cited-plan.md".to_string()]);
    let ranked = rank_queue_preview_entries(&open, Some(&thread_files), &cited);
    let files: Vec<&str> = ranked.iter().map(|e| e.file.as_str()).collect();
    assert_eq!(
        files,
        vec![
            "20260102T000000Z-thread-handoff.md",
            "20260103T000000Z-thread-plan.md",
            "20260104T000000Z-cited-plan.md",
            "20260105T000000Z-newest-todo.md",
        ]
    );
}

#[test]
fn derived_child_changes_markdown_emits_table_for_children_targeting_branch() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    gitio::git(root, &["init", "-b", "arc/integration"]).unwrap();
    gitio::git(root, &["config", "user.name", "Test"]).unwrap();
    gitio::git(root, &["config", "user.email", "t@example.com"]).unwrap();
    std::fs::write(root.join("a.txt"), "base\n").unwrap();
    gitio::git(root, &["add", "a.txt"]).unwrap();
    gitio::git(root, &["commit", "-m", "init"]).unwrap();
    let base = gitio::rev_parse(root, "HEAD").unwrap();

    let child_wt = tmp.path().join("child-wt");
    gitio::git(
        root,
        &[
            "worktree",
            "add",
            "-b",
            "arc/child-1",
            child_wt.to_str().unwrap(),
            "arc/integration",
        ],
    )
    .unwrap();
    std::fs::write(child_wt.join("b.txt"), "child\n").unwrap();
    gitio::git(&child_wt, &["add", "b.txt"]).unwrap();
    gitio::git(&child_wt, &["commit", "-m", "child commit"]).unwrap();

    let opened_payload: crate::model::Payload = serde_json::from_value(serde_json::json!({
        "event_type": "change-opened",
        "slug": "child-1",
        "title": "Child 1",
        "profile": "local",
        "target_branch": "arc/integration",
        "branch": "arc/child-1",
        "base": base,
        "worktree": child_wt.display().to_string(),
    }))
    .unwrap();
    let open_ev = crate::model::Event {
        schema_version: crate::model::SCHEMA_VERSION,
        event_id: "ev-child".into(),
        repository_id: "repo".into(),
        change_id: "chg-child-1".into(),
        created_at: Utc::now(),
        actor: "lead".into(),
        actor_source: Some(crate::model::ActorSource::Flag),
        operator: None,
        on_behalf_of: None,
        harness: None,
        session: None,
        model: None,
        model_provenance: Default::default(),
        session_link: None,
        session_resolution: None,
        session_resolution_reason: None,
        invocation_id: None,
        invocation_elapsed_ms: None,
        invocation_gated_ms: None,
        payload: opened_payload,
    };
    let state = crate::state::reduce(&[open_ev]).unwrap();
    let mut states = BTreeMap::new();
    states.insert(state.change_id.clone(), state);

    let table = derived_child_changes_markdown(root, "arc/integration", &states, Utc::now())
        .expect("child table emitted");
    assert!(table.contains("### Child changes targeting arc/integration"));
    assert!(table.contains("`chg-child-1`"));
    assert!(table.contains("`arc/child-1`"));
    assert!(table.contains("+1/-0"));
    assert!(table.contains("| clean |"));
}
