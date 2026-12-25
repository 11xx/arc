use super::*;
use chrono::{TimeZone, Utc};

#[test]
fn review_projection_preserves_sessions_in_every_coverage_path() {
    let patch = ev(
        "fix",
        serde_json::from_value(serde_json::json!({
            "event_type": "patchset-added", "patchset_id": "ps-01", "base": "b0", "head": "h1"
        }))
        .unwrap(),
    );
    let debt = ev(
        "fix",
        Payload::DebtDeclared {
            reason: "review owed".into(),
            patchset_id: Some("ps-01".into()),
            missing: DebtMissing::IndependentReview,
            coverage: Vec::new(),
            production: Some(test_production()),
            ineligible: None,
            replayed: None,
            extent: None,
        },
    );
    for audit in [false, true] {
        let mut review = if audit {
            ev(
                "fix",
                Payload::AuditVerdictRecorded {
                    basis: Default::default(),
                    tiebreak_reviewer: None,
                    tiebreak_target: None,
                    dispositions: Vec::new(),
                    receipt: None,
                    revision: "h1".into(),
                    verdict: Verdict::Approved,
                    body: None,
                    findings: vec![],
                    held_roles: Vec::new(),
                    extent: None,
                },
            )
        } else {
            verdict("fix", "ps-01", None)
        };
        review.actor = "reader".into();
        review.session = Some("fixture-recording".into());
        review.model = Some("fixture-recording#high".into());
        let integrated = ev(
            "fix",
            Payload::ChangeIntegrated {
                authority_grant_event_id: None,
                provisional_resolutions: Vec::new(),
                integrated_commit: "h1".into(),
                source_patchset_id: "ps-01".into(),
                source_head: "h1".into(),
                target_branch: "master".into(),
                target_before: "b0".into(),
                authorization: None,
                already_contained: false,
                shape: None,
                started_at: None,
                landing: None,
                stage_timings: None,
            },
        );
        let state = reduce(&[
            opened("fix"),
            patch.clone(),
            integrated,
            debt.clone(),
            review,
        ])
        .unwrap();
        if !audit {
            let coverage = state.debt_coverage_for(&state.patchsets[0]);
            assert_eq!(
                serde_json::to_value(&coverage[0]).unwrap()["model_recorded"],
                false
            );
            assert_eq!(
                serde_json::to_value(
                    state
                        .debt_discharge(state.debt.as_ref().unwrap())
                        .unwrap()
                        .1
                )
                .unwrap()["model_recorded"],
                false
            );
        } else {
            assert_eq!(
                serde_json::to_value(
                    state
                        .debt_discharge(state.debt.as_ref().unwrap())
                        .unwrap()
                        .1
                )
                .unwrap()["model_recorded"],
                false
            );
        }
    }
}

/// A declaration written before coverage carried the session: the
/// recording key stands where a model would, and only the verdict it was
/// captured from can say so.
fn legacy_declaration(coverage: serde_json::Value) -> Event {
    let json = serde_json::json!({
        "event_type": "debt-declared",
        "reason": "review owed",
        "patchset_id": "ps-01",
        "missing": "independent-review",
        "coverage": coverage,
    });
    let payload: Payload = serde_json::from_value(json).unwrap();
    ev("fix", payload)
}

fn reviewed(session: &str, model: &str, actor: &str) -> Event {
    let mut review = verdict("fix", "ps-01", None);
    review.actor = actor.into();
    review.session = Some(session.into());
    review.model = Some(model.into());
    review
}

fn declared_coverage(state: &ChangeState) -> Vec<serde_json::Value> {
    state
        .debt
        .as_ref()
        .unwrap()
        .coverage
        .as_ref()
        .unwrap()
        .iter()
        .map(|entry| serde_json::to_value(entry).unwrap())
        .collect()
}

#[test]
fn legacy_coverage_takes_its_session_from_the_verdict_it_was_captured_from() {
    let patch = ev(
        "fix",
        serde_json::from_value(serde_json::json!({
            "event_type": "patchset-added", "patchset_id": "ps-01", "base": "b0", "head": "h1"
        }))
        .unwrap(),
    );
    let events = [
        opened("fix"),
        patch,
        reviewed("recording-key", "recording-key#high", "reader"),
        reviewed("session-b", "gpt-5.6-luna#max", "reader"),
        legacy_declaration(serde_json::json!([
            {"reviewer": "reader", "model": "recording-key#high", "effort": "high"},
            {"reviewer": "reader", "model": "gpt-5.6-luna#max", "effort": "max"},
        ])),
    ];
    let state = reduce(&events).unwrap();
    let coverage = declared_coverage(&state);
    assert_eq!(coverage[0]["session"], "recording-key");
    assert_eq!(coverage[0]["model_recorded"], false, "{coverage:?}");
    assert_eq!(coverage[1]["session"], "session-b");
    assert!(coverage[1].get("model_recorded").is_none(), "{coverage:?}");
}

#[test]
fn legacy_coverage_without_a_determinable_session_stays_as_recorded() {
    let patch = ev(
        "fix",
        serde_json::from_value(serde_json::json!({
            "event_type": "patchset-added", "patchset_id": "ps-01", "base": "b0", "head": "h1"
        }))
        .unwrap(),
    );
    // Two sessions reviewed as one identity, and the declaration kept
    // only one of them, so neither position nor identity settles it.
    let events = [
        opened("fix"),
        patch,
        reviewed("session-a", "gpt-5.6-luna#max", "reader"),
        reviewed("session-b", "gpt-5.6-luna#max", "reader"),
        legacy_declaration(serde_json::json!([
            {"reviewer": "reader", "model": "gpt-5.6-luna#max", "effort": "max"},
        ])),
    ];
    let coverage = declared_coverage(&reduce(&events).unwrap());
    assert!(coverage[0].get("session").is_none(), "{coverage:?}");
}

#[test]
fn the_applicable_history_decides_whether_a_finding_is_released() {
    use DispositionStatus::{AcceptedRisk, Disputed, Obsolete, Resolved, StillOpen};
    let entry = |event_id: &str, status, supersedes: &[&str]| DispositionEntry {
        deferral: None,
        origin_replica_id: "repo".into(),
        gating_eligible: true,
        event_id: event_id.into(),
        status,
        commit: None,
        evidence: None,
        evidence_event_id: None,
        actor: "tester".into(),
        supersedes: supersedes.iter().map(|id| id.to_string()).collect(),
    };
    let finding = |dispositions, after_integration| FindingState {
        tags: Vec::new(),
        forge_sources: Vec::new(),
        id: "f1".into(),
        blocking: false,
        severity: Severity::Minor,
        summary: "a finding".into(),
        body: None,
        patchset_id: None,
        anchor: None,
        origin_event: "e0".into(),
        reported_by: "tester".into(),
        on_behalf_of: None,
        actor_source: None,
        dispositions,
        after_integration,
        replies: Vec::new(),
    };
    let contested = || vec![entry("e1", Resolved, &[]), entry("e2", Obsolete, &[])];
    // (own dispositions, later history, released by its own, released now)
    let cases = [
        (vec![], vec![], false, false),
        (vec![entry("e1", StillOpen, &[])], vec![], false, false),
        (vec![entry("e1", Disputed, &[])], vec![], false, false),
        (contested(), vec![], false, false),
        (vec![entry("e1", AcceptedRisk, &[])], vec![], true, true),
        (
            vec![entry("e1", Resolved, &[]), entry("e2", StillOpen, &["e1"])],
            vec![],
            false,
            false,
        ),
        (vec![], vec![entry("l1", StillOpen, &[])], false, false),
        (
            vec![entry("e1", Disputed, &[])],
            vec![entry("l1", Disputed, &[])],
            false,
            false,
        ),
        (
            vec![],
            vec![entry("l1", Resolved, &[]), entry("l2", Obsolete, &[])],
            false,
            false,
        ),
        (
            vec![entry("e1", StillOpen, &[])],
            vec![entry("l1", Resolved, &[])],
            false,
            true,
        ),
        (contested(), vec![entry("l1", Obsolete, &[])], false, true),
    ];
    for (index, (own, later, released, currently_released)) in cases.into_iter().enumerate() {
        let finding = finding(own, later);
        assert_eq!(finding.released(), released, "case {index}");
        assert_eq!(
            finding.currently_released(),
            currently_released,
            "case {index}"
        );
    }
}

fn ev(change: &str, payload: Payload) -> Event {
    Event {
        schema_version: SCHEMA_VERSION,
        event_id: crate::ids::new_event_id().unwrap(),
        repository_id: "repo".into(),
        change_id: change.into(),
        actor: "tester".into(),
        actor_source: Some(ActorSource::Flag),
        operator: None,
        on_behalf_of: None,
        model: None,
        model_provenance: Default::default(),
        harness: None,
        session: None,
        session_link: None,
        session_resolution: None,
        session_resolution_reason: None,
        invocation_id: None,
        invocation_elapsed_ms: None,
        invocation_gated_ms: None,
        created_at: Utc::now(),
        payload,
    }
}

fn opened(change: &str) -> Event {
    ev(
        change,
        Payload::ChangeOpened {
            milestone_review_rounds: None,
            review_rounds: None,
            review_rounds_unlimited: false,
            final_round_max_lines: None,
            milestone_final_round_max_lines: None,
            dangerous: false,
            slug: "fix".into(),
            title: "Fix".into(),
            profile: "local".into(),
            target_branch: "master".into(),
            branch: "arc/fix".into(),
            base: "b0".into(),
            worktree: None,
            worktree_created: false,
            worktree_owner_token: None,
            blocked_by: Vec::new(),
            tags: Vec::new(),
            journal_ref: None,
            journal_ref_digest: None,
            from_fork: None,
            inherited_brief_scaffold: None,
            inherited_must_read: Vec::new(),
            branch_created: None,
            checkout_host: None,
        },
    )
}

/// Claim: an integration event replays to a guarded closure with its
/// recorded shape, and one recorded before shapes existed derives merge, or
/// already-contained when it says so. Rejects old integration events
/// replaying to another shape or none.
#[test]
fn guarded_integration_shapes_reduce_and_legacy_events_derive_shape() {
    use crate::model::IntegrationShape::{AlreadyContained, FastForward, Merge};
    for (shape, contained, expected) in [
        (Some(FastForward), false, FastForward),
        (Some(Merge), false, Merge),
        (Some(AlreadyContained), true, AlreadyContained),
        (None, false, Merge),
        (None, true, AlreadyContained),
    ] {
        let integrated = ev(
            "fix",
            Payload::ChangeIntegrated {
                authority_grant_event_id: None,
                provisional_resolutions: Vec::new(),
                integrated_commit: "head".into(),
                source_patchset_id: "ps-01".into(),
                source_head: "head".into(),
                target_branch: "master".into(),
                target_before: "base".into(),
                authorization: None,
                already_contained: contained,
                shape,
                started_at: None,
                landing: None,
                stage_timings: None,
            },
        );
        let json = serde_json::to_value(&integrated).unwrap();
        if shape.is_none() {
            assert!(json.get("shape").is_none());
        }
        let parsed = serde_json::from_value(json).unwrap();
        let state = reduce(&[opened("fix"), parsed]).unwrap();
        let closure = state.closure.unwrap();
        assert_eq!(closure.shape, Some(expected));
        assert_eq!(closure.integration, Some(IntegrationKind::Guarded));
        assert_eq!(closure.integrated_commit, closure.source_head);
    }
}

fn post_integration_receipt(integrated_commit: &str) -> Event {
    ev(
        "fix",
        Payload::PostIntegrationVerificationRecorded {
            gate: Some("unit".into()),
            command: "true".into(),
            revision: integrated_commit.into(),
            tree: "t1".into(),
            integrated_commit: integrated_commit.into(),
            result: VerifyResult::Pass,
            timeout_seconds: None,
            hostname: "ci".into(),
            runner: "job".into(),
            environment: None,
            note: None,
        },
    )
}

fn integrated_at(commit: &str) -> Event {
    ev(
        "fix",
        Payload::ChangeIntegrated {
            authority_grant_event_id: None,
            provisional_resolutions: Vec::new(),
            integrated_commit: commit.into(),
            source_patchset_id: "ps-01".into(),
            source_head: commit.into(),
            target_branch: "master".into(),
            target_before: "base".into(),
            authorization: None,
            already_contained: false,
            shape: None,
            started_at: None,
            landing: None,
            stage_timings: None,
        },
    )
}

/// Claim: replay keeps a receipt to the integrated change it verifies.
/// Rejects: an imported receipt recorded before integration, or naming a
/// commit the change did not integrate, reading as verification of what
/// shipped. It is also never gate evidence.
#[test]
fn a_post_integration_receipt_replays_only_against_what_shipped() {
    let state = reduce(&[
        opened("fix"),
        integrated_at("head"),
        post_integration_receipt("head"),
    ])
    .unwrap();
    assert_eq!(state.post_integration_verifications.len(), 1);
    assert!(state.post_integration_verifications[0].after_integration);
    assert!(state.verifications.is_empty());

    let early = reduce(&[opened("fix"), post_integration_receipt("head")]).unwrap_err();
    assert!(
        format!("{early:#}").contains("comes before change fix integrated"),
        "{early:#}"
    );
    let elsewhere = reduce(&[
        opened("fix"),
        integrated_at("head"),
        post_integration_receipt("other"),
    ])
    .unwrap_err();
    assert!(
        format!("{elsewhere:#}").contains("names other, but change fix integrated head"),
        "{elsewhere:#}"
    );
}

fn verdict(change: &str, patchset: &str, relation: Option<VerdictRelation>) -> Event {
    ev(
        change,
        Payload::VerdictRecorded {
            basis: Default::default(),
            tiebreak_reviewer: None,
            tiebreak_target: None,
            dispositions: Vec::new(),
            receipt: None,
            forge_frontier: None,
            forge_sources: Vec::new(),
            patchset_id: patchset.into(),
            verdict: Verdict::Approved,
            authority_observed: None,
            causes: Vec::new(),
            body: None,
            findings: Vec::new(),
            relation,
            provisional: None,
        },
    )
}

/// A corroboration supports the verdict it observed without becoming a
/// second authority — which is what discharging a provisional approval is,
/// and why a bare `supersedes` could not express it.
#[test]
fn a_corroborating_verdict_leaves_the_observed_one_authoritative() {
    let first = verdict("fix", "ps-01", None);
    let first_id = first.event_id.clone();
    let second = verdict(
        "fix",
        "ps-01",
        Some(VerdictRelation::Corroborates {
            observed: vec![first_id.clone()],
        }),
    );
    let state = reduce(&[opened("fix"), first, second]).unwrap();
    assert!(!state.verdict_contested());
    assert_eq!(state.latest_verdict().unwrap().event_id, first_id);
}

#[test]
fn a_superseding_verdict_replaces_the_observed_one() {
    let first = verdict("fix", "ps-01", None);
    let first_id = first.event_id.clone();
    let second = verdict(
        "fix",
        "ps-01",
        Some(VerdictRelation::Supersedes {
            observed: vec![first_id],
        }),
    );
    let second_id = second.event_id.clone();
    let state = reduce(&[opened("fix"), first, second]).unwrap();
    assert!(!state.verdict_contested());
    assert_eq!(state.latest_verdict().unwrap().event_id, second_id);
}

/// Two verdicts replacing the same tip fork the chain, exactly as two
/// dispositions superseding one tip do. Neither wins by arriving later:
/// the change is contested until a verdict supersedes both.
#[test]
fn verdicts_replacing_one_tip_leave_the_change_contested() {
    let first = verdict("fix", "ps-01", None);
    let first_id = first.event_id.clone();
    let fork_a = verdict(
        "fix",
        "ps-01",
        Some(VerdictRelation::Supersedes {
            observed: vec![first_id.clone()],
        }),
    );
    let fork_b = verdict(
        "fix",
        "ps-01",
        Some(VerdictRelation::Supersedes {
            observed: vec![first_id],
        }),
    );
    let (a_id, b_id) = (fork_a.event_id.clone(), fork_b.event_id.clone());
    let state = reduce(&[opened("fix"), first, fork_a, fork_b]).unwrap();
    assert!(state.verdict_contested());
    assert!(state.latest_verdict().is_none());
    let tips: Vec<&str> = state
        .verdict_tips()
        .iter()
        .map(|tip| tip.event_id.as_str())
        .collect();
    assert_eq!(tips.len(), 2);
    assert!(tips.contains(&a_id.as_str()));
    assert!(tips.contains(&b_id.as_str()));
}

/// Same-origin verdicts recorded before relations existed (`schema_version <= 3`)
/// keep sequential latest-wins compatibility on open changes.
#[test]
fn relationless_verdicts_still_resolve_to_the_latest() {
    let mut first = verdict("fix", "ps-01", None);
    first.schema_version = 1;
    let mut second = verdict("fix", "ps-01", None);
    second.schema_version = 1;
    let second_id = second.event_id.clone();
    let state = reduce(&[opened("fix"), first, second]).unwrap();
    assert!(!state.verdict_contested());
    assert_eq!(state.latest_verdict().unwrap().event_id, second_id);
}

/// Independent first verdicts (`Supersedes { observed: [] }`, distinct-origin
/// relationless verdicts, post-relation same-origin relationless verdicts,
/// and relationless verdicts following typed relations) remain competing
/// tips on open changes until explicitly superseded, while closed changes
/// preserve historical relationless projection.
#[test]
fn independent_first_verdicts_and_compatibility_matrix() {
    // C1: Two new first judgments (`Supersedes { observed: [] }`).
    let mut first_a = verdict(
        "fix",
        "ps-01",
        Some(VerdictRelation::Supersedes { observed: vec![] }),
    );
    first_a.repository_id = "replica-a".into();
    let mut first_b = verdict(
        "fix",
        "ps-01",
        Some(VerdictRelation::Supersedes { observed: vec![] }),
    );
    first_b.repository_id = "replica-b".into();
    let (a_id, b_id) = (first_a.event_id.clone(), first_b.event_id.clone());
    let state = reduce(&[opened("fix"), first_a.clone(), first_b.clone()]).unwrap();
    assert!(state.verdict_contested());
    assert!(state.latest_verdict().is_none());
    let tips: Vec<&str> = state
        .verdict_tips()
        .iter()
        .map(|tip| tip.event_id.as_str())
        .collect();
    assert_eq!(tips, vec![a_id.as_str(), b_id.as_str()]);

    // Explicit supersession of both settles the contest.
    let resolution = verdict(
        "fix",
        "ps-01",
        Some(VerdictRelation::Supersedes {
            observed: vec![a_id.clone(), b_id.clone()],
        }),
    );
    let res_id = resolution.event_id.clone();
    let resolved = reduce(&[opened("fix"), first_a, first_b, resolution]).unwrap();
    assert!(!resolved.verdict_contested());
    assert_eq!(resolved.latest_verdict().unwrap().event_id, res_id);

    // C3: Distinct-origin relationless verdicts stay competing tips at any schema_version.
    for sv in [1u32, 3, 7] {
        let mut v1 = verdict("fix", "ps-01", None);
        v1.repository_id = "replica-a".into();
        v1.schema_version = sv;
        let mut v2 = verdict("fix", "ps-01", None);
        v2.repository_id = "replica-b".into();
        v2.schema_version = sv;
        let state = reduce(&[opened("fix"), v1, v2]).unwrap();
        assert!(state.verdict_contested(), "sv={sv}");
        assert_eq!(state.verdict_tips().len(), 2, "sv={sv}");
    }

    // C4: Distinct-origin relationless verdict does not reset a typed chain.
    let mut root_a = verdict(
        "fix",
        "ps-01",
        Some(VerdictRelation::Supersedes { observed: vec![] }),
    );
    root_a.repository_id = "replica-a".into();
    let mut sup_a = verdict(
        "fix",
        "ps-01",
        Some(VerdictRelation::Supersedes {
            observed: vec![root_a.event_id.clone()],
        }),
    );
    sup_a.repository_id = "replica-a".into();
    let mut bare_b = verdict("fix", "ps-01", None);
    bare_b.repository_id = "replica-b".into();
    bare_b.schema_version = 1;
    let state = reduce(&[opened("fix"), root_a, sup_a, bare_b]).unwrap();
    assert!(state.verdict_contested());
    assert_eq!(state.verdict_tips().len(), 2);

    // C5: Same-origin typed verdict followed by a relationless verdict stays contested.
    let mut typed = verdict(
        "fix",
        "ps-01",
        Some(VerdictRelation::Supersedes { observed: vec![] }),
    );
    typed.schema_version = 3;
    let mut later_bare = verdict("fix", "ps-01", None);
    later_bare.schema_version = 3;
    let state = reduce(&[opened("fix"), typed, later_bare]).unwrap();
    assert!(state.verdict_contested());
    assert_eq!(state.verdict_tips().len(), 2);

    // C7: Same-origin relationless verdicts at schema_version >= 4 stay contested.
    let mut modern_a = verdict("fix", "ps-01", None);
    modern_a.schema_version = 4;
    let mut modern_b = verdict("fix", "ps-01", None);
    modern_b.schema_version = 7;
    let state = reduce(&[opened("fix"), modern_a, modern_b]).unwrap();
    assert!(state.verdict_contested());
    assert_eq!(state.verdict_tips().len(), 2);

    // C8: Closed changes preserve historical pre-A2 relationless fallback.
    let mut hist_a = verdict("fix", "ps-01", None);
    hist_a.repository_id = "replica-a".into();
    hist_a.schema_version = 7;
    let mut hist_b = verdict("fix", "ps-01", None);
    hist_b.repository_id = "replica-b".into();
    hist_b.schema_version = 7;
    let hist_b_id = hist_b.event_id.clone();
    let closed = ev(
        "fix",
        serde_json::from_value(serde_json::json!({
            "event_type": "change-integrated",
            "source_patchset_id": "ps-01", "source_head": "h1", "integrated_commit": "h1",
            "target_branch": "master", "target_before": "b0",
            "authorization": {
                "verdict_event_id": hist_b_id,
                "gate_evidence": {}, "prerequisites": [], "blocking_findings": [],
                "holds": [], "gates": {},
                "policy": {
                    "forbid_self_approval": true, "require_declared_actor": false,
                    "provenance_git_identity": "per-actor"
                }
            }
        }))
        .unwrap(),
    );
    let state = reduce(&[opened("fix"), hist_a, hist_b, closed]).unwrap();
    assert!(state.is_closed());
    assert!(!state.verdict_contested());
    assert_eq!(state.latest_verdict().unwrap().event_id, hist_b_id);
}

#[test]
fn local_corroboration_of_trusted_foreign_verdict_preserves_foreign_tip() {
    use crate::import_authorization::{canonical_event_digest, EventAuthorization, Role};

    let mut foreign = verdict(
        "fix",
        "ps-01",
        Some(VerdictRelation::Supersedes { observed: vec![] }),
    );
    foreign.repository_id = "foreign".into();
    let foreign_id = foreign.event_id.clone();
    let mut local_corr = verdict(
        "fix",
        "ps-01",
        Some(VerdictRelation::Corroborates {
            observed: vec![foreign_id.clone()],
        }),
    );
    local_corr.repository_id = "local".into();

    let events = vec![opened("fix"), foreign.clone(), local_corr];
    let mut state = reduce(&events).unwrap();
    let mut scope = debt_test_scope("local");
    scope.trusted_review_replicas.push("foreign".into());
    scope.imported_event_ids.insert(foreign_id.clone());
    let event_sha256 = canonical_event_digest(&serde_json::to_value(&foreign).unwrap()).unwrap();
    scope.bound_events.insert(
        foreign_id.clone(),
        ("fix".into(), "foreign".into(), event_sha256.clone()),
    );
    scope.admissions.insert(
        foreign_id.clone(),
        EventAuthorization {
            event_id: foreign_id.clone(),
            scope: "fix".into(),
            origin_replica_id: "foreign".into(),
            event_sha256,
            authorized_roles: vec![Role::ReviewAuthority],
        },
    );
    state.apply_privilege_scope(std::sync::Arc::new(scope), &events);

    assert!(!state.verdict_contested());
    assert_eq!(state.eligible_verdict_tips().len(), 1);
    assert_eq!(state.latest_verdict().unwrap().event_id, foreign_id);
}

#[test]
fn a_changelog_entry_records_the_entry_it_replaced() {
    let first = ev(
        "fix",
        Payload::ChangelogRecorded {
            category: "added".into(),
            body: "first".into(),
            supersedes: None,
            no_entry_reason: None,
        },
    );
    let first_id = first.event_id.clone();
    let second = ev(
        "fix",
        Payload::ChangelogRecorded {
            category: "added".into(),
            body: "second".into(),
            supersedes: Some(first_id.clone()),
            no_entry_reason: None,
        },
    );
    let state = reduce(&[opened("fix"), first, second]).unwrap();
    let entry = state.changelog.unwrap();
    assert_eq!(entry.body, "second");
    assert_eq!(entry.supersedes.as_deref(), Some(first_id.as_str()));
}

/// A verdict and a changelog entry recorded before either edge existed
/// must deserialize and replay unchanged.
#[test]
fn events_without_the_supersession_edges_replay_unchanged() {
    let verdict_event: Event = serde_json::from_value(serde_json::json!({
        "schema_version": 1,
        "event_id": "event-verdict-old",
        "repository_id": "repo",
        "change_id": "fix",
        "actor": "tester",
        "created_at": "2026-07-16T00:00:00Z",
        "event_type": "verdict-recorded",
        "patchset_id": "ps-01",
        "verdict": "approved"
    }))
    .unwrap();
    let changelog_event: Event = serde_json::from_value(serde_json::json!({
        "schema_version": 1,
        "event_id": "event-changelog-old",
        "repository_id": "repo",
        "change_id": "fix",
        "actor": "tester",
        "created_at": "2026-07-16T00:00:00Z",
        "event_type": "changelog-recorded",
        "category": "added",
        "body": "old"
    }))
    .unwrap();
    let state = reduce(&[opened("fix"), verdict_event, changelog_event]).unwrap();
    assert_eq!(
        state.latest_verdict().unwrap().event_id,
        "event-verdict-old"
    );
    assert!(state.latest_verdict().unwrap().relation.is_none());
    let entry = state.changelog.unwrap();
    assert_eq!(entry.body, "old");
    assert!(entry.supersedes.is_none());
}

/// Claim: a schema-1 change-opened event carrying no blockers or tags
/// replays with both empty. Rejects an old opening that no longer reduces.
#[test]
fn old_opening_events_default_new_metadata() {
    let event: Event = serde_json::from_value(serde_json::json!({
        "schema_version": 1,
        "event_id": "event-old",
        "repository_id": "repo",
        "change_id": "fix-old",
        "actor": "tester",
        "created_at": "2026-07-16T00:00:00Z",
        "event_type": "change-opened",
        "slug": "fix",
        "title": "Fix",
        "profile": "local",
        "target_branch": "master",
        "branch": "arc/fix",
        "base": "base"
    }))
    .unwrap();
    let state = reduce(&[event]).unwrap();
    assert!(state.blocked_by.is_empty());
    assert!(state.tags.is_empty());
}

#[test]
fn contested_dispositions_block() {
    let change = "fix-abc123";
    let mut events = vec![opened(change)];
    events.push(ev(
        change,
        Payload::FindingAdded {
            tags: Vec::new(),
            forge_sources: Vec::new(),
            finding_id: "f1".into(),
            blocking: true,
            severity: Severity::Major,
            summary: "bad".into(),
            body: None,
            patchset_id: None,
            anchor: None,
        },
    ));
    // Two dispositions forked from the empty tip set: contested.
    events.push(ev(
        change,
        Payload::DispositionRecorded {
            deferral: None,
            finding_id: "f1".into(),
            status: DispositionStatus::Resolved,
            commit: None,
            evidence: None,
            evidence_event_id: None,
            supersedes: vec![],
        },
    ));
    events.push(ev(
        change,
        Payload::DispositionRecorded {
            deferral: None,
            finding_id: "f1".into(),
            status: DispositionStatus::StillOpen,
            commit: None,
            evidence: None,
            evidence_event_id: None,
            supersedes: vec![],
        },
    ));
    let state = reduce(&events).unwrap();
    let f = &state.findings["f1"];
    assert!(f.contested());
    assert!(f.blocks_integration());

    // A later disposition superseding both tips settles it.
    let tips: Vec<String> = f.tips().iter().map(|t| t.event_id.clone()).collect();
    let mut events2 = events.clone();
    events2.push(ev(
        change,
        Payload::DispositionRecorded {
            deferral: None,
            finding_id: "f1".into(),
            status: DispositionStatus::Resolved,
            commit: Some("c9".into()),
            evidence: None,
            evidence_event_id: None,
            supersedes: tips,
        },
    ));
    let state2 = reduce(&events2).unwrap();
    let f2 = &state2.findings["f1"];
    assert!(!f2.contested());
    assert!(!f2.blocks_integration());
}

/// Two collaborators hold independently: releasing one leaves the other
/// in place, and only a release that names no hold — which is how every
/// event written before holds had identity looks — clears everything.
#[test]
fn holds_are_independent_and_a_legacy_release_still_clears_all() {
    let change = "fix-abc123";
    let mut events = vec![opened(change)];
    events.push(ev(
        change,
        Payload::HoldSet {
            reason: "reviewer waiting on the user".into(),
        },
    ));
    events.push(ev(
        change,
        Payload::HoldSet {
            reason: "release manager waiting on a dependency".into(),
        },
    ));
    let state = reduce(&events).unwrap();
    assert_eq!(state.holds.len(), 2);
    // The identity is the setting event's own ID, not a key the reducer
    // invented: that is what makes it nameable from outside the reducer.
    let first = events[1].event_id.clone();
    let second = events[2].event_id.clone();
    assert!(state.holds.contains_key(&first));
    assert!(state.holds.contains_key(&second));

    events.push(ev(
        change,
        Payload::HoldReleased {
            hold_event_id: Some(first.clone()),
            reason: None,
        },
    ));
    let state = reduce(&events).unwrap();
    assert_eq!(state.holds.len(), 1);
    assert!(!state.holds.contains_key(&first));
    assert!(state.holds.contains_key(&second));

    // Releasing the same hold twice — two collaborators reaching the same
    // conclusion — reduces, and leaves the other hold alone.
    let mut again = events.clone();
    again.push(ev(
        change,
        Payload::HoldReleased {
            hold_event_id: Some(first.clone()),
            reason: None,
        },
    ));
    let state = reduce(&again).unwrap();
    assert_eq!(state.holds.len(), 1);
    assert!(state.holds.contains_key(&second));

    events.push(ev(
        change,
        Payload::HoldReleased {
            hold_event_id: None,
            reason: None,
        },
    ));
    assert!(reduce(&events).unwrap().holds.is_empty());
}

/// Claim: a recorded reuse of passing evidence from a dirty, moved tree
/// still replays to a complete run, by revision or by tree, while a reuse
/// whose tree, gate or result disagrees with its evidence fails replay.
/// Rejects history that no longer replays, and a reuse standing in for
/// evidence it does not match.
#[test]
fn legacy_reuse_of_non_green_passing_evidence_still_replays() {
    let change = "legacy-reuse";
    let mut events = vec![opened(change)];
    let run = ev(
        change,
        Payload::VerificationRunStarted {
            profile: None,
            event: crate::model::GateEvent::Integration,
            revision: "head".into(),
            mode: VerificationRunMode::Sequential,
            skip_green: true,
            gates: vec![VerificationRunGate {
                name: "unit".into(),
                command: "true".into(),
                timeout_seconds: None,
            }],
        },
    );
    let run_id = run.event_id.clone();
    events.push(run);
    let evidence = ev(
        change,
        Payload::VerificationRecorded {
            declaration: None,
            timeout_seconds: None,
            tree: None,
            against_target: None,
            target_revision: None,
            landing: None,
            gate: Some("unit".into()),
            command: "true".into(),
            revision: "head".into(),
            result: VerifyResult::Pass,
            exit_code: Some(0),
            duration_ms: Some(1),
            timing: Default::default(),
            output_tail: None,
            output_artifact: None,
            timed_out: false,
            hostname: "test".into(),
            attested: false,
            run_id: Some(run_id),
            probe: None,
            runner: None,
            environment: None,
            note: None,
            falsification: None,
            falsification_inferred: None,
            tested_tree: Some("dirty-tree".into()),
            worktree_dirty: Some(true),
            worktree_dirty_tracked: None,
            worktree_dirty_untracked: None,
            tree_moved: true,
        },
    );
    let evidence_event_id = evidence.event_id.clone();
    events.push(evidence);
    let reuse_run = ev(
        change,
        Payload::VerificationRunStarted {
            profile: None,
            event: crate::model::GateEvent::Integration,
            revision: "head".into(),
            mode: VerificationRunMode::Sequential,
            skip_green: true,
            gates: vec![VerificationRunGate {
                name: "unit".into(),
                command: "true".into(),
                timeout_seconds: None,
            }],
        },
    );
    let reuse_run_id = reuse_run.event_id.clone();
    events.push(reuse_run);
    events.push(ev(
        change,
        Payload::VerificationReused {
            delta: None,
            run_id: reuse_run_id,
            gate: "unit".into(),
            revision: "head".into(),
            tree: None,
            evidence_event_id,
        },
    ));

    let state = reduce(&events).unwrap();
    assert!(state.verification_runs.last().unwrap().complete);

    let mut tree_keyed = events.clone();
    if let Payload::VerificationRecorded {
        tree, tested_tree, ..
    } = &mut tree_keyed[2].payload
    {
        *tree = Some("content".into());
        *tested_tree = Some("dirty-content".into());
    }
    if let Payload::VerificationRunStarted { revision, .. } = &mut tree_keyed[3].payload {
        *revision = "merge".into();
    }
    if let Payload::VerificationReused { revision, tree, .. } = &mut tree_keyed[4].payload {
        *revision = "merge".into();
        *tree = Some("content".into());
    }
    assert!(
        reduce(&tree_keyed)
            .unwrap()
            .verification_runs
            .last()
            .unwrap()
            .complete
    );
    for mismatch in ["tree", "gate", "result"] {
        let mut invalid = tree_keyed.clone();
        match mismatch {
            "tree" => {
                if let Payload::VerificationReused { tree, .. } = &mut invalid[4].payload {
                    *tree = Some("other".into());
                }
            }
            "gate" => {
                if let Payload::VerificationReused { gate, .. } = &mut invalid[4].payload {
                    *gate = "other".into();
                }
            }
            "result" => {
                if let Payload::VerificationRecorded { result, .. } = &mut invalid[2].payload {
                    *result = VerifyResult::Fail;
                }
            }
            _ => unreachable!(),
        }
        let error = reduce(&invalid).unwrap_err().to_string();
        assert!(
            error.contains("does not match passing"),
            "{mismatch}: {error}"
        );
    }
    if let Payload::VerificationRecorded {
        tree, tested_tree, ..
    } = &mut tree_keyed[2].payload
    {
        *tree = None;
        *tested_tree = Some("content".into());
    }
    assert!(reduce(&tree_keyed).is_ok());
}

#[test]
fn claim_timing_distinguishes_stale_expired_and_unbudgeted_stages() {
    let claimed_at = Utc.with_ymd_and_hms(2026, 7, 17, 12, 0, 0).unwrap();
    let budgets = [
        (StageBudget::Launch, 60),
        (StageBudget::Started, 300),
        (StageBudget::SpecRead, 120),
        (StageBudget::Implementing, 1_800),
        (StageBudget::Verifying, 900),
    ]
    .into_iter()
    .collect();
    let mut claim = ClaimState {
        claim_id: "claim-1".into(),
        owner: ClaimIdentity {
            actor: "executor".into(),
            harness: "codex".into(),
            session: "session".into(),
        },
        ttl_seconds: 7_200,
        stage_budgets: budgets,
        claimed_at,
        last_activity_at: claimed_at,
        progress: None,
        displaced: None,
    };

    let launch = claim_timing_at(&claim, claimed_at + TimeDelta::seconds(61));
    assert!(launch.active);
    assert!(launch.stale);
    assert_eq!(launch.stage, "launch");
    assert_eq!(launch.age_seconds, 61);
    assert_eq!(launch.budget_seconds, Some(60));

    claim.progress = Some(StageProgress {
        stage: ClaimStage::Implementing,
        note: None,
        blocker: None,
        changed_at: claimed_at + TimeDelta::seconds(10),
    });
    claim.last_activity_at = claimed_at + TimeDelta::seconds(1_000);
    let implementing = claim_timing_at(&claim, claimed_at + TimeDelta::seconds(1_811));
    assert!(implementing.active);
    assert!(implementing.stale);
    assert_eq!(implementing.age_seconds, 1_801);

    claim.progress = Some(StageProgress {
        stage: ClaimStage::BlockedOn,
        note: Some("waiting".into()),
        blocker: None,
        changed_at: claimed_at,
    });
    let blocked = claim_timing_at(&claim, claimed_at + TimeDelta::seconds(5_000));
    assert!(blocked.active);
    assert!(!blocked.stale);
    assert_eq!(blocked.budget_seconds, None);

    let expired = claim_timing_at(&claim, claimed_at + TimeDelta::seconds(8_201));
    assert!(expired.expired);
    assert!(!expired.active);
    assert!(!expired.stale);
}

/// The events of a change holding one patchset, with `debt` declared on
/// it, integrated or left open, and `reviews` recorded after.
fn change_with_debt(debt: Event, integrated: bool, reviews: Vec<Event>) -> ChangeState {
    let patch = ev(
        "fix",
        serde_json::from_value(serde_json::json!({
            "event_type": "patchset-added", "patchset_id": "ps-01", "base": "b0", "head": "h1"
        }))
        .unwrap(),
    );
    let mut events = vec![opened("fix"), patch, debt];
    if integrated {
        events.push(ev(
            "fix",
            Payload::ChangeIntegrated {
                authority_grant_event_id: None,
                provisional_resolutions: Vec::new(),
                integrated_commit: "h1".into(),
                source_patchset_id: "ps-01".into(),
                source_head: "h1".into(),
                target_branch: "master".into(),
                target_before: "b0".into(),
                authorization: None,
                already_contained: false,
                shape: None,
                started_at: None,
                landing: None,
                stage_timings: None,
            },
        ));
    }
    events.extend(reviews);
    reduce(&events).unwrap()
}

fn independent_audit() -> Event {
    let mut audit = ev(
        "fix",
        Payload::AuditVerdictRecorded {
            basis: Default::default(),
            tiebreak_reviewer: None,
            tiebreak_target: None,
            dispositions: Vec::new(),
            receipt: None,
            revision: "h1".into(),
            verdict: Verdict::Approved,
            body: None,
            findings: vec![],
            held_roles: Vec::new(),
            extent: None,
        },
    );
    audit.actor = "reader".into();
    audit
}

fn test_production() -> DebtProduction {
    DebtProduction {
        planner: None,
        brief_version: None,
        implementer: DebtIdentity::new(
            "author".into(),
            None,
            Some("fixture".into()),
            Some("author#high".into()),
            None,
        ),
        orchestrator: None,
        integrator: None,
        trailer_implementers: Some(Vec::new()),
        following_brief: false,
    }
}

fn versioned_debt() -> Event {
    ev(
        "fix",
        Payload::DebtDeclared {
            reason: "review owed".into(),
            patchset_id: Some("ps-01".into()),
            missing: DebtMissing::IndependentReview,
            coverage: Vec::new(),
            production: Some(test_production()),
            ineligible: None,
            replayed: None,
            extent: None,
        },
    )
}

fn legacy_debt() -> Event {
    ev(
        "fix",
        Payload::AuditDebtDeclared {
            reason: "review owed".into(),
            patchset_id: Some("ps-01".into()),
        },
    )
}

fn standing_of(state: &ChangeState) -> Option<DebtStanding> {
    state.debt_standing()
}

fn stale_debt_history(configure_approval: impl FnOnce(&mut Event)) -> Vec<Event> {
    let patch = |id, head| {
        ev(
            "fix",
            serde_json::from_value(serde_json::json!({
                "event_type": "patchset-added", "patchset_id": id, "base": "b0", "head": head
            }))
            .unwrap(),
        )
    };
    let open = opened("fix");
    let first = patch("ps-01", "h1");
    let mut debt = versioned_debt();
    if let Payload::DebtDeclared { extent, .. } = &mut debt.payload {
        *extent = Some(scoped_extent("b0", "h1"));
    }
    let second = patch("ps-02", "h2");
    let mut approval = verdict("fix", "ps-02", None);
    approval.actor = "fixture:reader".into();
    approval.model = Some("reader#high".into());
    configure_approval(&mut approval);
    let integrated = ev(
        "fix",
        serde_json::from_value(serde_json::json!({
            "event_type": "change-integrated",
            "source_patchset_id": "ps-02", "source_head": "h2", "integrated_commit": "h2",
            "target_branch": "master", "target_before": "b0",
            "authorization": {
                "verdict_event_id": approval.event_id,
                "gate_evidence": {}, "prerequisites": [], "blocking_findings": [],
                "holds": [], "gates": {},
                "policy": {
                    "forbid_self_approval": true, "require_declared_actor": false,
                    "provenance_git_identity": "per-actor"
                }
            }
        }))
        .unwrap(),
    );
    vec![open, first, debt, second, approval, integrated]
}

fn debt_test_scope(origin: &str) -> crate::import_authorization::PrivilegeScope {
    crate::import_authorization::PrivilegeScope {
        local_origin: origin.into(),
        ..Default::default()
    }
}

#[test]
fn an_unauthorized_foreign_approval_cannot_retire_debt_on_an_earlier_patchset() {
    use crate::import_authorization::{canonical_event_digest, EventAuthorization, Role};

    let events = stale_debt_history(|approval| approval.repository_id = "foreign".into());
    let approval = &events[4];
    let approval_id = &approval.event_id;
    let mut state = reduce(&events).unwrap();
    let mut scope = debt_test_scope("repo");
    scope.imported_event_ids.insert(approval_id.clone());
    let event_sha256 = canonical_event_digest(&serde_json::to_value(approval).unwrap()).unwrap();
    scope.bound_events.insert(
        approval_id.clone(),
        ("fix".into(), "foreign".into(), event_sha256.clone()),
    );
    scope.admissions.insert(
        approval_id.clone(),
        EventAuthorization {
            event_id: approval_id.clone(),
            scope: "fix".into(),
            origin_replica_id: "foreign".into(),
            event_sha256,
            authorized_roles: vec![Role::ReviewInput],
        },
    );

    state.apply_privilege_scope(std::sync::Arc::new(scope.clone()), &events);
    assert!(!state.review_eligible(approval_id, "foreign"));
    assert_eq!(standing_of(&state), Some(DebtStanding::Owed));

    scope
        .admissions
        .get_mut(approval_id)
        .unwrap()
        .authorized_roles
        .push(Role::ReviewAuthority);
    scope.trusted_review_replicas.push("foreign".into());
    state.apply_privilege_scope(std::sync::Arc::new(scope.clone()), &events);
    assert!(state.review_eligible(approval_id, "foreign"));
    assert_eq!(standing_of(&state), None);

    scope.trusted_review_replicas.clear();
    state.apply_privilege_scope(std::sync::Arc::new(scope), &events);
    assert_eq!(standing_of(&state), Some(DebtStanding::Owed));
    assert_eq!(state.debt.as_ref().unwrap().event_id, events[2].event_id);
}

#[test]
fn applying_assessed_clearance_restores_debt_without_a_ladder() {
    let events = stale_debt_history(|_| {});
    let mut state = reduce(&events).unwrap();
    let scope = std::sync::Arc::new(debt_test_scope("repo"));
    state.apply_privilege_scope(scope.clone(), &events);
    assert_eq!(standing_of(&state), None);

    state.review_clearance = crate::policy::ReviewClearance::Assessed;
    state.apply_privilege_scope(scope, &events);
    assert_eq!(standing_of(&state), Some(DebtStanding::Owed));
    let read = &state.verdicts[0];
    assert_eq!(
        state.verdict_clearance_gap(read),
        Some(FindingsReason::NoLadder)
    );
}

#[test]
fn a_debt_is_declared_until_the_change_integrates_then_owed_until_discharged() {
    let open = change_with_debt(versioned_debt(), false, vec![]);
    assert_eq!(standing_of(&open), Some(DebtStanding::Declared));
    assert!(!open.debt_outstanding());
    assert_eq!(
        open.debt.as_ref().map(|debt| debt.standing),
        Some(DebtStanding::Declared)
    );

    let owed = change_with_debt(versioned_debt(), true, vec![]);
    assert_eq!(standing_of(&owed), Some(DebtStanding::Owed));
    assert!(owed.debt_outstanding());

    let discharged = change_with_debt(versioned_debt(), true, vec![independent_audit()]);
    assert_eq!(standing_of(&discharged), Some(DebtStanding::Discharged));
    assert!(!discharged.debt_outstanding());
    assert_eq!(
        discharged.debt.as_ref().map(|debt| debt.standing),
        Some(DebtStanding::Discharged)
    );
}

#[test]
fn a_change_with_no_debt_has_no_standing() {
    let patch = ev(
        "fix",
        serde_json::from_value(serde_json::json!({
            "event_type": "patchset-added", "patchset_id": "ps-01", "base": "b0", "head": "h1"
        }))
        .unwrap(),
    );
    let state = reduce(&[opened("fix"), patch]).unwrap();
    assert_eq!(standing_of(&state), None);
}

#[test]
fn a_closed_change_that_did_not_integrate_never_owes_or_discharges() {
    let abandoned = ev(
        "fix",
        Payload::ChangeClosed {
            outcome: Closure::Abandoned,
            integrated_commit: None,
            superseded_by: None,
        },
    );
    let state = change_with_debt(legacy_debt(), false, vec![abandoned]);
    assert_eq!(standing_of(&state), Some(DebtStanding::Declared));
    assert!(!state.debt_outstanding());
}

#[test]
fn independent_reads_clear_ineligible_review_debt_under_legacy_policy() {
    let declared = ev(
        "fix",
        Payload::DebtDeclared {
            reason: "same-family read only".into(),
            patchset_id: Some("ps-01".into()),
            missing: DebtMissing::IneligibleReview,
            coverage: Vec::new(),
            production: None,
            ineligible: Some(IneligibleRead {
                read: "01READ".into(),
                qualifiers: vec![ReviewQualifier::SameFamily],
                findings: None,
            }),
            replayed: None,
            extent: None,
        },
    );
    let mut review = verdict("fix", "ps-01", None);
    review.actor = "reader".into();
    let owed = change_with_debt(declared.clone(), true, vec![review]);
    assert_eq!(standing_of(&owed), Some(DebtStanding::Discharged));

    let plain_audit = change_with_debt(declared.clone(), true, vec![independent_audit()]);
    assert_eq!(standing_of(&plain_audit), Some(DebtStanding::Discharged));

    let open = change_with_debt(declared, false, vec![]);
    assert_eq!(standing_of(&open), Some(DebtStanding::Declared));
}

/// Rejects a verdict on the replayed patchset discharging a
/// `replayed-unread` debt: it read the edit, and the debt owes a read of
/// the context the edit landed in, which an audit of the integrated
/// revision gives.
#[test]
fn only_an_audit_of_what_landed_clears_a_replayed_unread_debt() {
    let declared = ev(
        "fix",
        Payload::DebtDeclared {
            reason: "replayed onto a later base".into(),
            patchset_id: Some("ps-01".into()),
            missing: DebtMissing::ReplayedUnread,
            coverage: Vec::new(),
            production: Some(test_production()),
            ineligible: None,
            replayed: Some(crate::model::ReplayedRead {
                approval: "01APPROVAL".into(),
                base: "b0".into(),
                parent: "p1".into(),
            }),
            extent: None,
        },
    );
    let mut review = verdict("fix", "ps-01", None);
    review.actor = "reader".into();
    let reviewed = change_with_debt(declared.clone(), true, vec![review]);
    assert_eq!(standing_of(&reviewed), Some(DebtStanding::Owed));
    assert!(reviewed.debt.as_ref().unwrap().findings_reads.is_empty());

    let audited = change_with_debt(declared, true, vec![independent_audit()]);
    assert_eq!(standing_of(&audited), Some(DebtStanding::Discharged));
    assert_eq!(
        audited
            .debt
            .as_ref()
            .unwrap()
            .replayed
            .as_ref()
            .unwrap()
            .approval,
        "01APPROVAL"
    );
}

fn with_verdict(mut event: Event, outcome: Verdict) -> Event {
    match &mut event.payload {
        Payload::AuditVerdictRecorded { verdict, .. }
        | Payload::VerdictRecorded { verdict, .. } => *verdict = outcome,
        _ => unreachable!("not a read"),
    }
    event
}

fn independent_verdict(outcome: Verdict) -> Event {
    let mut review = with_verdict(verdict("fix", "ps-01", None), outcome);
    review.actor = "reader".into();
    review
}

/// Rejects a `comment-only` read, which judged nothing, settling the debt
/// it was supposed to answer, and a review that requested changes leaving
/// it owed: from an audit and from a verdict alike.
#[test]
fn a_read_that_judges_the_work_discharges_review_debt() {
    let audit = with_verdict(independent_audit(), Verdict::CommentOnly);
    let state = change_with_debt(versioned_debt(), true, vec![audit]);
    assert_eq!(standing_of(&state), Some(DebtStanding::Owed));
    assert_eq!(state.audit_verdicts.len(), 1, "the read stays recorded");
    let state = change_with_debt(
        versioned_debt(),
        true,
        vec![independent_verdict(Verdict::CommentOnly)],
    );
    assert_eq!(standing_of(&state), Some(DebtStanding::Owed));
    for outcome in [Verdict::Approved, Verdict::ChangesRequested] {
        let audited = change_with_debt(
            versioned_debt(),
            true,
            vec![with_verdict(independent_audit(), outcome)],
        );
        assert_eq!(
            standing_of(&audited),
            Some(DebtStanding::Discharged),
            "{outcome:?}"
        );
        let reviewed = change_with_debt(versioned_debt(), true, vec![independent_verdict(outcome)]);
        assert_eq!(
            standing_of(&reviewed),
            Some(DebtStanding::Discharged),
            "{outcome:?}"
        );
    }
}

#[test]
fn independent_audits_clear_ordinary_debts() {
    for missing in DebtMissing::ALL
        .into_iter()
        .filter(|missing| *missing != DebtMissing::IneligibleReview)
    {
        let debt = || {
            ev(
                "fix",
                Payload::DebtDeclared {
                    reason: "review owed".into(),
                    patchset_id: Some("ps-01".into()),
                    missing,
                    coverage: Vec::new(),
                    production: Some(test_production()),
                    ineligible: None,
                    replayed: None,
                    extent: None,
                },
            )
        };
        let unassessed = change_with_debt(debt(), true, vec![independent_audit()]);
        assert_eq!(
            standing_of(&unassessed),
            Some(DebtStanding::Discharged),
            "{missing:?}"
        );
    }
}

/// An obligation over `p` from `b0b0b0b0b0` to `a1a1a1a1a1`, declared on
/// `ps-01`, which integrated at `a1a1a1a1a1`.
fn extent_fixture() -> Vec<Event> {
    let patch = ev(
        "fix",
        serde_json::from_value(serde_json::json!({
            "event_type": "patchset-added", "patchset_id": "ps-01", "base": "b0b0b0b0b0", "head": "a1a1a1a1a1"
        }))
        .unwrap(),
    );
    let debt = ev(
        "fix",
        Payload::DebtDeclared {
            reason: "review owed".into(),
            patchset_id: Some("ps-01".into()),
            missing: DebtMissing::IndependentReview,
            coverage: Vec::new(),
            production: Some(test_production()),
            ineligible: None,
            replayed: None,
            extent: Some(scoped_extent("b0b0b0b0b0", "a1a1a1a1a1")),
        },
    );
    let integrated = ev(
        "fix",
        Payload::ChangeIntegrated {
            authority_grant_event_id: None,
            provisional_resolutions: Vec::new(),
            integrated_commit: "a1a1a1a1a1".into(),
            source_patchset_id: "ps-01".into(),
            source_head: "a1a1a1a1a1".into(),
            target_branch: "master".into(),
            target_before: "b0b0b0b0b0".into(),
            authorization: None,
            already_contained: false,
            shape: None,
            started_at: None,
            landing: None,
            stage_timings: None,
        },
    );
    vec![opened("fix"), patch, debt, integrated]
}

/// `p` at blob `aa` in the diff from `base` to `revision`.
fn scoped_extent(base: &str, revision: &str) -> crate::extent::Extent {
    crate::extent::Extent {
        subject: crate::extent::ExtentSubject::Diff {
            base: base.into(),
            revision: revision.into(),
        },
        scope: Some(crate::extent::ExtentScope {
            entries: vec![crate::extent::ExtentEntry {
                path: "p".into(),
                content: crate::extent::EntryContent::Blob("aa".into()),
            }],
            exclusions: Vec::new(),
        }),
    }
}

fn extent_audit(extent: crate::extent::Extent) -> Event {
    let mut audit = ev(
        "fix",
        Payload::AuditVerdictRecorded {
            basis: Default::default(),
            tiebreak_reviewer: None,
            tiebreak_target: None,
            dispositions: Vec::new(),
            receipt: None,
            revision: "a1a1a1a1a1".into(),
            verdict: Verdict::Approved,
            body: None,
            findings: vec![],
            held_roles: Vec::new(),
            extent: Some(extent),
        },
    );
    audit.actor = "reader".into();
    audit
}

/// Claim: an audit listing the same final path and blob as the
/// obligation, read from another base, does not discharge it and is
/// listed as partial coverage; the same audit from the obligation's base
/// does. Rejects coverage judged by the final inventory alone.
#[test]
fn identical_inventories_from_another_base_do_not_discharge() {
    let mut events = extent_fixture();
    let other_base = extent_audit(scoped_extent("b1b1b1b1b1", "a1a1a1a1a1"));
    let other_id = other_base.event_id.clone();
    events.push(other_base);
    let state = reduce(&events).unwrap();
    let debt = state.debt.as_ref().unwrap();
    assert_eq!(debt.standing, DebtStanding::Owed, "{debt:?}");
    assert_eq!(debt.partial_coverage.len(), 1, "{debt:?}");
    assert_eq!(debt.partial_coverage[0].event_id, other_id);
    assert_eq!(debt.partial_coverage[0].reason, "base-mismatch");

    let same_base = extent_audit(scoped_extent("b0b0b0b0b0", "a1a1a1a1a1"));
    let same_id = same_base.event_id.clone();
    events.push(same_base);
    let state = reduce(&events).unwrap();
    let debt = state.debt.as_ref().unwrap();
    assert_eq!(debt.standing, DebtStanding::Discharged, "{debt:?}");
    assert_eq!(
        debt.discharged_by_event_id.as_deref(),
        Some(same_id.as_str())
    );
    assert_eq!(debt.discharge_extent, Some("covered"));
}

/// Claim: an audit of a signature-only successor of the obligation's
/// revision, from the same base, covers it, and an audit of a successor
/// that changed content does not. Rejects an extent following a content
/// rewrite to vouch for what nobody read.
#[test]
fn an_extent_follows_only_a_signature_only_successor() {
    for (signature_only, discharged) in [(true, true), (false, false)] {
        let mut events = extent_fixture();
        events.push(extent_audit(scoped_extent("b0b0b0b0b0", "a2a2a2a2a2")));
        let rewrite = ev(
            crate::store::Store::REPOSITORY_SCOPE,
            Payload::HistoryRewritten {
                mapping: std::collections::BTreeMap::from([(
                    "a1a1a1a1a1".to_string(),
                    Some("a2a2a2a2a2".to_string()),
                )]),
                reason: "sign".into(),
                tool: None,
                signature_only: if signature_only {
                    vec!["a1a1a1a1a1".into()]
                } else {
                    Vec::new()
                },
                role_additions: Vec::new(),
                refs: std::collections::BTreeMap::new(),
                retained: std::collections::BTreeMap::new(),
            },
        );
        let rewrites = RewriteMap::from_events(std::iter::once(&rewrite)).unwrap();
        let mut state = reduce_following(&events, &rewrites).unwrap();
        state.settle_debt();
        let debt = state.debt.as_ref().unwrap();
        assert_eq!(
            debt.standing == DebtStanding::Discharged,
            discharged,
            "signature-only {signature_only}: {debt:?}"
        );
        if !discharged {
            assert_eq!(debt.partial_coverage[0].reason, "revision-mismatch");
        }
    }
}

#[test]
fn debt_importance_helpers_order_consistently() {
    use DebtImportance::*;
    assert_eq!(Critical.higher(High), Critical);
    assert_eq!(Low.higher(High), High);
    assert_eq!(Normal.higher(Low), Normal);
    assert_eq!(High.higher(Critical), Critical);

    assert!(Critical.meets_minimum(High));
    assert!(High.meets_minimum(High));
    assert!(!Normal.meets_minimum(High));
    assert!(!Low.meets_minimum(High));
    assert!(Low.meets_minimum(Low));
}

#[test]
fn importance_events_never_alter_standing_outstanding_or_discharge() {
    let base_events = extent_fixture();
    let debt_id = base_events[2].event_id.clone();
    let baseline = reduce(&base_events).unwrap();
    assert_eq!(baseline.debt_standing(), Some(DebtStanding::Owed));
    assert!(baseline.debt_outstanding());
    assert!(baseline.debt.as_ref().unwrap().discharged_by.is_none());

    let sequences: &[&[DebtImportance]] = &[
        &[DebtImportance::Low],
        &[DebtImportance::Critical, DebtImportance::Low],
        &[
            DebtImportance::High,
            DebtImportance::Normal,
            DebtImportance::Low,
            DebtImportance::Critical,
        ],
    ];
    for seq in sequences {
        let mut events = base_events.clone();
        for &rank in *seq {
            events.push(ev(
                "fix",
                Payload::DebtImportanceDeclared {
                    rank,
                    note: Some("triaged".into()),
                    debt_event_id: debt_id.clone(),
                },
            ));
        }
        let ranked = reduce(&events).unwrap();
        assert_eq!(ranked.debt_standing(), baseline.debt_standing());
        assert_eq!(ranked.debt_outstanding(), baseline.debt_outstanding());
        assert_eq!(
            ranked.debt.as_ref().unwrap().discharged_by_event_id,
            baseline.debt.as_ref().unwrap().discharged_by_event_id
        );
        assert_eq!(
            ranked.debt.as_ref().unwrap().missing,
            baseline.debt.as_ref().unwrap().missing
        );
        assert_eq!(
            ranked.debt.as_ref().unwrap().importance.rank,
            *seq.last().unwrap()
        );
        assert_eq!(ranked.debt_importance_history.len(), seq.len());

        // Same discharging audit still discharges regardless of rank sequence.
        events.push(extent_audit(scoped_extent("b0b0b0b0b0", "a1a1a1a1a1")));
        let discharged = reduce(&events).unwrap();
        assert_eq!(discharged.debt_standing(), Some(DebtStanding::Discharged));
        assert!(!discharged.debt_outstanding());
    }
}

#[test]
fn danger_minimum_truth_table_and_carry_forward() {
    let with_danger = |rule: DangerRule,
                       paths: Vec<String>,
                       opened_dangerous: bool,
                       declared: Option<DebtImportance>| {
        let mut open = opened("fix");
        if let Payload::ChangeOpened { dangerous, .. } = &mut open.payload {
            *dangerous = opened_dangerous;
        }
        let patch = ev(
            "fix",
            serde_json::from_value(serde_json::json!({
                "event_type": "patchset-added",
                "patchset_id": "ps-01",
                "base": "b0b0b0b0b0",
                "head": "a1a1a1a1a1"
            }))
            .unwrap(),
        );
        let debt = ev(
            "fix",
            Payload::DebtDeclared {
                reason: "review owed".into(),
                patchset_id: Some("ps-01".into()),
                missing: DebtMissing::NothingRead,
                coverage: Vec::new(),
                production: Some(test_production()),
                ineligible: None,
                replayed: None,
                extent: None,
            },
        );
        let debt_id = debt.event_id.clone();
        let auth: AuthorizationBasis = serde_json::from_value(serde_json::json!({
            "gate_evidence": {},
            "prerequisites": [],
            "blocking_findings": [],
            "holds": [],
            "gates": {},
            "policy": {
                "forbid_self_approval": true,
                "require_declared_actor": false,
                "provenance_git_identity": "default"
            },
            "danger": {
                "dangerous": matches!(rule, DangerRule::Escalated | DangerRule::DeclaredPath | DangerRule::NotDeclared | DangerRule::Undetermined),
                "rule": rule,
                "paths": paths
            },
            "audit_debt_event_id": debt_id
        }))
        .unwrap();
        let integrated = ev(
            "fix",
            Payload::ChangeIntegrated {
                authority_grant_event_id: None,
                provisional_resolutions: Vec::new(),
                integrated_commit: "a1a1a1a1a1".into(),
                source_patchset_id: "ps-01".into(),
                source_head: "a1a1a1a1a1".into(),
                target_branch: "master".into(),
                target_before: "b0b0b0b0b0".into(),
                authorization: Some(auth),
                already_contained: false,
                shape: None,
                started_at: None,
                landing: None,
                stage_timings: None,
            },
        );
        let mut events = vec![open, patch, debt, integrated];
        if let Some(rank) = declared {
            events.push(ev(
                "fix",
                Payload::DebtImportanceDeclared {
                    rank,
                    note: Some("note".into()),
                    debt_event_id: debt_id.clone(),
                },
            ));
        }
        (reduce(&events).unwrap(), events, debt_id)
    };

    // NotDeclared, Untouched, and Undetermined never raise above normal.
    for rule in [
        DangerRule::NotDeclared,
        DangerRule::Untouched,
        DangerRule::Undetermined,
    ] {
        let (state, _, _) = with_danger(rule, vec![], false, None);
        let imp = &state.debt.as_ref().unwrap().importance;
        assert_eq!(imp.rank, DebtImportance::Normal, "{rule:?}");
        assert_eq!(imp.source, DebtImportanceSource::Default, "{rule:?}");
        assert!(imp.danger.is_none(), "{rule:?}");
    }

    // DeclaredPath raises undeclared to high (source: danger).
    let (state, _, _) = with_danger(
        DangerRule::DeclaredPath,
        vec!["src/gpu.rs".into()],
        false,
        None,
    );
    let imp = &state.debt.as_ref().unwrap().importance;
    assert_eq!(imp.rank, DebtImportance::High);
    assert_eq!(imp.source, DebtImportanceSource::Danger);
    assert_eq!(imp.danger.as_ref().unwrap().paths, vec!["src/gpu.rs"]);

    // DeclaredPath yields to an explicit low declaration while keeping
    // danger provenance and rendering the overridden danger default.
    let (state, _, _) = with_danger(
        DangerRule::DeclaredPath,
        vec!["src/gpu.rs".into()],
        false,
        Some(DebtImportance::Low),
    );
    let imp = &state.debt.as_ref().unwrap().importance;
    assert_eq!(imp.rank, DebtImportance::Low);
    assert_eq!(imp.source, DebtImportanceSource::Declared);
    assert_eq!(imp.declared.as_ref().unwrap().rank, DebtImportance::Low);
    assert_eq!(imp.danger.as_ref().unwrap().rule, DangerRule::DeclaredPath);
    assert_eq!(imp.danger.as_ref().unwrap().paths, vec!["src/gpu.rs"]);
    assert!(
        imp.label(None)
            .contains("danger default high: declared path: src/gpu.rs"),
        "{}",
        imp.label(None)
    );

    // DeclaredPath accepts high (source: declared) and critical (source: declared).
    let (state, _, _) = with_danger(
        DangerRule::DeclaredPath,
        vec!["src/gpu.rs".into()],
        false,
        Some(DebtImportance::High),
    );
    let imp = &state.debt.as_ref().unwrap().importance;
    assert_eq!(imp.rank, DebtImportance::High);
    assert_eq!(imp.source, DebtImportanceSource::Declared);

    let (state, mut events, first_debt_id) = with_danger(
        DangerRule::DeclaredPath,
        vec!["src/gpu.rs".into()],
        false,
        Some(DebtImportance::Critical),
    );
    let imp = &state.debt.as_ref().unwrap().importance;
    assert_eq!(imp.rank, DebtImportance::Critical);
    assert_eq!(imp.source, DebtImportanceSource::Declared);

    // Re-declaring debt carries the rank forward and preserves `against`.
    events.push(ev(
        "fix",
        Payload::DebtDeclared {
            reason: "re-declared after integration".into(),
            patchset_id: None,
            missing: DebtMissing::NothingRead,
            coverage: Vec::new(),
            production: Some(test_production()),
            ineligible: None,
            replayed: None,
            extent: None,
        },
    ));
    let redeclared = reduce(&events).unwrap();
    let imp = &redeclared.debt.as_ref().unwrap().importance;
    assert_eq!(imp.rank, DebtImportance::Critical);
    assert_eq!(imp.declared.as_ref().unwrap().against, first_debt_id);

    // Escalated (--dangerous) raises to high even with NotDeclared policy
    // and keeps its hard high floor against an explicit low declaration.
    let (state, _, _) = with_danger(DangerRule::NotDeclared, vec![], true, None);
    let imp = &state.debt.as_ref().unwrap().importance;
    assert_eq!(imp.rank, DebtImportance::High);
    assert_eq!(imp.source, DebtImportanceSource::Danger);
    assert_eq!(imp.danger.as_ref().unwrap().rule, DangerRule::Escalated);

    let (state, _, _) = with_danger(
        DangerRule::Escalated,
        vec![],
        true,
        Some(DebtImportance::Low),
    );
    let imp = &state.debt.as_ref().unwrap().importance;
    assert_eq!(imp.rank, DebtImportance::High);
    assert_eq!(imp.source, DebtImportanceSource::Danger);
    assert_eq!(imp.declared.as_ref().unwrap().rank, DebtImportance::Low);
    assert_eq!(imp.danger.as_ref().unwrap().rule, DangerRule::Escalated);
}

/// Claim: `AuthorizationBasis.gate_budget_authorizations` and
/// `NormalizedGate.budget_mode` survive reduction and `CachedChangeState`
/// serialization without loss.
#[test]
fn closed_cache_codec_preserves_gate_budget_authorizations() {
    use crate::gate_budget::{BudgetAcceptanceBasis, BudgetMode, BudgetModeSource, BudgetSurface};
    use crate::model::GateBudgetAuthorization;

    let auth: AuthorizationBasis = serde_json::from_value(serde_json::json!({
        "verdict_event_id": "v-1",
        "gate_evidence": { "unit": "ev-1" },
        "gate_budget_authorizations": {
            "unit": {
                "budget_mode": "advisory",
                "effective_mode": "advisory",
                "surface": "integration",
                "budget_mode_sources": [{ "mode": "advisory", "source": "target" }],
                "budget_acceptance_basis": "advisory-overrun",
                "effective_budget_ms": 10000,
                "run_ms": 12000,
                "excess_ms": 2000,
                "busy_host_explained": false
            }
        },
        "prerequisites": [],
        "blocking_findings": [],
        "holds": [],
        "gates": {
            "unit": {
                "budget_ms": 10000,
                "budget_mode": "advisory",
                "budget_mode_sources": [{ "mode": "advisory", "source": "target" }],
                "command": "true",
                "declared_by": ["target"]
            }
        },
        "policy": {
            "forbid_self_approval": false,
            "require_declared_actor": false,
            "provenance_git_identity": "tester"
        }
    }))
    .unwrap();
    let events = vec![
        ev(
            "01",
            serde_json::from_value(serde_json::json!({
                "event_type": "change-opened",
                "slug": "adv-cache",
                "title": "adv cache",
                "profile": "local",
                "target_branch": "master",
                "branch": "arc/adv-cache",
                "base": "a".repeat(40),
                "blocked_by": [],
                "tags": []
            }))
            .unwrap(),
        ),
        ev(
            "02",
            Payload::ChangeIntegrated {
                authority_grant_event_id: None,
                provisional_resolutions: Vec::new(),
                integrated_commit: "b".repeat(40),
                source_patchset_id: "ps-1".into(),
                source_head: "b".repeat(40),
                target_branch: "master".into(),
                target_before: "a".repeat(40),
                authorization: Some(auth.clone()),
                already_contained: false,
                shape: None,
                started_at: None,
                landing: None,
                stage_timings: None,
            },
        ),
    ];
    let reduced = reduce(&events).unwrap();
    let cached = CachedChangeState::from_state(&reduced).unwrap();
    let bytes = serde_json::to_vec(&cached).unwrap();
    let decoded: CachedChangeState = serde_json::from_slice(&bytes).unwrap();
    let restored = decoded.into_state().unwrap();
    let restored_auth = restored
        .closure
        .as_ref()
        .unwrap()
        .authorization
        .as_ref()
        .unwrap();
    assert_eq!(restored_auth, &auth);
    assert_eq!(
        restored_auth.gate_budget_authorizations["unit"],
        GateBudgetAuthorization {
            budget_mode: BudgetMode::Advisory,
            effective_mode: BudgetMode::Advisory,
            surface: BudgetSurface::Integration,
            budget_mode_sources: vec![BudgetModeSource {
                mode: BudgetMode::Advisory,
                source: "target".into(),
            }],
            budget_acceptance_basis: BudgetAcceptanceBasis::AdvisoryOverrun,
            effective_budget_ms: Some(10_000),
            run_ms: Some(12_000),
            excess_ms: Some(2_000),
            busy_host_explained: false,
        }
    );
}

/// Claim: `ClosureState.stage_timings` reduces losslessly from
/// `ChangeIntegrated`, round-trips through `CachedChangeState` without
/// altering any present or absent stage, and stays `None` on legacy
/// closures. Rejects dropping `stage_timings` or fabricating gaps in the
/// closed-change cache codec.
#[test]
fn closed_change_cache_preserves_landing_stage_timings_losslessly() {
    use crate::verification_timing::{
        LandingStageTimings, StageSpan, VerificationStageKind, VerificationStageTimings,
    };
    let timings = LandingStageTimings {
        lock_wait: Some(StageSpan {
            start_offset_ms: 2,
            elapsed_ms: 17,
        }),
        verification: Some(VerificationStageTimings {
            kind: Some(VerificationStageKind::Mixed),
            span: Some(StageSpan {
                start_offset_ms: 20,
                elapsed_ms: 410,
            }),
            admission_ms: Some(15),
            prepare_ms: Some(45),
            run_ms: Some(320),
            executed_gates: Some(1),
            reused_gates: Some(2),
        }),
        ref_update: Some(StageSpan {
            start_offset_ms: 435,
            elapsed_ms: 12,
        }),
        hooks: None,
        push: None,
    };
    let events = vec![
        ev(
            "01",
            serde_json::from_value(serde_json::json!({
                "event_type": "change-opened",
                "slug": "stage-cache",
                "title": "stage cache",
                "profile": "local",
                "target_branch": "master",
                "branch": "arc/stage-cache",
                "base": "a".repeat(40),
                "blocked_by": [],
                "tags": []
            }))
            .unwrap(),
        ),
        ev(
            "02",
            Payload::ChangeIntegrated {
                authority_grant_event_id: None,
                provisional_resolutions: Vec::new(),
                integrated_commit: "b".repeat(40),
                source_patchset_id: "ps-1".into(),
                source_head: "b".repeat(40),
                target_branch: "master".into(),
                target_before: "a".repeat(40),
                authorization: None,
                already_contained: false,
                shape: Some(crate::model::IntegrationShape::FastForward),
                started_at: None,
                landing: None,
                stage_timings: Some(Box::new(timings.clone())),
            },
        ),
    ];
    let reduced = reduce(&events).unwrap();
    assert_eq!(
        reduced.closure.as_ref().unwrap().stage_timings.as_ref(),
        Some(&timings)
    );
    let cached = CachedChangeState::from_state(&reduced).unwrap();
    let bytes = serde_json::to_vec(&cached).unwrap();
    let decoded: CachedChangeState = serde_json::from_slice(&bytes).unwrap();
    let restored = decoded.into_state().unwrap();
    assert_eq!(
        restored.closure.as_ref().unwrap().stage_timings.as_ref(),
        Some(&timings)
    );
    assert_eq!(
        restored
            .closure
            .as_ref()
            .unwrap()
            .stage_timings
            .as_ref()
            .unwrap()
            .hooks,
        None
    );
    assert_eq!(
        restored
            .closure
            .as_ref()
            .unwrap()
            .stage_timings
            .as_ref()
            .unwrap()
            .push,
        None
    );
}

#[test]
fn post_integration_role_correction_replay_cache_and_invariants() {
    let c1 = "1".repeat(40);
    let c2 = "2".repeat(40);
    let c3 = "3".repeat(40);
    let base_events = vec![
        ev(
            "01",
            serde_json::from_value(serde_json::json!({
                "event_type": "change-opened",
                "slug": "mixed-effort",
                "title": "Mixed effort",
                "profile": "local",
                "target_branch": "master",
                "branch": "arc/mixed-effort",
                "base": "0".repeat(40),
                "blocked_by": [],
                "tags": []
            }))
            .unwrap(),
        ),
        ev(
            "02",
            Payload::ChangeRolesAsserted {
                asserted: BTreeMap::from([
                    (
                        "Planned-by".to_string(),
                        vec!["claude:claude-opus-5-5#xhigh".to_string()],
                    ),
                    (
                        "Orchestrated-by".to_string(),
                        vec!["claude:claude-opus-5-5#xhigh".to_string()],
                    ),
                ]),
                withdrawn: BTreeMap::new(),
            },
        ),
        ev(
            "03",
            Payload::ChangeIntegrated {
                authority_grant_event_id: None,
                provisional_resolutions: Vec::new(),
                integrated_commit: c3.clone(),
                source_patchset_id: "ps-1".into(),
                source_head: c3.clone(),
                target_branch: "master".into(),
                target_before: "0".repeat(40),
                authorization: None,
                already_contained: false,
                shape: Some(crate::model::IntegrationShape::FastForward),
                started_at: None,
                landing: None,
                stage_timings: None,
            },
        ),
    ];

    // A role correction before integration must be rejected on replay.
    let mut pre_int = vec![base_events[0].clone(), base_events[1].clone()];
    pre_int.push(ev(
        "02a",
        Payload::RoleCorrectionRecorded {
            scope: crate::model::RoleCorrectionScope::Change,
            asserted: BTreeMap::from([(
                "Planned-by".to_string(),
                vec!["claude:claude-opus-5-5".to_string()],
            )]),
            withdrawn: BTreeMap::new(),
            reason: Some("too early".into()),
        },
    ));
    assert!(reduce(&pre_int).is_err());

    // Valid post-integration range correction and withdrawal retain full
    // history while leaving pre-integration contribution_roles immutable.
    let mut events = base_events;
    let corr_event = ev(
        "04",
        Payload::RoleCorrectionRecorded {
            scope: crate::model::RoleCorrectionScope::Range {
                base: c1.clone(),
                head: c3.clone(),
                commits: vec![c2.clone(), c3.clone()],
            },
            asserted: BTreeMap::from([
                (
                    "Planned-by".to_string(),
                    vec!["claude:claude-opus-5-5".to_string()],
                ),
                (
                    "Orchestrated-by".to_string(),
                    vec!["claude:claude-opus-5-5".to_string()],
                ),
            ]),
            withdrawn: BTreeMap::new(),
            reason: Some("resumed commits had no effort".into()),
        },
    );
    let corr_id = corr_event.event_id.clone();
    events.push(corr_event);
    let withdraw_event = ev(
        "05",
        Payload::RoleCorrectionWithdrawn {
            correction_event_id: corr_id.clone(),
            reason: Some("superseded".into()),
        },
    );
    let withdraw_id = withdraw_event.event_id.clone();
    events.push(withdraw_event);

    let reduced = reduce(&events).unwrap();
    assert_eq!(
        reduced.contribution_roles.get("Planned-by"),
        Some(&vec!["claude:claude-opus-5-5#xhigh".to_string()])
    );
    assert_eq!(reduced.role_corrections.len(), 1);
    assert!(!reduced.role_corrections[0].is_active());
    assert_eq!(
        reduced.role_corrections[0]
            .withdrawal
            .as_ref()
            .unwrap()
            .event_id,
        withdraw_id
    );

    // Double withdrawal refuses.
    let mut double_withdraw = events.clone();
    double_withdraw.push(ev(
        "06",
        Payload::RoleCorrectionWithdrawn {
            correction_event_id: corr_id,
            reason: None,
        },
    ));
    assert!(reduce(&double_withdraw).is_err());

    // CachedChangeState round-trips role_corrections losslessly.
    let cached = CachedChangeState::from_state(&reduced).unwrap();
    let bytes = serde_json::to_vec(&cached).unwrap();
    let decoded: CachedChangeState = serde_json::from_slice(&bytes).unwrap();
    let restored = decoded.into_state().unwrap();
    assert_eq!(restored.role_corrections, reduced.role_corrections);
    assert_eq!(restored.contribution_roles, reduced.contribution_roles);

    // Legacy cache payloads without role_corrections still deserialize cleanly.
    let mut raw: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    raw.as_object_mut().unwrap().remove("role_corrections");
    let legacy: CachedChangeState = serde_json::from_value(raw).unwrap();
    assert!(legacy.into_state().unwrap().role_corrections.is_empty());
}

#[test]
fn closed_cache_codec_round_trips_contribution_role_meta_mechanical_rebase_and_summary_verdicts() {
    let b0 = "0".repeat(40);
    let h1 = "1".repeat(40);
    let h2 = "2".repeat(40);
    let debt_ts = Utc.with_ymd_and_hms(2026, 1, 2, 0, 0, 0).unwrap();
    let verdict_ts = Utc.with_ymd_and_hms(2026, 1, 2, 0, 1, 0).unwrap();
    let mut debt_event = ev(
        "cache-fidelity",
        Payload::DebtDeclared {
            reason: "independent review owed".into(),
            patchset_id: Some("ps-02".into()),
            missing: DebtMissing::IndependentReview,
            coverage: Vec::new(),
            production: Some(test_production()),
            ineligible: None,
            replayed: None,
            extent: None,
        },
    );
    debt_event.created_at = debt_ts;
    let mut verdict_event = ev(
        "cache-fidelity",
        Payload::VerdictRecorded {
            basis: Default::default(),
            tiebreak_reviewer: None,
            tiebreak_target: None,
            forge_sources: Vec::new(),
            forge_frontier: None,
            patchset_id: "ps-02".into(),
            verdict: Verdict::Approved,
            authority_observed: None,
            causes: Vec::new(),
            body: Some("unassessed read".into()),
            findings: Vec::new(),
            relation: None,
            provisional: None,
            dispositions: Vec::new(),
            receipt: None,
        },
    );
    verdict_event.actor = "reviewer".into();
    verdict_event.created_at = verdict_ts;
    let events = vec![
        ev(
            "cache-fidelity",
            serde_json::from_value(serde_json::json!({
                "event_type": "change-opened",
                "slug": "cache-fidelity",
                "title": "Cache fidelity",
                "profile": "local",
                "target_branch": "master",
                "branch": "arc/cache-fidelity",
                "base": b0,
                "blocked_by": [],
                "tags": []
            }))
            .unwrap(),
        ),
        ev(
            "cache-fidelity",
            Payload::ChangeRolesAsserted {
                asserted: BTreeMap::from([(
                    "Planned-by".to_string(),
                    vec!["antigravity:gemini-4-neon#high".to_string()],
                )]),
                withdrawn: BTreeMap::new(),
            },
        ),
        ev(
            "cache-fidelity",
            serde_json::from_value(serde_json::json!({
                "event_type": "patchset-added",
                "patchset_id": "ps-01",
                "base": b0,
                "head": h1
            }))
            .unwrap(),
        ),
        ev(
            "cache-fidelity",
            Payload::ChangeRolesAsserted {
                asserted: BTreeMap::from([(
                    "Orchestrated-by".to_string(),
                    vec!["claude:claude-opus-4-6#high".to_string()],
                )]),
                withdrawn: BTreeMap::new(),
            },
        ),
        ev(
            "cache-fidelity",
            serde_json::from_value(serde_json::json!({
                "event_type": "patchset-added",
                "patchset_id": "ps-02",
                "base": b0,
                "head": h2,
                "rebase_started_at": "2026-01-01T00:00:00Z"
            }))
            .unwrap(),
        ),
        debt_event,
        verdict_event,
        ev(
            "cache-fidelity",
            Payload::ChangeIntegrated {
                authority_grant_event_id: None,
                provisional_resolutions: Vec::new(),
                integrated_commit: h2.clone(),
                source_patchset_id: "ps-02".into(),
                source_head: h2.clone(),
                target_branch: "master".into(),
                target_before: b0,
                authorization: None,
                already_contained: false,
                shape: Some(crate::model::IntegrationShape::FastForward),
                started_at: None,
                landing: None,
                stage_timings: None,
            },
        ),
    ];

    let mut reduced = reduce(&events).unwrap();
    reduced.review_clearance = crate::policy::ReviewClearance::Assessed;
    reduced.settle_debt();
    assert!(!reduced.patchsets[0].mechanical_rebase);
    assert!(reduced.patchsets[1].mechanical_rebase);
    assert_eq!(
        reduced
            .contribution_role_meta
            .get(&(
                "Planned-by".to_string(),
                "antigravity:gemini-4-neon#high".to_string()
            ))
            .map(|meta| meta.after_patchset),
        Some(None)
    );
    assert_eq!(
        reduced
            .contribution_role_meta
            .get(&(
                "Orchestrated-by".to_string(),
                "claude:claude-opus-4-6#high".to_string()
            ))
            .map(|meta| meta.after_patchset),
        Some(Some(0))
    );
    assert!(reduced.debt_outstanding());
    assert_eq!(
        reduced.debt.as_ref().unwrap().findings_reads.len(),
        1,
        "cold reduction should retain verdict-sourced findings_reads"
    );

    // CachedChangeState round-trips contribution_role_meta and mechanical_rebase.
    let cached = CachedChangeState::from_state(&reduced).unwrap();
    let bytes = serde_json::to_vec(&cached).unwrap();
    let decoded: CachedChangeState = serde_json::from_slice(&bytes).unwrap();
    let restored = decoded.into_state().unwrap();
    assert_eq!(
        restored.contribution_role_meta,
        reduced.contribution_role_meta
    );
    assert!(!restored.patchsets[0].mechanical_rebase);
    assert!(restored.patchsets[1].mechanical_rebase);

    // Legacy payloads missing the new fields still deserialize cleanly.
    let mut raw: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    raw.as_object_mut()
        .unwrap()
        .remove("contribution_role_meta");
    for patchset in raw["patchsets"].as_array_mut().unwrap() {
        patchset
            .as_object_mut()
            .unwrap()
            .remove("mechanical_rebase");
    }
    let legacy: CachedChangeState = serde_json::from_value(raw).unwrap();
    let legacy_state = legacy.into_state().unwrap();
    assert!(legacy_state.contribution_role_meta.is_empty());
    assert!(!legacy_state.patchsets[1].mechanical_rebase);

    // CachedClosedSummary preserves verdicts for debt-outstanding changes so
    // warm hydration's settle_debt() retains findings_reads.
    let summary = CachedClosedSummary::from_state(&reduced).unwrap();
    let summary_bytes = serde_json::to_vec(&summary).unwrap();
    let decoded_summary: CachedClosedSummary = serde_json::from_slice(&summary_bytes).unwrap();
    let mut hydrated = decoded_summary.into_state();
    hydrated.review_clearance = crate::policy::ReviewClearance::Assessed;
    hydrated.settle_debt();
    assert_eq!(
        hydrated.debt.as_ref().unwrap().findings_reads.len(),
        reduced.debt.as_ref().unwrap().findings_reads.len()
    );
    assert!(hydrated.patchsets[1].mechanical_rebase);
}
