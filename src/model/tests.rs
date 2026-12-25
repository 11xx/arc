/// A production record kept before the range's trailers were read says
/// nothing of them: it reads as unread and writes back without the key.
#[test]
fn a_production_record_without_trailer_implementers_reads_and_writes_unchanged() {
    let old = serde_json::json!({
        "implementer": {"actor": "lead", "harness": "claude", "model": "opus#high"},
        "following_brief": false
    });
    let production: DebtProduction = serde_json::from_value(old.clone()).unwrap();
    assert_eq!(production.trailer_implementers, None);
    assert_eq!(production.trailer_note(), None);
    let written = serde_json::to_value(&production).unwrap();
    assert!(written.get("trailer_implementers").is_none(), "{written}");
    assert_eq!(written["following_brief"], false);

    let mut read = production.clone();
    read.trailer_implementers = Some(Vec::new());
    assert_eq!(
        read.trailer_note().as_deref(),
        Some("no Implemented-by trailers")
    );
    read.trailer_implementers = Some(vec!["claude:opus#xhigh".into()]);
    assert_eq!(
        read.trailer_note(),
        None,
        "the recorder's own model, at another effort"
    );
    read.trailer_implementers = Some(vec!["claude:opus#xhigh".into(), "codex:sol".into()]);
    assert_eq!(
        read.trailer_note().as_deref(),
        Some("Implemented-by trailers: claude:opus#xhigh, codex:sol")
    );
}

#[test]
fn historical_read_events_accept_legacy_metadata_without_using_it() {
    for kind in ["verdict-recorded", "audit-verdict-recorded"] {
        let mut row = serde_json::json!({
            "schema_version": 7, "event_id": "read", "repository_id": "repo",
            "change_id": "fix", "actor": "reviewer", "created_at": "2026-10-10T00:00:00Z",
            "event_type": kind, "verdict": "approved", "route_version": "2026.10.10",
            "assessment": {"independence": "eligible", "qualifiers": [], "binding": "bound",
                           "clears": true, "route_version": "2026.10.10"}
        });
        if kind == "verdict-recorded" {
            row["patchset_id"] = "ps-01".into();
        } else {
            row["revision"] = "h1".into();
        }
        let event: Event = serde_json::from_str(&row.to_string()).unwrap();
        row.as_object_mut().unwrap().remove("assessment");
        row.as_object_mut().unwrap().remove("route_version");
        assert_eq!(serde_json::to_value(event).unwrap(), row);
    }
}

/// Events recorded before the read fields existed carry neither key, read
/// as the shapes they always meant, and serialize back without them.
#[test]
fn events_without_the_read_fields_read_and_write_unchanged() {
    let debt = serde_json::json!({
        "event_type": "debt-declared", "reason": "owed", "patchset_id": "ps-01",
        "missing": "independent-review", "coverage": []
    });
    let Payload::DebtDeclared { ineligible, .. } =
        serde_json::from_value::<Payload>(debt.clone()).unwrap()
    else {
        panic!("not a debt");
    };
    assert_eq!(ineligible, None);
    let rewritten = serde_json::to_value(serde_json::from_value::<Payload>(debt).unwrap()).unwrap();
    assert!(rewritten.get("ineligible").is_none(), "{rewritten}");

    let audit = serde_json::json!({
        "event_type": "audit-verdict-recorded", "revision": "h1", "verdict": "approved"
    });
    let rewritten =
        serde_json::to_value(serde_json::from_value::<Payload>(audit).unwrap()).unwrap();
    assert!(rewritten.get("assessment").is_none(), "{rewritten}");
}

#[test]
fn every_kind_sits_in_severity_order() {
    let order: Vec<_> = DebtMissing::ALL.iter().map(|kind| kind.as_str()).collect();
    assert_eq!(
        order,
        [
            "nothing-read",
            "merge-resolution-unread",
            "repair-unread",
            "replayed-unread",
            "contributor-only",
            "ineligible-review",
            "independent-review",
            "findings-deferred"
        ]
    );
    assert!(DebtMissing::ALL.windows(2).all(|pair| pair[0] < pair[1]));
    for kind in DebtMissing::ALL {
        let value = serde_json::to_value(kind).unwrap();
        assert_eq!(value, kind.as_str());
    }
}

#[test]
fn coverage_session_relative_model_is_unrecorded() {
    let coverage: crate::model::DebtCoverage = serde_json::from_value(serde_json::json!({
        "reviewer": "reader", "model": "fixture-recording#high",
        "session": "fixture-recording", "effort": "high"
    }))
    .unwrap();
    assert_eq!(
        serde_json::to_value(&coverage).unwrap()["model_recorded"],
        false
    );
    let value = serde_json::to_value(&coverage).unwrap();
    assert_eq!(value["session"], "fixture-recording");
    assert_eq!(
        serde_json::from_value::<super::DebtCoverage>(value).unwrap(),
        coverage
    );
}

#[test]
fn coverage_json_retains_raw_models_and_marks_defects() {
    for model in [Some("unknown"), Some("m#none"), None] {
        let coverage = super::DebtCoverage::new("reader".into(), model.map(str::to_string), None);
        let value = serde_json::to_value(&coverage).unwrap();
        assert_eq!(value["model_recorded"], false);
        assert_eq!(
            value.get("model").and_then(serde_json::Value::as_str),
            model
        );
    }
    let coverage = super::DebtCoverage::new("reader".into(), Some("m#high".into()), None);
    assert!(serde_json::to_value(coverage)
        .unwrap()
        .get("model_recorded")
        .is_none());
}

#[test]
fn producer_json_retains_raw_models_and_marks_defects() {
    for model in [
        Some("unknown"),
        Some("m#none"),
        Some("recording-key#low"),
        Some(""),
        None,
    ] {
        let identity = super::DebtIdentity::new(
            "writer".into(),
            None,
            Some("codex".into()),
            model.map(str::to_string),
            Some("recording-key".into()),
        );
        let value = serde_json::to_value(&identity).unwrap();
        assert_eq!(value["model_recorded"], false);
        assert_eq!(
            value.get("model").and_then(serde_json::Value::as_str),
            model
        );
        let roundtrip: super::DebtIdentity = serde_json::from_value(value).unwrap();
        assert_eq!(roundtrip, identity);
    }
    let identity = super::DebtIdentity::new(
        "writer".into(),
        None,
        Some("codex".into()),
        Some("m#high".into()),
        None,
    );
    assert!(serde_json::to_value(identity)
        .unwrap()
        .get("model_recorded")
        .is_none());
}
use super::*;

#[test]
fn cost_facts_transport_admits_only_fixed_accounting_categories() {
    let facts: CostFacts = serde_json::from_value(serde_json::json!({
        "reader": "reader", "calculation": "calculation", "frontier": 10,
        "selection": "retained-branches",
        "disjoint": {"convention": {"input": "excludes-cache", "output": "includes-reasoning"},
            "cache_write": {"ephemeral_5m": 1, "ephemeral_1h": 0, "ttl_unrecorded": 2}},
        "events": {"counted": 1, "active_branch": 1, "other_branches": 0, "repeats": 0,
            "coverage": {"input": {"measured": 1, "missing": 0, "unpriced": 0}},
            "identity": {"provider_response": 1, "recording_entry": 0, "unidentified": 0,
                "account_namespace": "unestablished"}},
        "residual": {"rules": "tapes-claude-reconciliation/1", "scope_established": false,
            "identity_coverage": "validated-family", "missing": ["recorded-total-membership"],
            "counters": [{"counter": "input", "recorded": 5, "identified": 7, "difference": -2,
                "status": "conflict", "reasons": ["request-conflict"]}],
            "sources": [{"role": "parent", "frontier": 10, "digest": "sha256:00", "complete": true}]},
    }))
    .unwrap();
    assert!(facts.portable());
    let refused = |edit: &dyn Fn(&mut CostFacts)| {
        let mut facts = facts.clone();
        edit(&mut facts);
        !facts.portable()
    };
    assert!(refused(&|f| f.selection = Some("/home/user/branch".into())));
    assert!(refused(&|f| f.liveness = Some("running".into())));
    assert!(refused(
        &|f| f.served_model = Some("/home/user/model".into())
    ));
    assert!(refused(&|f| f.served_model = Some("a#b#c".into())));
    assert!(refused(&|f| f.served_model = Some("home/../model".into())));
    assert!(refused(&|f| f.served_model = Some("~/model".into())));
    assert!(refused(&|f| f.served_model = Some("vendor//model".into())));
    for model in [
        "z-ai/glm-5.3-flash",
        "@or:z-ai:fp8:z-ai/glm-5.3-flash",
        "MiniMax-M2#high",
        "anthropic/claude-haiku-5.5:batch",
    ] {
        assert!(
            !refused(&|f| f.served_model = Some(model.into())),
            "{model}"
        );
    }
    assert!(refused(&|f| f
        .disjoint
        .as_mut()
        .unwrap()
        .convention
        .input = "native".into()));
    assert!(refused(&|f| {
        f.events.as_mut().unwrap().identity.account_namespace = Some("acct-123".into())
    }));
    assert!(refused(&|f| {
        f.events.as_mut().unwrap().coverage.insert(
            "/tmp/x".into(),
            CostEventCoverage {
                measured: 0,
                missing: 0,
                unpriced: 0,
            },
        );
    }));
    let residual = |edit: &dyn Fn(&mut CostResidual)| {
        refused(&|f: &mut CostFacts| edit(f.residual.as_mut().unwrap()))
    };
    assert!(residual(
        &|r| r.counters[0].reasons = vec!["cannot read /home/user/a.jsonl".into()]
    ));
    assert!(residual(&|r| r.counters[0].status = "clamped".into()));
    assert!(residual(&|r| r.missing = vec!["~/.claude".into()]));
    assert!(residual(&|r| r.rules = Some("../rules".into())));
    assert!(residual(
        &|r| r.sources[0].digest = Some("/home/user/a.jsonl".into())
    ));
    assert!(residual(
        &|r| r.unavailable = Some("No such file: /home/user".into())
    ));
    for reason in [
        "reconciliation read failed",
        "reconciliation frontier differs from the measurement",
        RECONCILIATION_SOURCE_MISMATCH,
        "retained reconciliation gap",
    ] {
        assert!(
            !residual(&|r| r.unavailable = Some(reason.into())),
            "portable residual reason rejected: {reason}"
        );
    }
}

/// Claim: an event written before arc stamped invocations loads with no
/// invocation and serializes back to the same bytes its ledger file
/// holds, while a stamped one keeps all three fields. Rejects requiring the
/// fields of old history, or writing them, even as null, on rewrite, which
/// would make a republished event differ from its ledger file.
#[test]
fn events_without_an_invocation_read_and_write_unchanged() {
    let old = br#"{
  "schema_version": 1,
  "event_id": "01J00000000000000000000000",
  "repository_id": "repo",
  "change_id": "change",
  "actor": "tester",
  "created_at": "2026-08-26T00:00:00Z",
  "event_type": "hold-set",
  "reason": "wait"
}"#;
    let event: Event = serde_json::from_slice(old).unwrap();
    assert_eq!(event.invocation_id, None);
    assert_eq!(event.invocation_elapsed_ms, None);
    assert_eq!(event.invocation_gated_ms, None);
    assert_eq!(
        String::from_utf8(serde_json::to_vec_pretty(&event).unwrap()).unwrap(),
        String::from_utf8(old.to_vec()).unwrap()
    );

    let mut stamped = event;
    stamped.stamp_invocation();
    let written = serde_json::to_value(&stamped).unwrap();
    assert_eq!(written["invocation_id"], crate::ids::invocation_id());
    assert!(written["invocation_elapsed_ms"].is_u64(), "{written}");
    assert!(written["invocation_gated_ms"].is_u64(), "{written}");
    let read: Event = serde_json::from_value(written).unwrap();
    assert_eq!(
        read.invocation_id.as_deref(),
        Some(crate::ids::invocation_id())
    );
    assert_eq!(read.invocation_gated_ms, stamped.invocation_gated_ms);
}

#[test]
fn dispositions_without_evidence_event_id_still_deserialize() {
    for event_type in [
        "disposition-recorded",
        "audit-disposition-recorded",
        "post-integration-disposition-recorded",
    ] {
        let event: Event = serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "event_id": "01J00000000000000000000000",
            "repository_id": "repo",
            "change_id": "change",
            "actor": "tester",
            "created_at": "2026-08-26T00:00:00Z",
            "event_type": event_type,
            "finding_id": "f1",
            "status": "resolved",
            "commit": null,
            "evidence": null,
            "supersedes": []
        }))
        .unwrap();
        assert!(matches!(
            event.payload,
            Payload::DispositionRecorded {
                evidence_event_id: None,
                ..
            } | Payload::AuditDispositionRecorded {
                evidence_event_id: None,
                ..
            } | Payload::PostIntegrationDispositionRecorded {
                evidence_event_id: None,
                ..
            }
        ));
    }
}

#[test]
fn gate_budget_authorization_round_trips_and_classifies_store_format() {
    use crate::gate_budget::{
        decide_destination, BudgetAcceptanceBasis, BudgetMode, BudgetModeSource, BudgetSurface,
        DestinationBudgetPolicy, ExecutionOutcome,
    };
    let timing = crate::verification_timing::VerificationTiming {
        run_ms: Some(12_000),
        ..Default::default()
    };
    let mode_sources = vec![BudgetModeSource {
        mode: BudgetMode::Advisory,
        source: ".arc/gates.toml".into(),
    }];
    let decision = decide_destination(
        ExecutionOutcome::completed_pass(),
        &DestinationBudgetPolicy {
            budget_ms: Some(10_000),
            budget_sources: &[],
            mode: BudgetMode::Advisory,
            mode_sources: &mode_sources,
            surface: BudgetSurface::Integration,
            suspension: None,
        },
        &timing,
    );
    let auth = GateBudgetAuthorization::from_decision(&decision);
    assert_eq!(auth.budget_mode, BudgetMode::Advisory);
    assert_eq!(auth.effective_mode, BudgetMode::Advisory);
    assert_eq!(
        auth.budget_acceptance_basis,
        BudgetAcceptanceBasis::AdvisoryOverrun
    );
    assert_eq!(auth.effective_budget_ms, Some(10_000));
    assert_eq!(auth.run_ms, Some(12_000));
    assert_eq!(auth.excess_ms, Some(2_000));
    assert!(auth.uses_budget_mode_format());

    let json = serde_json::to_value(&auth).unwrap();
    let parsed: GateBudgetAuthorization = serde_json::from_value(json.clone()).unwrap();
    assert_eq!(parsed, auth);

    let mut bad = json;
    bad["extra_unknown"] = serde_json::json!(true);
    assert!(serde_json::from_value::<GateBudgetAuthorization>(bad).is_err());

    let legacy_fit = decide_destination(
        ExecutionOutcome::completed_pass(),
        &DestinationBudgetPolicy {
            budget_ms: Some(10_000),
            budget_sources: &[],
            mode: BudgetMode::Legacy,
            mode_sources: &[],
            surface: BudgetSurface::Integration,
            suspension: None,
        },
        &crate::verification_timing::VerificationTiming {
            run_ms: Some(9_000),
            ..Default::default()
        },
    );
    assert!(!GateBudgetAuthorization::from_decision(&legacy_fit).uses_budget_mode_format());
}
