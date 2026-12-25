use super::*;

/// Claim: the heading an authored body opens with is its first
/// non-blank line, whatever whitespace-only lines precede it, and it
/// goes above the scaffold template with nothing derived. Rejects a
/// blank line taken for the heading, which buries the authored one
/// under the template.
#[test]
fn a_heading_after_blank_lines_stays_on_top_of_the_template() {
    let template = "> Conventions.\n\n{{body}}\n\n## Positions\n";
    let body = scaffolded(template, " \n\t\n# Authored\n\nBody\n");
    assert_eq!(
        body,
        "# Authored\n\n> Conventions.\n\nBody\n\n## Positions\n"
    );
    assert!(opens_with_heading(&body));
    assert_eq!(
        scaffolded(template, "Prose first.\n"),
        "> Conventions.\n\nProse first.\n\n## Positions\n"
    );
}

/// An intake name is a short lowercase slug. Rejects a looser check that
/// would admit names `--source intake=` cannot round-trip or that a
/// person would not recognize as the same intake.
#[test]
fn intake_names_are_short_lowercase_slugs() {
    for name in ["tray", "t", "a-1", &"a".repeat(32)] {
        assert!(valid_intake_name(name), "{name}");
    }
    for name in [
        "",
        "Tray",
        "1tray",
        "-tray",
        "tr ay",
        "tr_ay",
        &"a".repeat(33),
    ] {
        assert!(!valid_intake_name(name), "{name}");
    }
}

fn assert_producer_annotation(kind: &str) {
    for model in [
        None,
        Some("unknown"),
        Some(""),
        Some("m#none"),
        Some("fixture-recording#high"),
        Some("m#high"),
    ] {
        let mut value = serde_json::json!({
            "schema": JOURNAL_SCHEMA, "ts": "2026-10-01T12:00:00Z",
            "event": kind, "topic": "fixture", "file": "20261001T120000Z-fixture-discussion.md",
            "harness": "codex", "session": "fixture-recording",
            "actor": "writer", "question_id": "q-fixture", "option": "option"
        });
        if let Some(model) = model {
            value["model"] = model.into();
        }
        let event: JournalEvent = serde_json::from_value(value).unwrap();
        let result = if kind == "suggestion" {
            serde_json::to_value(
                &suggestions_from(
                    &[event],
                    "20261001T120000Z-fixture-discussion.md",
                    "q-fixture",
                )[0],
            )
            .unwrap()
        } else {
            serde_json::to_value(
                verification_stamp(
                    &[event],
                    "20261001T120000Z-fixture-discussion.md",
                    None,
                    None,
                )
                .unwrap(),
            )
            .unwrap()
        };
        assert_eq!(
            result.get("model_recorded"),
            (model != Some("m#high")).then_some(&serde_json::Value::Bool(false)),
            "{kind}: {result}"
        );
        assert_eq!(result["model"].as_str(), model, "{kind}: {result}");
    }
}

#[test]
fn suggestion_json_annotates_missing_models() {
    assert_producer_annotation("suggestion");
}

#[test]
fn stamp_json_annotates_missing_models() {
    assert_producer_annotation("verified");
}

#[test]
fn filed_producer_json_marks_missing_models() {
    for model in [
        Some("unknown"),
        Some("fixture-recording#high"),
        None,
        Some("m#high"),
    ] {
        let row = FiledSession {
            harness: Some("codex".into()),
            session: Some("fixture-recording".into()),
            model: model.map(str::to_string),
            items: vec![],
        };
        let value = serde_json::to_value(row).unwrap();
        assert_eq!(value["model"].as_str(), model);
        assert_eq!(
            value.get("model_recorded"),
            (model != Some("m#high")).then_some(&serde_json::Value::Bool(false))
        );
    }
}

#[test]
fn artifact_producer_json_marks_missing_models() {
    for model in [
        Some("unknown"),
        Some("fixture-recording#high"),
        None,
        Some("m#high"),
    ] {
        let identity = RecordedIdentity {
            actor: Some("writer".into()),
            harness: Some("codex".into()),
            session: Some("fixture-recording".into()),
            model: model.map(str::to_string),
            model_unavailable: None,
            session_resolution: None,
            session_resolution_reason: None,
        };
        let value = serde_json::to_value(identity).unwrap();
        assert_eq!(value["model"].as_str(), model);
        assert_eq!(
            value.get("model_recorded"),
            (model != Some("m#high")).then_some(&serde_json::Value::Bool(false))
        );
    }
}

#[test]
fn a_refusal_names_why_other_journals_were_not_searched() {
    let failure = || anyhow::anyhow!("malformed config.toml").context("cannot read the file");
    let message = write_target_refusal(
        Path::new("/journal"),
        "20260101T000000Z-a-todo.md",
        Err(failure()),
    )
    .to_string();
    assert_eq!(
        message,
        "no such artifact 20260101T000000Z-a-todo.md in /journal; other projects' journals were not searched: cannot read the file: malformed config.toml"
    );
    let file = "20260101T000000Z-a-todo.md";
    let message = artifact_refusal(file, "/journal", Err(failure())).to_string();
    assert!(
        message.ends_with("; other projects' journals were not searched: cannot read the file: malformed config.toml"),
        "{message}"
    );
    // A clean search that finds no holder keeps the qualified-form hint.
    let message = artifact_refusal(file, "/journal", Ok(Vec::new())).to_string();
    assert!(message.contains("is named <journal-dir>::"), "{message}");
}

#[test]
fn auto_log_names_why_it_is_off_when_the_configuration_cannot_be_loaded() {
    assert_eq!(auto_log_enabled(Ok(true)), Ok(true));
    assert_eq!(auto_log_enabled(Ok(false)), Ok(false));
    let failure = anyhow::anyhow!("malformed config.toml").context("cannot read the file");
    assert_eq!(
        auto_log_enabled(Err(failure)),
        Err("warning: journal auto-log is off: cannot load the arc configuration: cannot read the file: malformed config.toml".to_string())
    );
}

#[test]
fn matching_body_retry_confirms_file_and_directory_durability() {
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join(".transitions");
    std::fs::create_dir(&directory).unwrap();
    let path = directory.join("successor.md");
    let body = b"# Prepared successor\nComplete custom body.\n";
    BODY_SYNC_FAILURE.with(|failure| *failure.borrow_mut() = Some(directory.clone()));
    let first = publish_exclusive_body(&path, body);
    assert!(first.is_err());
    assert_eq!(std::fs::read(&path).unwrap(), body);
    for boundary in [&directory, &path] {
        BODY_SYNC_FAILURE.with(|failure| *failure.borrow_mut() = Some(boundary.clone()));
        let retry = publish_exclusive_body(&path, body);
        BODY_SYNC_FAILURE.with(|failure| *failure.borrow_mut() = None);
        assert!(
            retry.is_err(),
            "matching preparation skipped {} sync",
            boundary.display()
        );
    }
    BODY_SYNCS.with(|paths| paths.borrow_mut().clear());
    publish_exclusive_body(&path, body).unwrap();
    BODY_SYNCS.with(|paths| assert_eq!(*paths.borrow(), [path.clone(), directory.clone()]));
    let before = std::fs::read(&path).unwrap();
    assert!(publish_exclusive_body(&path, b"different").is_err());
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn transition_prefix_is_not_publication_evidence() {
    let root = tempfile::tempdir().unwrap();
    let source = "20261004T120000Z-prefix-todo.md";
    let successor = "20261004T120001Z-prefix-handoff.md";
    let event: JournalEvent = serde_json::from_value(serde_json::json!({
        "schema": JOURNAL_SCHEMA, "ts": "2026-10-04T12:00:01Z",
        "harness": "test", "session": "writer", "topic": "prefix",
        "event": "transition", "file": successor, "supersedes": source
    }))
    .unwrap();
    std::fs::write(root.path().join(source), "# Work\n").unwrap();
    std::fs::write(
        root.path().join(successor),
        format!("supersedes: {source}\n\n# Short "),
    )
    .unwrap();
    std::fs::write(
        root.path().join("events.jsonl"),
        format!("{}\n", serde_json::to_string(&event).unwrap()),
    )
    .unwrap();
    assert!(!event.creates_artifact(root.path(), std::slice::from_ref(&event)));
}

#[test]
fn promotion_cleanup_interruptions_keep_recovery_discoverable() {
    for boundary in [
        "source-unlink",
        "source-sync",
        "global-unlink",
        "global-sync",
    ] {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        let global = root.path().join("global");
        let filename = "20261004T120000Z-cleanup-memory.md";
        let successor = "20261004T120001Z-cleanup-memory.md";
        let promoted: JournalEvent = serde_json::from_value(serde_json::json!({
            "schema": JOURNAL_SCHEMA, "ts": "2026-10-04T12:00:01Z",
            "harness": "test", "session": "writer", "topic": "cleanup",
            "event": "note", "file": successor
        }))
        .unwrap();
        let consumed: JournalEvent = serde_json::from_value(serde_json::json!({
            "schema": JOURNAL_SCHEMA, "ts": "2026-10-04T12:00:01Z",
            "harness": "test", "session": "writer", "topic": "cleanup",
            "event": "consumed", "file": filename, "outcome": "superseded"
        }))
        .unwrap();
        let commit = PromotionCommit {
            project: project.clone(),
            filename: filename.to_string(),
            prepared: MemoryPromotion {
                global: global.clone(),
                body: "# Rule\n".to_string(),
                promoted,
                consumed,
            },
            events: String::new(),
            events_basis: String::new(),
        };
        let intent = promotion_intent(&project, filename);
        let pending = exchange_pending_path(&global);
        publish_exchange_file(&intent, b"intent").unwrap();
        publish_exchange_file(&pending, b"pending").unwrap();
        let failure = cleanup_exchange_transaction(&pending, Some(&commit), |step| {
            if step == boundary {
                bail!("injected cleanup interruption at {step}");
            }
            Ok(())
        });
        assert!(failure.is_err(), "{boundary}");
        assert!(
            !intent.exists(),
            "{boundary}: source cleanup must precede global release"
        );
        assert_eq!(
            pending.exists(),
            matches!(boundary, "source-unlink" | "source-sync"),
            "{boundary}"
        );
        cleanup_exchange_transaction(&pending, Some(&commit), |_| Ok(())).unwrap();
        assert!(!intent.exists() && !pending.exists(), "{boundary}");
    }
}

#[test]
fn prepared_successor_verification_covers_the_whole_body() {
    let root = tempfile::tempdir().unwrap();
    let source = "20261004T120000Z-verified-todo.md";
    let successor = "20261004T120001Z-verified-handoff.md";
    let event: JournalEvent = serde_json::from_value(serde_json::json!({
        "schema": JOURNAL_SCHEMA, "ts": "2026-10-04T12:00:01Z",
        "harness": "test", "session": "writer", "topic": "verified",
        "event": "transition", "file": successor, "supersedes": source
    }))
    .unwrap();
    let body = format!("supersedes: {source}\n\n# Handoff\nThe entire body.\n");
    let prepared = transition_body_path(root.path(), successor);
    publish_exclusive_body(&prepared, body.as_bytes()).unwrap();
    let path = root.path().join(successor);
    for length in [0, body.find("# Handoff").unwrap(), body.len() - 1] {
        std::fs::write(&path, &body[..length]).unwrap();
        assert!(!event.creates_artifact(root.path(), std::slice::from_ref(&event)));
        assert!(verify_successor(&path, &body).is_err());
    }
    std::fs::remove_file(&path).unwrap();
    write_successor(&path, &body).unwrap();
    assert!(event.creates_artifact(root.path(), std::slice::from_ref(&event)));
    std::fs::write(
        &path,
        format!("{body}\n### Position\nAdditional evidence.\n"),
    )
    .unwrap();
    verify_successor(&path, &body).unwrap();
    assert!(event.creates_artifact(root.path(), std::slice::from_ref(&event)));
}

#[test]
fn topic_validation() {
    assert!(valid_topic("delegation-blocker-ux"));
    assert!(valid_topic("m5"));
    assert!(valid_topic("plan-01"));
    assert!(!valid_topic(""));
    assert!(!valid_topic("-lead"));
    assert!(!valid_topic("lead-"));
    assert!(!valid_topic("a--b"));
    assert!(!valid_topic("Has-Caps"));
    assert!(!valid_topic("has space"));
    assert!(!valid_topic("has/slash"));
}

#[test]
fn artifact_name_parsing() {
    assert_eq!(
        parse_artifact_name("20260717T062830Z-topic-note.md"),
        Some((
            "20260717T062830Z".to_string(),
            "topic".to_string(),
            "note".to_string()
        ))
    );
    // Legacy stamp without the trailing Z still parses.
    assert_eq!(
        parse_artifact_name("20260717T062830-topic-plan.md"),
        Some((
            "20260717T062830".to_string(),
            "topic".to_string(),
            "plan".to_string()
        ))
    );
    assert_eq!(
        parse_artifact_name("20260717T062830Z-topic-feature-request.md"),
        Some((
            "20260717T062830Z".to_string(),
            "topic".to_string(),
            "feature-request".to_string()
        ))
    );
    assert_eq!(
        parse_artifact_name("20260717T062830Z-topic-with-hyphens-feature-request.md"),
        Some((
            "20260717T062830Z".to_string(),
            "topic-with-hyphens".to_string(),
            "feature-request".to_string()
        ))
    );
    assert_eq!(
        parse_artifact_name("20260717T062830Z-topic-unknown-kind.md"),
        Some((
            "20260717T062830Z".to_string(),
            "topic-unknown".to_string(),
            "kind".to_string()
        ))
    );
    // A numeric suffix disambiguates a name; it is no part of the kind.
    assert_eq!(
        parse_artifact_name("20260717T062830Z-topic-note-2.md"),
        Some((
            "20260717T062830Z".to_string(),
            "topic".to_string(),
            "note".to_string()
        ))
    );
    assert_eq!(
        parse_artifact_name("20260717T062830Z-topic-feature-request-11.md"),
        Some((
            "20260717T062830Z".to_string(),
            "topic".to_string(),
            "feature-request".to_string()
        ))
    );
    // Only over a recognized kind: a kind arc does not know reads as written.
    assert_eq!(
        parse_artifact_name("20260717T062830Z-topic-unknown-3.md"),
        Some((
            "20260717T062830Z".to_string(),
            "topic-unknown".to_string(),
            "3".to_string()
        ))
    );
    assert_eq!(parse_artifact_name("journal.md"), None);
    assert_eq!(parse_artifact_name("no-suffix"), None);
    // Traversal segments, path separators, NULs, qualifiers, and leading dots are rejected.
    for bad in [
        "../20260717T062830Z-topic-note.md",
        "sub/20260717T062830Z-topic-note.md",
        r"sub\20260717T062830Z-topic-note.md",
        "20260717T062830Z-to..pic-note.md",
        "20260717T062830Z-topic\0-note.md",
        "other::20260717T062830Z-topic-note.md",
        ".20260717T062830Z-topic-note.md",
    ] {
        assert_eq!(parse_artifact_name(bad), None, "{bad:?}");
    }
}

#[test]
fn lane_marker_parsing_accepts_contract_shapes_and_rejects_malformed_markers() {
    assert_eq!(
        parse_lane_marker("lane opened [30m] scope=alpha,beta: working"),
        Some(LaneMarker::Opened {
            ttl: 1800,
            scope: vec!["alpha".to_string(), "beta".to_string()],
            status: Some("working".to_string()),
        })
    );
    assert_eq!(
        parse_lane_marker("lane opened"),
        Some(LaneMarker::Opened {
            ttl: DEFAULT_LANE_TTL,
            scope: vec![],
            status: None,
        })
    );
    assert_eq!(
        parse_lane_marker("lane renewed [1h]: still working"),
        Some(LaneMarker::Renewed {
            ttl: Some(3600),
            status: Some("still working".to_string()),
        })
    );
    assert_eq!(
        parse_lane_marker("lane renewed"),
        Some(LaneMarker::Renewed {
            ttl: None,
            status: None,
        })
    );
    assert_eq!(
        parse_lane_marker("lane closed [handoff]: passed on"),
        Some(LaneMarker::Closed {
            outcome: "handoff".to_string(),
            note: Some("passed on".to_string()),
        })
    );
    assert_eq!(
        parse_lane_marker("lane closed [done]"),
        Some(LaneMarker::Closed {
            outcome: "done".to_string(),
            note: None,
        })
    );
    assert_eq!(parse_lane_marker("quoted lane opened [2h]"), None);
    assert_eq!(parse_lane_marker("lane opened [0s]"), None);
    assert_eq!(parse_lane_marker("lane opened [2d]"), None);
    assert_eq!(parse_lane_marker("lane opened scope=Bad_Topic"), None);
}
