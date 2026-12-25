use super::*;

/// Claim: a later audit's label shows only a model a write may record.
/// Rejects printing a historical placeholder or the audit's own session id
/// as the model an audit was read under.
#[test]
fn later_read_label_shows_no_defective_model() {
    let later = |model: &str| crate::state::LaterRead {
        event_id: "01EXAMPLE".into(),
        reviewer: "reviewer".into(),
        model: Some(model.into()),
        model_recorded: None,
        session: Some("019a0000-0000-7000-8000-000000000001".into()),
    };
    for defective in ["unknown", "019a0000-0000-7000-8000-000000000001"] {
        let label = later_read_label(&later(defective));
        assert!(label.contains("(model not recorded)"), "{label}");
        assert!(!label.contains(defective), "{label}");
    }
    assert!(later_read_label(&later("gpt-6.1-sol#high")).contains("(gpt-6.1-sol#high)"));
}

#[test]
fn coverage_session_relative_model_is_unrecorded() {
    let coverage: crate::model::DebtCoverage = serde_json::from_value(serde_json::json!({
        "reviewer": "reader", "model": "fixture-recording#high",
        "session": "fixture-recording", "effort": "high"
    }))
    .unwrap();
    assert_eq!(
        debt_coverage_detail(&coverage),
        "reader (model not recorded)"
    );
    assert_eq!(debt_coverage_label(&coverage), "reader");
}

#[test]
fn producer_placeholders_are_unattributed() {
    for model in [
        Some("unknown"),
        Some("m#none"),
        Some("recording-key#low"),
        Some(""),
        None,
    ] {
        let production = DebtProduction {
            planner: None,
            brief_version: None,
            implementer: crate::model::DebtIdentity::new(
                "codex:unknown".into(),
                None,
                Some("codex".into()),
                model.map(str::to_string),
                Some("recording-key".into()),
            ),
            orchestrator: None,
            integrator: None,
            trailer_implementers: None,
            following_brief: false,
        };
        let label = debt_production_label(&production);
        assert_eq!(label, "implemented by codex (model not recorded)");
        let mut absent = production;
        absent.implementer.harness = None;
        assert_eq!(
            debt_production_label(&absent),
            "implemented by model not recorded"
        );
    }
}

#[test]
fn check_explanation_covers_every_blocker_variant_including_five_formerly_omitted() {
    let make_event = |payload: crate::model::Payload| crate::model::Event {
        schema_version: crate::model::SCHEMA_VERSION,
        event_id: crate::ids::new_identifier(),
        repository_id: "repo".to_string(),
        change_id: "chg-check".to_string(),
        created_at: chrono::Utc::now(),
        actor: "Lead <lead@example.com>".to_string(),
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
        payload,
    };
    let opened: crate::model::Payload = serde_json::from_value(serde_json::json!({
        "event_type": "change-opened",
        "slug": "check-me",
        "title": "Check me",
        "profile": "default",
        "target_branch": "master",
        "branch": "arc/check-me",
        "base": "base-0",
    }))
    .unwrap();
    let closed: crate::model::Payload = serde_json::from_value(serde_json::json!({
        "event_type": "change-closed",
        "outcome": "integrated",
        "integrated_commit": "head-1",
    }))
    .unwrap();
    let open_state = crate::state::reduce(&[make_event(opened.clone())]).unwrap();
    let closed_state = crate::state::reduce(&[make_event(opened), make_event(closed)]).unwrap();
    let gates = crate::gates::GatesFile::default();
    let policy = crate::policy::PolicyFile::default();
    let empty_deps = || crate::status::BlockerStatus {
        schema: crate::status::BLOCKER_STATUS_SCHEMA,
        blocked: false,
        blockers_ready: Vec::new(),
    };

    // Closed blocker renders `[ ] change is open` with explanation.
    let closed_report = crate::status::build_as_of(
        &closed_state,
        &gates,
        &policy,
        false,
        empty_deps(),
        Vec::new(),
        chrono::Utc::now(),
        None,
        None,
    )
    .unwrap();
    let closed_out = check_explanation(&closed_state, &closed_report);
    assert!(closed_out.contains("  [ ] change is open"), "{closed_out}");
    assert!(
        closed_out.contains("change is already closed"),
        "{closed_out}"
    );
    assert!(closed_out.contains("Exit code: 6 (closed)"), "{closed_out}");

    // ForkBranch and IntegrationMode blockers render unchecked rows with details.
    let mut fork_report = crate::status::build_as_of(
        &open_state,
        &gates,
        &policy,
        false,
        empty_deps(),
        Vec::new(),
        chrono::Utc::now(),
        None,
        Some("fork-exp".to_string()),
    )
    .unwrap();
    fork_report.select_mode(
        crate::integration::Mode::Authoritative,
        Some("authority held by another replica".to_string()),
    );
    let fork_out = check_explanation(&open_state, &fork_report);
    assert!(
        fork_out.contains("  [ ] integration mode allowed"),
        "{fork_out}"
    );
    assert!(
        fork_out.contains("authority held by another replica"),
        "{fork_out}"
    );
    assert!(
        fork_out.contains("  [ ] not an unintegrated fork branch"),
        "{fork_out}"
    );

    // Every Blocker variant in PRIORITY produces a non-empty checklist label
    // and non-empty explanation detail for the five formerly omitted variants.
    for blocker in crate::blockers::PRIORITY {
        let (label, detail) = check_condition_entry(blocker, &open_state, &fork_report);
        assert!(!label.is_empty(), "{blocker:?} must have a checklist label");
        if matches!(
            blocker,
            Blocker::IntegrationMode
                | Blocker::Closed
                | Blocker::LandingPending
                | Blocker::ForkBranch
                | Blocker::LandsWith
        ) {
            assert!(
                !detail.is_empty(),
                "{blocker:?} must have non-empty check --explain detail"
            );
        }
    }
}
