use super::*;
use crate::model::{Closure, Verdict, VerifyResult};

fn event(id: &str, seconds: i64, payload: Payload) -> Event {
    Event {
        schema_version: 1,
        event_id: id.to_string(),
        repository_id: "repo".into(),
        change_id: "c".into(),
        actor: "tester".into(),
        actor_source: Some(ActorSource::Flag),
        operator: None,
        on_behalf_of: None,
        model: None,
        model_provenance: Default::default(),
        harness: Some("test".into()),
        session: Some("s".into()),
        session_link: None,
        session_resolution: None,
        session_resolution_reason: None,
        invocation_id: None,
        invocation_elapsed_ms: None,
        invocation_gated_ms: None,
        created_at: DateTime::<Utc>::from_timestamp(1_000_000 + seconds, 0).unwrap(),
        payload,
    }
}

#[test]
fn stage_durations_sum_between_transitions() {
    let events = vec![
        event(
            "1",
            0,
            Payload::ClaimSet {
                claim_id: "cl".into(),
                ttl_seconds: 7200,
                stage_budgets: Default::default(),
                displaced: None,
            },
        ),
        event(
            "2",
            0,
            Payload::StageSet {
                claim_id: "cl".into(),
                stage: ClaimStage::Implementing,
                note: None,
                blocker: None,
            },
        ),
        event(
            "3",
            120,
            Payload::StageSet {
                claim_id: "cl".into(),
                stage: ClaimStage::Verifying,
                note: None,
                blocker: None,
            },
        ),
        event(
            "4",
            150,
            Payload::ClaimReleased {
                claim_id: "cl".into(),
            },
        ),
    ];
    let durations = stage_durations(&events);
    assert_eq!(durations.get("implementing"), Some(&120));
    assert_eq!(durations.get("verifying"), Some(&30));
}

#[test]
fn unreleased_stage_is_bounded_by_claim_expiry() {
    let events = vec![
        event(
            "1",
            0,
            Payload::ClaimSet {
                claim_id: "cl".into(),
                ttl_seconds: 100,
                stage_budgets: Default::default(),
                displaced: None,
            },
        ),
        event(
            "2",
            0,
            Payload::StageSet {
                claim_id: "cl".into(),
                stage: ClaimStage::Implementing,
                note: None,
                blocker: None,
            },
        ),
    ];
    // No release: implementing runs until expiry (100s), not forever.
    assert_eq!(stage_durations(&events).get("implementing"), Some(&100));
}

#[test]
fn review_latency_measures_first_verdict_after_its_snapshot() {
    let events = vec![
        event(
            "1",
            0,
            Payload::PatchsetAdded {
                replayed_identical_from: None,
                budget_raise_ids: Vec::new(),
                patchset_id: "ps-01".into(),
                base: "b".into(),
                head: "h".into(),
                merge_base: None,
                brief_ref: None,
                author_name: None,
                author_email: None,
                committer_name: None,
                committer_email: None,
                contributors: Vec::new(),
                inherited_authors: Vec::new(),
                claim_id: None,
                claim_actor: None,
                journal_refs: Vec::new(),
                thread: None,
                candidate: None,
                rebase_started_at: None,
                footprint: None,
            },
        ),
        event(
            "2",
            45,
            Payload::VerdictRecorded {
                basis: Default::default(),
                tiebreak_reviewer: None,
                tiebreak_target: None,
                dispositions: Vec::new(),
                receipt: None,
                forge_frontier: None,
                forge_sources: Vec::new(),
                patchset_id: "ps-01".into(),
                verdict: Verdict::Approved,
                authority_observed: None,
                causes: Vec::new(),
                body: None,
                findings: Vec::new(),
                relation: None,
                provisional: None,
            },
        ),
    ];
    assert_eq!(review_latency(&events), Some(45));
}

#[test]
fn gate_runs_exclude_attested_and_untimed_evidence() {
    let timed = event(
        "1",
        0,
        Payload::VerificationRecorded {
            declaration: None,
            timeout_seconds: None,
            tree: None,
            against_target: None,
            target_revision: None,
            landing: None,
            tested_tree: None,
            worktree_dirty: None,
            worktree_dirty_tracked: None,
            worktree_dirty_untracked: None,
            tree_moved: false,
            gate: Some("build".into()),
            command: "cargo build".into(),
            revision: "h".into(),
            result: VerifyResult::Pass,
            exit_code: Some(0),
            duration_ms: Some(5000),
            timing: Default::default(),
            output_tail: None,
            output_artifact: None,
            timed_out: false,
            hostname: "host".into(),
            attested: false,
            run_id: None,
            probe: None,
            runner: None,
            environment: None,
            note: None,
            falsification: None,
            falsification_inferred: None,
        },
    );
    let attested = event(
        "2",
        0,
        Payload::VerificationRecorded {
            declaration: None,
            timeout_seconds: None,
            tree: None,
            against_target: None,
            target_revision: None,
            landing: None,
            tested_tree: None,
            worktree_dirty: None,
            worktree_dirty_tracked: None,
            worktree_dirty_untracked: None,
            tree_moved: false,
            gate: Some("test".into()),
            command: "cargo test".into(),
            revision: "h".into(),
            result: VerifyResult::Pass,
            exit_code: None,
            duration_ms: None,
            timing: Default::default(),
            output_tail: None,
            output_artifact: None,
            timed_out: false,
            hostname: "host".into(),
            attested: true,
            run_id: None,
            probe: None,
            runner: Some("external".into()),
            environment: None,
            note: None,
            falsification: None,
            falsification_inferred: None,
        },
    );
    let runs = observed_gate_runs(&[timed, attested]);
    assert_eq!(runs, vec![("build".to_string(), 5)]);
}

#[test]
fn wall_time_spans_open_to_integrated() {
    let events = vec![
        event(
            "1",
            0,
            Payload::ChangeOpened {
                milestone_review_rounds: None,
                review_rounds: None,
                review_rounds_unlimited: false,
                final_round_max_lines: None,
                milestone_final_round_max_lines: None,
                dangerous: false,
                slug: "feat".into(),
                title: "t".into(),
                profile: "local".into(),
                target_branch: "master".into(),
                branch: "arc/feat".into(),
                base: "b".into(),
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
        ),
        event(
            "2",
            3600,
            Payload::ChangeClosed {
                outcome: Closure::Integrated,
                integrated_commit: Some("m".into()),
                superseded_by: None,
            },
        ),
    ];
    assert_eq!(wall_time(&events), Some(3600));
}

fn patchset(id: &str, seconds: i64, patchset_id: &str, base: &str) -> Event {
    rebased_patchset(id, seconds, patchset_id, base, None)
}

fn at(seconds: i64) -> DateTime<Utc> {
    DateTime::<Utc>::from_timestamp(1_000_000 + seconds, 0).unwrap()
}

fn rebased_patchset(
    id: &str,
    seconds: i64,
    patchset_id: &str,
    base: &str,
    rebase_started: Option<i64>,
) -> Event {
    event(
        id,
        seconds,
        Payload::PatchsetAdded {
            replayed_identical_from: None,
            budget_raise_ids: Vec::new(),
            patchset_id: patchset_id.into(),
            base: base.into(),
            head: "h".into(),
            merge_base: None,
            brief_ref: None,
            author_name: None,
            author_email: None,
            committer_name: None,
            committer_email: None,
            contributors: Vec::new(),
            inherited_authors: Vec::new(),
            claim_id: None,
            claim_actor: None,
            journal_refs: Vec::new(),
            thread: None,
            candidate: None,
            rebase_started_at: rebase_started.map(at),
            footprint: None,
        },
    )
}

fn gate_run(id: &str, seconds: i64, gate: &str, duration_seconds: u64) -> Event {
    event(
        id,
        seconds,
        Payload::VerificationRecorded {
            declaration: None,
            timeout_seconds: None,
            tree: None,
            against_target: None,
            target_revision: None,
            landing: None,
            tested_tree: Some("t".into()),
            worktree_dirty: Some(false),
            worktree_dirty_tracked: None,
            worktree_dirty_untracked: None,
            tree_moved: false,
            gate: Some(gate.into()),
            command: format!("run {gate}"),
            revision: "h".into(),
            result: VerifyResult::Pass,
            exit_code: Some(0),
            duration_ms: Some(duration_seconds * 1000),
            timing: Default::default(),
            output_tail: None,
            output_artifact: None,
            timed_out: false,
            hostname: "host".into(),
            attested: false,
            run_id: None,
            probe: None,
            runner: None,
            environment: None,
            note: None,
            falsification: None,
            falsification_inferred: None,
        },
    )
}

fn reuse(id: &str, seconds: i64, gate: &str, evidence: &str) -> Event {
    event(
        id,
        seconds,
        Payload::VerificationReused {
            run_id: "run".into(),
            gate: gate.into(),
            revision: "h".into(),
            tree: None,
            evidence_event_id: evidence.into(),
            delta: None,
        },
    )
}

fn integrated(id: &str, seconds: i64, patchset_id: &str) -> Event {
    integrated_from(id, seconds, patchset_id, None)
}

fn integrated_from(
    id: &str,
    seconds: i64,
    patchset_id: &str,
    integrate_started: Option<i64>,
) -> Event {
    event(
        id,
        seconds,
        Payload::ChangeIntegrated {
            authority_grant_event_id: None,
            provisional_resolutions: Vec::new(),
            integrated_commit: "m".into(),
            source_patchset_id: patchset_id.into(),
            source_head: "h".into(),
            target_branch: "master".into(),
            target_before: "b".into(),
            authorization: None,
            already_contained: false,
            shape: None,
            started_at: integrate_started.map(at),
            landing: None,
            stage_timings: None,
        },
    )
}

/// Claim: gates, waiting and integration partition the round trip, with
/// concurrent gate runs counted once and a run that began before the
/// window counted only inside it. Rejects summing each run's duration,
/// which charges three parallel 200-second runs as 600 seconds of a
/// 220-second landing.
#[test]
fn landing_phases_sum_to_the_round_trip() {
    let events = vec![
        gate_run("0", -50, "build", 10),
        patchset("1", 0, "ps-01", "b"),
        // Started 30 seconds before the window opened.
        gate_run("2", 20, "build", 50),
        gate_run("3", 210, "lint", 200),
        gate_run("4", 210, "test", 200),
        gate_run("5", 210, "doc", 200),
        integrated("6", 220, "ps-01"),
    ];
    let landing = landing("c", "s", &events).expect("an integrated change lands");
    assert_eq!(landing.round_trip_seconds, 220);
    assert_eq!(landing.gate_seconds, 210, "[0,20] and [10,210] cover 210s");
    assert_eq!(landing.integration_seconds, 10);
    assert_eq!(landing.waiting_seconds, 0);
    assert_eq!(
        landing.gate_seconds + landing.waiting_seconds + landing.integration_seconds,
        landing.round_trip_seconds
    );
    assert_eq!(landing.gates.get("build"), Some(&20));
    assert_eq!(landing.gates.get("test"), Some(&200));
    assert_eq!(landing.gate_runs, 4);
    assert_eq!(landing.dominant_phase, "gates");
}

/// Claim: a reused gate costs the landing nothing; its evidence's run
/// time belongs to the landing that ran it. Rejects charging every run on
/// the change, which bills this landing the 100 seconds an earlier
/// patchset's build took.
#[test]
fn a_reused_gate_counts_zero_seconds() {
    let events = vec![
        patchset("1", 0, "ps-01", "b"),
        gate_run("2", 100, "build", 100),
        patchset("3", 200, "ps-02", "b"),
        reuse("4", 210, "build", "2"),
        integrated("5", 220, "ps-02"),
    ];
    let landing = landing("c", "s", &events).expect("an integrated change lands");
    assert_eq!(landing.reused, 1);
    assert_eq!(landing.gate_seconds, 0);
    assert!(landing.gates.is_empty(), "{:?}", landing.gates);
    assert_eq!(landing.gate_runs, 0);
    assert_eq!(landing.round_trip_seconds, 20);
    assert_eq!(landing.waiting_seconds, 10);
    assert_eq!(landing.integration_seconds, 10);
    assert!(!landing.rebased);
}

/// Claim: a change integrated twice reports the landing of its last
/// integration, from the patchset that integration names. Rejects the
/// first integration event, which reports the 100-second landing of
/// `ps-01`, and the change's first patchset, which spans the whole change.
#[test]
fn a_change_integrated_twice_reports_its_final_landing() {
    let events = vec![
        patchset("1", 0, "ps-01", "b"),
        integrated("2", 100, "ps-01"),
        patchset("3", 1000, "ps-02", "b2"),
        gate_run("4", 1050, "build", 30),
        integrated("5", 1150, "ps-02"),
    ];
    let landing = landing("c", "s", &events).expect("an integrated change lands");
    assert_eq!(landing.integration_event_id, "5");
    assert_eq!(landing.patchset_id, "ps-02");
    assert_eq!(landing.start_event_id, "3");
    assert_eq!(landing.round_trip_seconds, 150);
    assert_eq!(landing.gate_seconds, 30);
    assert_eq!(landing.integration_seconds, 100);
    assert_eq!(landing.waiting_seconds, 20);
    assert_eq!(landing.dominant_phase, "integration");
    assert!(landing.rebased, "ps-02 moved its base from b to b2");
}

/// Claim: a patchset recorded by `arc rebase` opens the window at the
/// rebase's recorded start and reports the replay as its own phase.
/// Rejects opening the window at the patchset, which drops the 40-second
/// replay from the round trip and reports no rebase phase.
#[test]
fn a_recorded_rebase_start_times_the_rebase_phase() {
    let events = vec![
        patchset("1", 0, "ps-01", "b"),
        rebased_patchset("2", 100, "ps-02", "b2", Some(60)),
        gate_run("3", 130, "build", 30),
        integrated("4", 150, "ps-02"),
    ];
    let landing = landing("c", "s", &events).expect("an integrated change lands");
    assert_eq!(landing.rebase_seconds, Some(40));
    assert_eq!(landing.round_trip_seconds, 90);
    assert_eq!(landing.gate_seconds, 30);
    assert_eq!(landing.integration_seconds, 20);
    assert_eq!(landing.waiting_seconds, 0);
    assert_eq!(landing.dominant_phase, "rebase");
    assert!(landing.rebased);
}

/// Claim: an integration event that records when `arc land` started
/// times the integration phase from that start, so the wait before the
/// command was invoked counts as waiting. Rejects timing it from the last
/// event before the integration, which charges the 300 seconds between
/// the verdict and the command to integration.
#[test]
fn a_recorded_integrate_start_separates_the_wait_before_it() {
    let events = vec![
        patchset("1", 0, "ps-01", "b"),
        gate_run("2", 30, "build", 30),
        integrated_from("3", 340, "ps-01", Some(330)),
    ];
    let landing = landing("c", "s", &events).expect("an integrated change lands");
    assert_eq!(landing.integration_seconds, 10);
    assert_eq!(landing.integration_start, "recorded");
    assert_eq!(landing.waiting_seconds, 300);
    assert_eq!(landing.gate_seconds, 30);
    assert_eq!(landing.round_trip_seconds, 340);
    assert_eq!(landing.rebase_seconds, None);
}

/// Claim: a landing whose events record neither start reads exactly as
/// the derivation without them: the window opens at the patchset and
/// integration opens at the last event before it. Rejects treating an
/// absent start as the window's opening, which charges the whole landing
/// to integration.
#[test]
fn a_landing_without_recorded_starts_keeps_the_derived_phases() {
    let events = vec![
        patchset("1", 0, "ps-01", "b"),
        gate_run("2", 30, "build", 30),
        integrated("3", 340, "ps-01"),
    ];
    let landing = landing("c", "s", &events).expect("an integrated change lands");
    assert_eq!(landing.integration_start, "last-event");
    assert_eq!(landing.rebase_seconds, None);
    assert_eq!(landing.round_trip_seconds, 340);
    assert_eq!(landing.gate_seconds, 30);
    assert_eq!(landing.integration_seconds, 310);
    assert_eq!(landing.waiting_seconds, 0);
}

/// Claim: only an integration makes a landing. Rejects a zero-length row
/// for a change that was snapshotted and verified but never integrated.
/// Claim: a landing names the slot its change leased, so a kept checkout
/// reads apart from an ordinary one; a change that leased none names
/// nothing. Rejects a round trip that cannot tell the two apart.
#[test]
fn a_landing_names_the_slot_its_change_leased() {
    let leased = event(
        "0",
        -10,
        Payload::SlotLeased {
            root: "/pool".into(),
            slot: "slot-02".into(),
            path: "/pool/slot-02".into(),
            token: "t".into(),
        },
    );
    let mut events = vec![
        leased,
        patchset("1", 0, "ps-01", "b"),
        integrated("2", 20, "ps-01"),
    ];
    let landing = landing("c", "s", &events).expect("an integrated change lands");
    assert_eq!(landing.slot.as_deref(), Some("slot-02"));
    events.remove(0);
    let landing = landing_without_slot(&events);
    assert_eq!(landing, None, "a change without a lease named a slot");
}

fn landing_without_slot(events: &[Event]) -> Option<String> {
    landing("c", "s", events).and_then(|landing| landing.slot)
}

#[test]
fn an_unintegrated_change_has_no_round_trip() {
    let events = vec![
        patchset("1", 0, "ps-01", "b"),
        gate_run("2", 100, "build", 100),
    ];
    assert_eq!(landing("c", "s", &events), None);
}

#[test]
fn round_up_clean_snaps_to_ladder() {
    assert_eq!(round_up_clean(10), 30);
    assert_eq!(round_up_clean(65), 120);
    assert_eq!(round_up_clean(500), 600);
    assert_eq!(round_up_clean(90_000), 172_800);
}

#[test]
fn nearest_rank_picks_expected_samples() {
    let sorted = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10];
    assert_eq!(nearest_rank(&sorted, 0.5), 5);
    assert_eq!(nearest_rank(&sorted, 0.9), 9);
}

fn opened_event(id: &str, change_id: &str) -> Event {
    let mut ev = event(
        id,
        0,
        Payload::ChangeOpened {
            milestone_review_rounds: None,
            review_rounds: None,
            review_rounds_unlimited: false,
            final_round_max_lines: None,
            milestone_final_round_max_lines: None,
            dangerous: false,
            slug: change_id.into(),
            title: change_id.into(),
            profile: "local".into(),
            target_branch: "master".into(),
            branch: format!("arc/{change_id}"),
            base: "b".into(),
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
    );
    ev.change_id = change_id.into();
    ev
}

fn with_identity(
    mut ev: Event,
    actor: &str,
    on_behalf_of: Option<&str>,
    harness: Option<&str>,
    model: Option<&str>,
    model_source: Option<ModelSource>,
) -> Event {
    ev.actor = actor.into();
    ev.on_behalf_of = on_behalf_of.map(str::to_string);
    ev.harness = harness.map(str::to_string);
    ev.model = model.map(str::to_string);
    ev.model_provenance.model_source = model_source;
    ev
}

fn ps_event(id: &str, seconds: i64, patchset_id: &str, head: &str) -> Event {
    event(
        id,
        seconds,
        Payload::PatchsetAdded {
            replayed_identical_from: None,
            budget_raise_ids: Vec::new(),
            patchset_id: patchset_id.into(),
            base: "b".into(),
            head: head.into(),
            merge_base: None,
            brief_ref: None,
            author_name: None,
            author_email: None,
            committer_name: None,
            committer_email: None,
            contributors: Vec::new(),
            inherited_authors: Vec::new(),
            claim_id: None,
            claim_actor: None,
            journal_refs: Vec::new(),
            thread: None,
            candidate: None,
            rebase_started_at: None,
            footprint: None,
        },
    )
}

fn verdict_event(id: &str, seconds: i64, patchset_id: &str, verdict: Verdict) -> Event {
    event(
        id,
        seconds,
        Payload::VerdictRecorded {
            basis: Default::default(),
            tiebreak_reviewer: None,
            tiebreak_target: None,
            dispositions: Vec::new(),
            receipt: None,
            forge_frontier: None,
            forge_sources: Vec::new(),
            patchset_id: patchset_id.into(),
            verdict,
            authority_observed: None,
            causes: Vec::new(),
            body: None,
            findings: Vec::new(),
            relation: None,
            provisional: None,
        },
    )
}

fn change_tuple(change_id: &str, events: Vec<Event>) -> (String, ChangeState, Vec<Event>) {
    let state = crate::state::reduce(&events).expect("fixture events reduce");
    (change_id.to_string(), state, events)
}

#[test]
fn by_model_groups_canonical_coordinates_and_keeps_labels_separate() {
    let uuid_a = "01a1a5a7-08d2-7662-a98a-92deffb9a8ae";
    let uuid_b = "01a151ac-d0b4-7fe3-b00b-85d628eb83d3";
    let uuid_c = "01a0ff27-edd0-7722-8810-5f7aca8afe6c";

    let c1 = change_tuple(
        "c1",
        vec![
            with_identity(
                opened_event("1", "c1"),
                "lead",
                None,
                Some("codex"),
                Some("gpt-6.1-sol#xhigh"),
                Some(ModelSource::Resolved),
            ),
            with_identity(
                ps_event("2", 10, "ps-01", "h1"),
                "lead",
                Some("codex:gpt-6.1-sol#xhigh"),
                Some("claude"),
                Some("claude-opus-5-5#high"),
                Some(ModelSource::Resolved),
            ),
            with_identity(
                verdict_event("3", 20, "ps-01", Verdict::Approved),
                "lead",
                Some(&format!("codex:{uuid_a}:gpt-6.1-sol#xhigh (reviewer)")),
                Some("claude"),
                Some("claude-opus-5-5#high"),
                Some(ModelSource::Resolved),
            ),
            with_identity(
                verdict_event("4", 25, "ps-01", Verdict::Approved),
                "lead",
                Some(&format!("codex:{uuid_c}")),
                Some("claude"),
                Some("gpt-6.1-sol#xhigh"),
                Some(ModelSource::Flag),
            ),
            // Bare session id with invoker-resolved model stays separate
            // and must never borrow the invoker's Claude model.
            with_identity(
                verdict_event("5", 30, "ps-01", Verdict::Approved),
                "lead",
                Some(&format!("codex:{uuid_b}")),
                Some("claude"),
                Some("claude-opus-5-5#high"),
                Some(ModelSource::Resolved),
            ),
            // Label-only subjects stay separate verbatim.
            with_identity(
                verdict_event("6", 35, "ps-01", Verdict::Approved),
                "lead",
                Some("codex-sol"),
                Some("claude"),
                Some("claude-opus-5-5#high"),
                Some(ModelSource::Resolved),
            ),
            with_identity(
                verdict_event("7", 40, "ps-01", Verdict::Approved),
                "lead",
                Some("Codex Sol Reviewer"),
                Some("claude"),
                Some("claude-opus-5-5#high"),
                Some(ModelSource::Resolved),
            ),
            with_identity(
                verdict_event("8", 45, "ps-01", Verdict::Approved),
                "lead",
                Some("gpt-6.1-sol#xhigh"),
                Some("claude"),
                Some("claude-opus-5-5#high"),
                Some(ModelSource::Resolved),
            ),
            // Non-delegated event with no model stays unattributed.
            with_identity(
                integrated("9", 50, "ps-01"),
                "Lucas Gabriel",
                None,
                Some("claude"),
                None,
                None,
            ),
        ],
    );

    let rows = summarize_by_model(&[c1]);
    let by_id: BTreeMap<&str, &ModelStats> =
        rows.iter().map(|r| (r.identity.as_str(), r)).collect();

    // Canonical coordinate combines non-delegated harness:model, direct
    // on_behalf_of coordinate, session:model subject, and bare session with
    // explicit --model flag.
    let sol = by_id["codex:gpt-6.1-sol#xhigh"];
    assert_eq!(sol.identity_kind, "coordinate");
    assert_eq!(sol.changes, 1);
    assert_eq!(sol.patchsets, 1);
    assert_eq!(sol.verdicts, 2);

    // Label-only and bare-session rows remain distinct, never merged.
    for label in [
        "codex-sol",
        "Codex Sol Reviewer",
        "gpt-6.1-sol#xhigh",
        &format!("codex:{uuid_b}"),
    ] {
        let row = by_id[label];
        assert_eq!(row.identity_kind, "label", "{label}");
        assert_eq!(row.verdicts, 1, "{label}");
    }

    // Invoker's Claude model was never attributed to delegated events.
    assert!(!by_id.contains_key("claude:claude-opus-5-5#high"));

    let unattr = by_id[UNATTRIBUTED];
    assert_eq!(unattr.identity_kind, "unattributed");
    assert_eq!(unattr.changes, 1);
}

#[test]
fn by_model_rates_exclude_open_closed_and_superseded_as_specified() {
    let model = |ev: Event| {
        with_identity(
            ev,
            "exec",
            None,
            Some("codex"),
            Some("gpt-6.1-sol#xhigh"),
            Some(ModelSource::Resolved),
        )
    };
    let reviewer = |ev: Event| {
        with_identity(
            ev,
            "rev",
            None,
            Some("claude"),
            Some("claude-opus-5-5#high"),
            Some(ModelSource::Resolved),
        )
    };

    // c1: integrated, ps-01 approved on first pass.
    let c1 = change_tuple(
        "c1",
        vec![
            model(opened_event("1", "c1")),
            model(ps_event("2", 10, "ps-01", "h1")),
            reviewer(verdict_event("3", 20, "ps-01", Verdict::Approved)),
            model(integrated("4", 30, "ps-01")),
        ],
    );
    // c2: integrated after 1 rework round (NOT first-pass approved).
    let c2 = change_tuple(
        "c2",
        vec![
            model(opened_event("1", "c2")),
            model(ps_event("2", 10, "ps-01", "h1")),
            reviewer(verdict_event("3", 20, "ps-01", Verdict::ChangesRequested)),
            model(ps_event("4", 30, "ps-02", "h2")),
            reviewer(verdict_event("5", 40, "ps-02", Verdict::Approved)),
            model(integrated("6", 50, "ps-02")),
        ],
    );
    // c3: abandoned after changes requested.
    let c3 = change_tuple(
        "c3",
        vec![
            model(opened_event("1", "c3")),
            model(ps_event("2", 10, "ps-01", "h1")),
            reviewer(verdict_event("3", 20, "ps-01", Verdict::ChangesRequested)),
            model(event(
                "4",
                30,
                Payload::ChangeClosed {
                    outcome: Closure::Abandoned,
                    integrated_commit: None,
                    superseded_by: None,
                },
            )),
        ],
    );
    // c4: closed (asserted integration, no arc merge) with ps-01 approved.
    let c4 = change_tuple(
        "c4",
        vec![
            model(opened_event("1", "c4")),
            model(ps_event("2", 10, "ps-01", "h1")),
            reviewer(verdict_event("3", 20, "ps-01", Verdict::Approved)),
            model(event(
                "4",
                30,
                Payload::IntegrationAsserted {
                    integrated_commit: "m".into(),
                    source_patchset_id: "ps-01".into(),
                    source_head: "h1".into(),
                    target_branch: "master".into(),
                    target_before: Some("b".into()),
                    external_reference: None,
                    correspondence: Vec::new(),
                },
            )),
        ],
    );
    // c5: superseded without approval.
    let c5 = change_tuple(
        "c5",
        vec![
            model(opened_event("1", "c5")),
            model(ps_event("2", 10, "ps-01", "h1")),
            model(event(
                "3",
                20,
                Payload::ChangeClosed {
                    outcome: Closure::Superseded,
                    integrated_commit: None,
                    superseded_by: Some("c1".into()),
                },
            )),
        ],
    );
    // c6: open with ps-01 approved — excluded from both rates.
    let c6 = change_tuple(
        "c6",
        vec![
            model(opened_event("1", "c6")),
            model(ps_event("2", 10, "ps-01", "h1")),
            reviewer(verdict_event("3", 20, "ps-01", Verdict::Approved)),
        ],
    );
    // c7: open-only model — both rates must be None (0/0).
    let c7 = change_tuple(
        "c7",
        vec![
            with_identity(
                opened_event("1", "c7"),
                "exec",
                None,
                Some("antigravity"),
                Some("gemini-4-neon#high"),
                Some(ModelSource::Resolved),
            ),
            with_identity(
                ps_event("2", 10, "ps-01", "h1"),
                "exec",
                None,
                Some("antigravity"),
                Some("gemini-4-neon#high"),
                Some(ModelSource::Resolved),
            ),
        ],
    );

    let rows = summarize_by_model(&[c1, c2, c3, c4, c5, c6, c7]);
    let by_id: BTreeMap<&str, &ModelStats> =
        rows.iter().map(|r| (r.identity.as_str(), r)).collect();

    let sol = by_id["codex:gpt-6.1-sol#xhigh"];
    assert_eq!(sol.changes, 6);
    assert_eq!(
        sol.changes_by_state,
        ChangesByState {
            integrated: 2,
            abandoned: 1,
            closed: 1,
            superseded: 1,
            open: 1,
        }
    );
    // Land rate: 2 integrated / (2 integrated + 1 abandoned) = 2/3.
    assert_eq!(sol.land_rate.count, 2);
    assert_eq!(sol.land_rate.of, 3);
    assert!((sol.land_rate.rate.unwrap() - (2.0 / 3.0)).abs() < 1e-12);
    // First-patchset approval: closed-out changes are c1..=c5 (5 changes);
    // c1 and c4 had ps-01 approved without rework (c6 is open, excluded).
    assert_eq!(sol.first_patchset_approval.count, 2);
    assert_eq!(sol.first_patchset_approval.of, 5);
    assert!((sol.first_patchset_approval.rate.unwrap() - 0.4).abs() < 1e-12);
    assert_eq!(sol.patchsets, 7);
    assert_eq!(sol.rework_rounds_caused, 1);

    let gem = by_id["antigravity:gemini-4-neon#high"];
    assert_eq!(gem.changes, 1);
    assert_eq!(gem.changes_by_state.open, 1);
    assert_eq!(gem.land_rate, Rate::new(0, 0));
    assert_eq!(gem.first_patchset_approval, Rate::new(0, 0));
    assert_eq!(format_rate(&gem.land_rate), "   n/a (0/0)");
}

#[test]
fn by_model_patchset_contributors_credit_authors_not_recording_lead() {
    let mut ps = with_identity(
        ps_event("2", 10, "ps-01", "h1"),
        "opus-lead",
        None,
        Some("claude"),
        Some("claude-opus-5-5#high"),
        Some(ModelSource::Resolved),
    );
    if let Payload::PatchsetAdded {
        ref mut contributors,
        ref mut inherited_authors,
        ..
    } = ps.payload
    {
        contributors.push("codex:01a1d771-d401-7bd0-8b41-dd9ce2d9410a".into());
        inherited_authors.push(DebtIdentity::new(
            "codex:01a1d771-d401-7bd0-8b41-dd9ce2d9410a".into(),
            None,
            Some("codex".into()),
            Some("gpt-6.1-sol#xhigh".into()),
            Some("01a1d771-d401-7bd0-8b41-dd9ce2d9410a".into()),
        ));
    }

    let c1 = change_tuple(
        "c1",
        vec![
            with_identity(opened_event("1", "c1"), "opus-lead", None, None, None, None),
            ps,
            with_identity(
                verdict_event("3", 20, "ps-01", Verdict::Approved),
                "opus-lead",
                None,
                None,
                None,
                None,
            ),
            with_identity(
                integrated("4", 30, "ps-01"),
                "opus-lead",
                None,
                None,
                None,
                None,
            ),
        ],
    );

    let rows = summarize_by_model(&[c1]);
    let by_id: BTreeMap<&str, &ModelStats> =
        rows.iter().map(|r| (r.identity.as_str(), r)).collect();

    assert!(!by_id.contains_key("claude:claude-opus-5-5#high"));
    let sol = by_id["codex:gpt-6.1-sol#xhigh"];
    assert_eq!(sol.identity_kind, "coordinate");
    assert_eq!(sol.patchsets, 1);
    assert_eq!(sol.changes_by_state.integrated, 1);
    assert_eq!(sol.land_rate, Rate::new(1, 1));
    assert_eq!(sol.first_patchset_approval, Rate::new(1, 1));
}

#[test]
fn by_model_does_not_replace_unrelated_contributor_with_delegated_model() {
    let uuid = "01a1d771-d401-7bd0-8b41-dd9ce2d9410a";
    let session_contrib = format!("codex:{uuid}");
    let mut ps = with_identity(
        ps_event("2", 10, "ps-01", "h1"),
        "lead",
        Some("codex:gpt-guess#high"),
        Some("claude"),
        None,
        None,
    );
    if let Payload::PatchsetAdded {
        ref mut contributors,
        ..
    } = ps.payload
    {
        contributors.push(session_contrib.clone());
    }

    let c1 = change_tuple(
        "c1",
        vec![
            with_identity(opened_event("1", "c1"), "lead", None, None, None, None),
            ps,
        ],
    );

    let rows = summarize_by_model(&[c1]);
    let by_id: BTreeMap<&str, &ModelStats> =
        rows.iter().map(|r| (r.identity.as_str(), r)).collect();

    assert!(!by_id.contains_key("codex:gpt-guess#high"));
    let row = by_id[session_contrib.as_str()];
    assert_eq!(row.identity_kind, "label");
    assert_eq!(row.patchsets, 1);
}

#[test]
fn by_model_applies_flag_model_to_exact_session_contributor_on_shared_patchset() {
    let uuid = "01a1d771-d401-7bd0-8b41-dd9ce2d9410a";
    let session_contrib = format!("codex:{uuid}");
    let mut ps = with_identity(
        ps_event("2", 10, "ps-01", "h1"),
        "lead",
        Some(&session_contrib),
        Some("claude"),
        Some("gpt-flag#high"),
        Some(ModelSource::Flag),
    );
    if let Payload::PatchsetAdded {
        ref mut contributors,
        ..
    } = ps.payload
    {
        contributors.push(session_contrib.clone());
        contributors.push("other".into());
    }

    let c1 = change_tuple(
        "c1",
        vec![
            with_identity(opened_event("1", "c1"), "lead", None, None, None, None),
            ps,
        ],
    );

    let rows = summarize_by_model(&[c1]);
    let by_id: BTreeMap<&str, &ModelStats> =
        rows.iter().map(|r| (r.identity.as_str(), r)).collect();

    let flagged = by_id["codex:gpt-flag#high"];
    assert_eq!(flagged.identity_kind, "coordinate");
    assert_eq!(flagged.patchsets, 1);
    let other = by_id["other"];
    assert_eq!(other.identity_kind, "label");
    assert_eq!(other.patchsets, 1);
    assert!(!by_id.contains_key(session_contrib.as_str()));
}

#[test]
fn by_model_never_pairs_delegated_subject_model_with_recorder_harness() {
    let uuid = "01a1d771-d401-7bd0-8b41-dd9ce2d9410a";
    let obo = format!("codex:{uuid}:gpt-test#high");
    let mut ps = with_identity(
        ps_event("2", 10, "ps-01", "h1"),
        "lead",
        Some(&obo),
        Some("claude"),
        Some("gpt-test#high"),
        Some(ModelSource::Flag),
    );
    if let Payload::PatchsetAdded {
        ref mut contributors,
        ..
    } = ps.payload
    {
        contributors.push("lead".into());
        contributors.push("other".into());
    }

    let c1 = change_tuple(
        "c1",
        vec![
            with_identity(opened_event("1", "c1"), "lead", None, None, None, None),
            ps,
        ],
    );

    let rows = summarize_by_model(&[c1]);
    let by_id: BTreeMap<&str, &ModelStats> =
        rows.iter().map(|r| (r.identity.as_str(), r)).collect();

    assert!(!by_id.contains_key("claude:gpt-test#high"));
    assert_eq!(by_id["lead"].identity_kind, "label");
    assert_eq!(by_id["lead"].patchsets, 1);
    assert_eq!(by_id["other"].identity_kind, "label");
    assert_eq!(by_id["other"].patchsets, 1);
}

#[test]
fn by_model_normalizes_session_form_contributor_coordinates() {
    let uuid = "01a1d771-d401-7bd0-8b41-dd9ce2d9410a";
    let session_coord = format!("codex:{uuid}:gpt-contributor#high");
    let mut ps = with_identity(
        ps_event("2", 10, "ps-01", "h1"),
        "lead",
        None,
        Some("claude"),
        None,
        None,
    );
    if let Payload::PatchsetAdded {
        ref mut contributors,
        ..
    } = ps.payload
    {
        contributors.push(session_coord.clone());
    }

    let c1 = change_tuple(
        "c1",
        vec![
            with_identity(opened_event("1", "c1"), "lead", None, None, None, None),
            ps,
        ],
    );

    let rows = summarize_by_model(&[c1]);
    let by_id: BTreeMap<&str, &ModelStats> =
        rows.iter().map(|r| (r.identity.as_str(), r)).collect();

    assert!(!by_id.contains_key(session_coord.as_str()));
    let row = by_id["codex:gpt-contributor#high"];
    assert_eq!(row.identity_kind, "coordinate");
    assert_eq!(row.patchsets, 1);
}

#[test]
fn by_model_excludes_reworked_ps01_from_first_patchset_approval_even_after_earlier_approval() {
    let model = |ev: Event| {
        with_identity(
            ev,
            "exec",
            None,
            Some("codex"),
            Some("gpt-6.1-sol#xhigh"),
            Some(ModelSource::Resolved),
        )
    };
    let rev_a = |ev: Event| {
        with_identity(
            ev,
            "rev-a",
            None,
            Some("claude"),
            Some("claude-opus-5-5#high"),
            Some(ModelSource::Resolved),
        )
    };
    let rev_b = |ev: Event| {
        with_identity(
            ev,
            "rev-b",
            None,
            Some("claude"),
            Some("claude-opus-5-5#xhigh"),
            Some(ModelSource::Resolved),
        )
    };

    let c1 = change_tuple(
        "c1",
        vec![
            model(opened_event("1", "c1")),
            model(ps_event("2", 10, "ps-01", "h1")),
            rev_a(verdict_event("3", 20, "ps-01", Verdict::Approved)),
            rev_b(verdict_event("4", 30, "ps-01", Verdict::ChangesRequested)),
            model(ps_event("5", 40, "ps-02", "h2")),
            rev_b(verdict_event("6", 50, "ps-02", Verdict::Approved)),
            model(event(
                "7",
                60,
                Payload::ChangeClosed {
                    outcome: Closure::Abandoned,
                    integrated_commit: None,
                    superseded_by: None,
                },
            )),
        ],
    );

    let rows = summarize_by_model(&[c1]);
    let by_id: BTreeMap<&str, &ModelStats> =
        rows.iter().map(|r| (r.identity.as_str(), r)).collect();

    let sol = by_id["codex:gpt-6.1-sol#xhigh"];
    assert_eq!(sol.rework_rounds_caused, 1);
    assert_eq!(sol.first_patchset_approval, Rate::new(0, 1));
}

#[test]
fn by_model_preserves_whitespace_distinct_labels_verbatim() {
    let c1 = change_tuple(
        "c1",
        vec![
            with_identity(
                opened_event("1", "c1"),
                "lead",
                Some("  Label  "),
                None,
                None,
                None,
            ),
            with_identity(
                ps_event("2", 10, "ps-01", "h1"),
                "lead",
                Some("Label"),
                None,
                None,
                None,
            ),
        ],
    );

    let rows = summarize_by_model(&[c1]);
    let by_id: BTreeMap<&str, &ModelStats> =
        rows.iter().map(|r| (r.identity.as_str(), r)).collect();

    assert_eq!(by_id["  Label  "].identity_kind, "label");
    assert_eq!(by_id["  Label  "].patchsets, 0);
    assert_eq!(by_id["Label"].identity_kind, "label");
    assert_eq!(by_id["Label"].patchsets, 1);
}

#[test]
fn by_model_clean_rebase_does_not_credit_delegated_model_to_recorder_harness() {
    let uuid = "01a1d771-d401-7bd0-8b41-dd9ce2d9410a";
    let obo = format!("codex:{uuid}:gpt-carry#high");

    let mut ps1 = with_identity(
        ps_event("2", 10, "ps-01", "h1"),
        "lead",
        Some(&obo),
        Some("claude"),
        Some("gpt-carry#high"),
        Some(ModelSource::Flag),
    );
    if let Payload::PatchsetAdded {
        ref mut contributors,
        ..
    } = ps1.payload
    {
        contributors.push("lead".into());
        contributors.push("helper".into());
    }

    // Clean rebase carries `inherited_authors` built from `ps-01`'s
    // `authoring_coordinates`, which paired `lead`'s `claude` harness with
    // the delegated subject's `gpt-carry#high` model.
    let mut ps2 = with_identity(
        ps_event("3", 20, "ps-02", "h2"),
        "lead",
        Some(&obo),
        Some("claude"),
        Some("gpt-carry#high"),
        Some(ModelSource::Flag),
    );
    if let Payload::PatchsetAdded {
        ref mut contributors,
        ref mut inherited_authors,
        ..
    } = ps2.payload
    {
        contributors.push("lead".into());
        contributors.push("helper".into());
        inherited_authors.push(DebtIdentity::new(
            "lead".into(),
            None,
            Some("claude".into()),
            Some("gpt-carry#high".into()),
            Some("s".into()),
        ));
        inherited_authors.push(DebtIdentity::new("helper".into(), None, None, None, None));
    }

    let c1 = change_tuple(
        "c1",
        vec![
            with_identity(opened_event("1", "c1"), "lead", None, None, None, None),
            ps1,
            ps2,
        ],
    );

    let rows = summarize_by_model(&[c1]);
    let by_id: BTreeMap<&str, &ModelStats> =
        rows.iter().map(|r| (r.identity.as_str(), r)).collect();

    assert!(!by_id.contains_key("claude:gpt-carry#high"));
    assert_eq!(by_id["lead"].identity_kind, "label");
    assert_eq!(by_id["lead"].patchsets, 2);
    assert_eq!(by_id["helper"].identity_kind, "label");
    assert_eq!(by_id["helper"].patchsets, 2);
}

#[test]
fn by_model_later_snapshot_reuses_earlier_exact_session_coordinate() {
    let uuid = "01a1d771-d401-7bd0-8b41-dd9ce2d9410a";
    let bare = format!("codex:{uuid}");
    let obo = format!("codex:{uuid}:gpt-repeat#high");

    let mut ps1 = with_identity(
        ps_event("2", 10, "ps-01", "h1"),
        "lead",
        Some(&obo),
        Some("claude"),
        Some("gpt-repeat#high"),
        Some(ModelSource::Flag),
    );
    if let Payload::PatchsetAdded {
        ref mut contributors,
        ..
    } = ps1.payload
    {
        contributors.push(bare.clone());
        contributors.push("helper".into());
    }

    // Second snapshot omits `--on-behalf-of` / `--model`, so snapshot
    // represents the bare first contributor `codex:<uuid>`.
    let mut ps2 = with_identity(
        ps_event("3", 20, "ps-02", "h2"),
        "lead",
        Some(&bare),
        Some("claude"),
        None,
        None,
    );
    if let Payload::PatchsetAdded {
        ref mut contributors,
        ..
    } = ps2.payload
    {
        contributors.push(bare.clone());
        contributors.push("helper".into());
    }

    let c1 = change_tuple(
        "c1",
        vec![
            with_identity(opened_event("1", "c1"), "lead", None, None, None, None),
            ps1,
            ps2,
        ],
    );

    let rows = summarize_by_model(&[c1]);
    let by_id: BTreeMap<&str, &ModelStats> =
        rows.iter().map(|r| (r.identity.as_str(), r)).collect();

    assert!(!by_id.contains_key(bare.as_str()));
    let coord = by_id["codex:gpt-repeat#high"];
    assert_eq!(coord.identity_kind, "coordinate");
    assert_eq!(coord.changes, 1);
    assert_eq!(coord.patchsets, 2);
    let helper = by_id["helper"];
    assert_eq!(helper.identity_kind, "label");
    assert_eq!(helper.changes, 1);
    assert_eq!(helper.patchsets, 2);
}

#[test]
fn by_model_long_clean_rebase_chain_runs_in_linear_time_for_legit_and_poisoned_replays() {
    // 30 legitimate recorder replays — exponential recursion would take
    // minutes/hours; single-pass history completes in milliseconds.
    let mut legit_events = vec![with_identity(
        opened_event("0", "legit"),
        "lead",
        None,
        None,
        None,
        None,
    )];
    let mut ps1 = with_identity(
        ps_event("1", 10, "ps-01", "h1"),
        "lead",
        None,
        Some("claude"),
        Some("claude-probe#high"),
        Some(ModelSource::Flag),
    );
    if let Payload::PatchsetAdded {
        ref mut contributors,
        ..
    } = ps1.payload
    {
        contributors.push("lead".into());
        contributors.push("helper".into());
    }
    legit_events.push(ps1);
    for i in 2..=31 {
        let mut replay = with_identity(
            ps_event(
                &i.to_string(),
                i as i64 * 10,
                &format!("ps-{i:02}"),
                &format!("h{i}"),
            ),
            "lead",
            None,
            Some("claude"),
            None,
            None,
        );
        if let Payload::PatchsetAdded {
            ref mut contributors,
            ref mut inherited_authors,
            ..
        } = replay.payload
        {
            contributors.push("lead".into());
            contributors.push("helper".into());
            inherited_authors.push(DebtIdentity::new(
                "lead".into(),
                None,
                Some("claude".into()),
                Some("claude-probe#high".into()),
                Some("s".into()),
            ));
            inherited_authors.push(DebtIdentity::new("helper".into(), None, None, None, None));
        }
        legit_events.push(replay);
    }

    // 30 delegated-poison replays — must stay linear AND emit no phantom
    // `claude:gpt-carry#high` coordinate.
    let uuid = "01a1d771-d401-7bd0-8b41-dd9ce2d9410a";
    let obo = format!("codex:{uuid}:gpt-carry#high");
    let mut poisoned_events = vec![with_identity(
        opened_event("0", "poisoned"),
        "lead",
        None,
        None,
        None,
        None,
    )];
    let mut p1 = with_identity(
        ps_event("1", 10, "ps-01", "p1"),
        "lead",
        Some(&obo),
        Some("claude"),
        Some("gpt-carry#high"),
        Some(ModelSource::Flag),
    );
    if let Payload::PatchsetAdded {
        ref mut contributors,
        ..
    } = p1.payload
    {
        contributors.push("lead".into());
        contributors.push("helper".into());
    }
    poisoned_events.push(p1);
    for i in 2..=31 {
        let mut replay = with_identity(
            ps_event(
                &i.to_string(),
                i as i64 * 10,
                &format!("ps-{i:02}"),
                &format!("p{i}"),
            ),
            "lead",
            Some(&obo),
            Some("claude"),
            Some("gpt-carry#high"),
            Some(ModelSource::Flag),
        );
        if let Payload::PatchsetAdded {
            ref mut contributors,
            ref mut inherited_authors,
            ..
        } = replay.payload
        {
            contributors.push("lead".into());
            contributors.push("helper".into());
            inherited_authors.push(DebtIdentity::new(
                "lead".into(),
                None,
                Some("claude".into()),
                Some("gpt-carry#high".into()),
                Some("s".into()),
            ));
            inherited_authors.push(DebtIdentity::new("helper".into(), None, None, None, None));
        }
        poisoned_events.push(replay);
    }

    let start = std::time::Instant::now();
    let rows = summarize_by_model(&[
        change_tuple("legit", legit_events),
        change_tuple("poisoned", poisoned_events),
    ]);
    assert!(
        start.elapsed() < std::time::Duration::from_secs(1),
        "rebase chain attribution took {:?}",
        start.elapsed()
    );
    let by_id: BTreeMap<&str, &ModelStats> =
        rows.iter().map(|r| (r.identity.as_str(), r)).collect();

    assert!(!by_id.contains_key("claude:gpt-carry#high"));
    assert_eq!(by_id["claude:claude-probe#high"].patchsets, 31);
    assert_eq!(by_id["lead"].identity_kind, "label");
    assert_eq!(by_id["lead"].patchsets, 31);
    assert_eq!(by_id["helper"].patchsets, 62);
}

#[test]
fn by_model_exact_and_explicit_session_contributors_are_never_masked_by_aliases() {
    let uuid = "01a1d771-d401-7bd0-8b41-dd9ce2d9410a";
    let bare = format!("codex:{uuid}");
    let probe = format!("codex:{uuid}:gpt-probe#high");
    let newer = format!("codex:{uuid}:gpt-new#medium");

    // Case 1: two explicit models sharing one session UUID credit BOTH coordinates.
    let mut ps_two = with_identity(
        ps_event("2", 10, "ps-01", "h1"),
        "lead",
        Some(&probe),
        Some("claude"),
        Some("gpt-probe#high"),
        Some(ModelSource::Flag),
    );
    if let Payload::PatchsetAdded {
        ref mut contributors,
        ..
    } = ps_two.payload
    {
        contributors.push(probe.clone());
        contributors.push(newer.clone());
    }

    // Case 2: bare session followed by explicit session-qualified model
    // resolves to the explicit coordinate without emitting raw labels.
    let mut ps_mixed = with_identity(
        ps_event("2", 10, "ps-01", "h2"),
        "lead",
        Some(&bare),
        Some("claude"),
        None,
        None,
    );
    if let Payload::PatchsetAdded {
        ref mut contributors,
        ..
    } = ps_mixed.payload
    {
        contributors.push(bare.clone());
        contributors.push(probe.clone());
    }

    let rows_two = summarize_by_model(&[change_tuple(
        "c1",
        vec![
            with_identity(opened_event("1", "c1"), "lead", None, None, None, None),
            ps_two,
        ],
    )]);
    let by_id_two: BTreeMap<&str, &ModelStats> =
        rows_two.iter().map(|r| (r.identity.as_str(), r)).collect();
    assert_eq!(
        by_id_two["codex:gpt-probe#high"].identity_kind,
        "coordinate"
    );
    assert_eq!(by_id_two["codex:gpt-probe#high"].patchsets, 1);
    assert_eq!(
        by_id_two["codex:gpt-new#medium"].identity_kind,
        "coordinate"
    );
    assert_eq!(by_id_two["codex:gpt-new#medium"].patchsets, 1);

    let rows_mixed = summarize_by_model(&[change_tuple(
        "c2",
        vec![
            with_identity(opened_event("1", "c2"), "lead", None, None, None, None),
            ps_mixed,
        ],
    )]);
    let by_id_mixed: BTreeMap<&str, &ModelStats> = rows_mixed
        .iter()
        .map(|r| (r.identity.as_str(), r))
        .collect();
    assert!(!by_id_mixed.contains_key(bare.as_str()));
    assert!(!by_id_mixed.contains_key(probe.as_str()));
    assert_eq!(
        by_id_mixed["codex:gpt-probe#high"].identity_kind,
        "coordinate"
    );
    assert_eq!(by_id_mixed["codex:gpt-probe#high"].patchsets, 1);
}

#[test]
fn by_model_preserves_session_ambiguity_after_multi_model_snapshot() {
    let uuid = "01a1d771-d401-7bd0-8b41-dd9ce2d94199";
    let bare = format!("codex:{uuid}");
    let alpha = format!("codex:{uuid}:gpt-alpha#high");
    let beta = format!("codex:{uuid}:gpt-beta#medium");

    for order in [[alpha.clone(), beta.clone()], [beta.clone(), alpha.clone()]] {
        let mut ps1 = with_identity(
            ps_event("2", 10, "ps-01", "h1"),
            "lead",
            Some("observer"),
            Some("claude"),
            None,
            None,
        );
        if let Payload::PatchsetAdded {
            ref mut contributors,
            ..
        } = ps1.payload
        {
            contributors.extend(order);
        }

        let mut ps2 = with_identity(
            ps_event("3", 20, "ps-02", "h2"),
            "lead",
            Some("observer"),
            Some("claude"),
            None,
            None,
        );
        if let Payload::PatchsetAdded {
            ref mut contributors,
            ..
        } = ps2.payload
        {
            contributors.push(bare.clone());
        }

        let rows = summarize_by_model(&[change_tuple(
            "c1",
            vec![
                with_identity(opened_event("1", "c1"), "lead", None, None, None, None),
                ps1,
                ps2,
            ],
        )]);
        let by_id: BTreeMap<&str, &ModelStats> =
            rows.iter().map(|r| (r.identity.as_str(), r)).collect();

        assert_eq!(by_id["codex:gpt-alpha#high"].identity_kind, "coordinate");
        assert_eq!(by_id["codex:gpt-alpha#high"].patchsets, 1);
        assert_eq!(by_id["codex:gpt-beta#medium"].identity_kind, "coordinate");
        assert_eq!(by_id["codex:gpt-beta#medium"].patchsets, 1);
        assert_eq!(by_id[bare.as_str()].identity_kind, "label");
        assert_eq!(by_id[bare.as_str()].patchsets, 1);
    }
}

#[test]
fn by_model_current_ambiguous_session_blocks_prior_session_fallback() {
    let uuid = "01a1d771-d401-7bd0-8b41-dd9ce2d94999";
    let bare = format!("codex:{uuid}");
    let prior = format!("codex:{uuid}:gpt-prior#low");
    let alpha = format!("codex:{uuid}:gpt-alpha#high");
    let beta = format!("codex:{uuid}:gpt-beta#medium");

    let mut ps1 = with_identity(
        ps_event("2", 10, "ps-01", "h1"),
        "lead",
        Some("observer"),
        Some("claude"),
        None,
        None,
    );
    if let Payload::PatchsetAdded {
        ref mut contributors,
        ..
    } = ps1.payload
    {
        contributors.push(prior);
    }

    let mut ps2 = with_identity(
        ps_event("3", 20, "ps-02", "h2"),
        "lead",
        Some("observer"),
        Some("claude"),
        None,
        None,
    );
    if let Payload::PatchsetAdded {
        ref mut contributors,
        ..
    } = ps2.payload
    {
        contributors.push(alpha);
        contributors.push(beta);
        contributors.push(bare.clone());
    }

    let rows = summarize_by_model(&[change_tuple(
        "c1",
        vec![
            with_identity(opened_event("1", "c1"), "lead", None, None, None, None),
            ps1,
            ps2,
        ],
    )]);
    let by_id: BTreeMap<&str, &ModelStats> =
        rows.iter().map(|r| (r.identity.as_str(), r)).collect();

    assert_eq!(by_id["codex:gpt-prior#low"].identity_kind, "coordinate");
    assert_eq!(by_id["codex:gpt-prior#low"].patchsets, 1);
    assert_eq!(by_id["codex:gpt-alpha#high"].identity_kind, "coordinate");
    assert_eq!(by_id["codex:gpt-alpha#high"].patchsets, 1);
    assert_eq!(by_id["codex:gpt-beta#medium"].identity_kind, "coordinate");
    assert_eq!(by_id["codex:gpt-beta#medium"].patchsets, 1);
    assert_eq!(by_id[bare.as_str()].identity_kind, "label");
    assert_eq!(by_id[bare.as_str()].patchsets, 1);
}

#[test]
fn by_model_mixed_source_session_ambiguity_persists_to_later_snapshot() {
    let uuid = "01a1d771-d401-7bd0-8b41-dd9ce2d94121";
    let bare = format!("codex:{uuid}");
    let prior = format!("codex:{uuid}:gpt-prior#low");
    let alpha = format!("codex:{uuid}:gpt-alpha#high");
    let beta = format!("codex:{uuid}:gpt-beta#medium");

    let mut ps1 = with_identity(
        ps_event("2", 10, "ps-01", "h1"),
        "lead",
        Some("observer"),
        Some("claude"),
        None,
        None,
    );
    if let Payload::PatchsetAdded {
        ref mut contributors,
        ..
    } = ps1.payload
    {
        contributors.push(prior);
    }

    // ps-02: represented subject names `beta` while explicit peer names
    // `alpha` alongside bare `S` -> `alpha` gets 1 ps, bare `S` gets 1 ps,
    // `beta` is NOT credited as contributor, AND `S` becomes Ambiguous in
    // history.
    let mut ps2 = with_identity(
        ps_event("3", 20, "ps-02", "h2"),
        "lead",
        Some(&beta),
        Some("claude"),
        Some("gpt-beta#medium"),
        Some(ModelSource::Flag),
    );
    if let Payload::PatchsetAdded {
        ref mut contributors,
        ..
    } = ps2.payload
    {
        contributors.push(alpha);
        contributors.push(bare.clone());
    }

    // ps-03: bare `S` alone with no new model evidence must stay bare label
    // (2 total patchsets on bare `S`, still 1 on `alpha`).
    let mut ps3 = with_identity(
        ps_event("4", 30, "ps-03", "h3"),
        "lead",
        Some("observer"),
        Some("claude"),
        None,
        None,
    );
    if let Payload::PatchsetAdded {
        ref mut contributors,
        ..
    } = ps3.payload
    {
        contributors.push(bare.clone());
    }

    let rows = summarize_by_model(&[change_tuple(
        "c1",
        vec![
            with_identity(opened_event("1", "c1"), "lead", None, None, None, None),
            ps1,
            ps2,
            ps3,
        ],
    )]);
    let by_id: BTreeMap<&str, &ModelStats> =
        rows.iter().map(|r| (r.identity.as_str(), r)).collect();

    assert!(!by_id.contains_key("codex:gpt-beta#medium"));
    assert_eq!(by_id["codex:gpt-prior#low"].identity_kind, "coordinate");
    assert_eq!(by_id["codex:gpt-prior#low"].patchsets, 1);
    assert_eq!(by_id["codex:gpt-alpha#high"].identity_kind, "coordinate");
    assert_eq!(by_id["codex:gpt-alpha#high"].patchsets, 1);
    assert_eq!(by_id[bare.as_str()].identity_kind, "label");
    assert_eq!(by_id[bare.as_str()].patchsets, 2);
}

#[test]
fn by_model_labeled_session_alias_with_flag_model_conflicts_on_current_and_next_snapshot() {
    let uuid = "01a1d771-d401-7bd0-8b41-dd9ce2d94121";
    let bare = format!("codex:{uuid}");
    let alias = format!("{bare} (alias)");
    let alpha = format!("codex:{uuid}:gpt-alpha#high");

    let mut ps1 = with_identity(
        ps_event("2", 10, "ps-01", "h1"),
        "lead",
        Some(&alias),
        Some("claude"),
        Some("gpt-beta#medium"),
        Some(ModelSource::Flag),
    );
    if let Payload::PatchsetAdded {
        ref mut contributors,
        ..
    } = ps1.payload
    {
        contributors.push(alpha);
        contributors.push(bare.clone());
    }

    let mut ps2 = with_identity(
        ps_event("3", 20, "ps-02", "h2"),
        "lead",
        Some("observer"),
        Some("claude"),
        None,
        None,
    );
    if let Payload::PatchsetAdded {
        ref mut contributors,
        ..
    } = ps2.payload
    {
        contributors.push(bare.clone());
    }

    let rows = summarize_by_model(&[change_tuple(
        "c1",
        vec![
            with_identity(opened_event("1", "c1"), "lead", None, None, None, None),
            ps1,
            ps2,
        ],
    )]);
    let by_id: BTreeMap<&str, &ModelStats> =
        rows.iter().map(|r| (r.identity.as_str(), r)).collect();

    assert!(!by_id.contains_key("codex:gpt-beta#medium"));
    assert_eq!(by_id["codex:gpt-alpha#high"].identity_kind, "coordinate");
    assert_eq!(by_id["codex:gpt-alpha#high"].patchsets, 1);
    assert_eq!(by_id[bare.as_str()].identity_kind, "label");
    assert_eq!(by_id[bare.as_str()].patchsets, 2);
}

#[test]
fn by_model_recorder_bound_session_alias_conflicts_on_current_and_next_snapshot() {
    let uuid = "01a1d771-d401-7bd0-8b41-dd9ce2d94121";
    let bare = format!("codex:{uuid}");
    let alias = format!("{bare} (alias)");
    let alpha = format!("codex:{uuid}:gpt-alpha#high");

    let mut ps1 = with_identity(
        ps_event("2", 10, "ps-01", "h1"),
        &alias,
        None,
        Some("codex"),
        Some("gpt-beta#medium"),
        Some(ModelSource::Flag),
    );
    if let Payload::PatchsetAdded {
        ref mut contributors,
        ..
    } = ps1.payload
    {
        contributors.push(alias.clone());
        contributors.push(alpha);
        contributors.push(bare.clone());
    }

    let mut ps2 = with_identity(
        ps_event("3", 20, "ps-02", "h2"),
        "lead",
        Some("observer"),
        Some("claude"),
        None,
        None,
    );
    if let Payload::PatchsetAdded {
        ref mut contributors,
        ..
    } = ps2.payload
    {
        contributors.push(bare.clone());
    }

    let rows = summarize_by_model(&[change_tuple(
        "c1",
        vec![
            with_identity(opened_event("1", "c1"), "lead", None, None, None, None),
            ps1,
            ps2,
        ],
    )]);
    let by_id: BTreeMap<&str, &ModelStats> =
        rows.iter().map(|r| (r.identity.as_str(), r)).collect();

    assert_eq!(by_id["codex:gpt-beta#medium"].identity_kind, "coordinate");
    assert_eq!(by_id["codex:gpt-beta#medium"].patchsets, 1);
    assert_eq!(by_id["codex:gpt-alpha#high"].identity_kind, "coordinate");
    assert_eq!(by_id["codex:gpt-alpha#high"].patchsets, 1);
    assert_eq!(by_id[bare.as_str()].identity_kind, "label");
    assert_eq!(by_id[bare.as_str()].patchsets, 2);
}

#[test]
fn by_model_marks_historical_placeholder_labels_and_keeps_recorder_separate() {
    // Historical placeholder subjects and colon-form non-coordinates get marked
    // `(historical label)` in text output, even when truncated.
    assert_eq!(
        format_by_model_identity("codex:unknown", "label", BY_MODEL_IDENTITY_WIDTH),
        "codex:unknown (historical label)"
    );
    assert_eq!(
        format_by_model_identity("unknown", "label", BY_MODEL_IDENTITY_WIDTH),
        "unknown (historical label)"
    );
    let long_placeholder = "codex:019f0000-0000-7000-8000-000000000002:unknown";
    let formatted_long =
        format_by_model_identity(long_placeholder, "label", BY_MODEL_IDENTITY_WIDTH);
    assert!(
        formatted_long.ends_with(" (historical label)")
            && formatted_long.chars().count() <= BY_MODEL_IDENTITY_WIDTH,
        "{formatted_long}"
    );

    // Same-looking prefix: real coordinate stays unmarked while placeholder
    // label keeps its `(historical label)` marker.
    let real_long = "codex:very-long-model-name-0123456789#high";
    let bad_long = "codex:very-long-model-name-0123456789#unknown";
    let formatted_real = format_by_model_identity(real_long, "coordinate", BY_MODEL_IDENTITY_WIDTH);
    let formatted_bad = format_by_model_identity(bad_long, "label", BY_MODEL_IDENTITY_WIDTH);
    assert!(
        !formatted_real.contains("(historical label)"),
        "{formatted_real}"
    );
    assert!(
        formatted_bad.ends_with(" (historical label)"),
        "{formatted_bad}"
    );

    // Normal free-form labels, persons, and `(unattributed)` stay unmarked.
    assert_eq!(
        format_by_model_identity("codex-sol", "label", BY_MODEL_IDENTITY_WIDTH),
        "codex-sol"
    );
    assert_eq!(
        format_by_model_identity(
            "Alice <alice@example.com>",
            "label",
            BY_MODEL_IDENTITY_WIDTH
        ),
        "Alice <alice@example.com>"
    );
    assert_eq!(
        format_by_model_identity("(unattributed)", "unattributed", BY_MODEL_IDENTITY_WIDTH),
        "(unattributed)"
    );

    // A placeholder subject paired with `--model` must NEVER be promoted as
    // a bare session id into a canonical coordinate.
    let key = identity_from_subject("codex:unknown", Some("gpt-5#high"));
    assert_eq!(key.kind, IdentityKind::Label);
    assert_eq!(key.identity, "codex:unknown");

    // Delegated historical placeholder keeps recorder evidence completely separate.
    let mut ps = with_identity(
        ps_event("2", 10, "ps-01", "h1"),
        "lead",
        Some("codex:unknown"),
        Some("claude"),
        Some("claude-opus-5-5#high"),
        Some(ModelSource::Resolved),
    );
    ps.model_provenance.recorder_model = Some("claude-opus-5-5#high".into());
    if let Payload::PatchsetAdded {
        ref mut contributors,
        ..
    } = ps.payload
    {
        contributors.push("codex:unknown".into());
        contributors.push("lead".into());
    }
    let rows = summarize_by_model(&[change_tuple(
        "c1",
        vec![
            with_identity(
                opened_event("1", "c1"),
                "lead",
                Some("codex:unknown"),
                Some("claude"),
                Some("claude-opus-5-5#high"),
                Some(ModelSource::Resolved),
            ),
            ps,
        ],
    )]);
    let by_id: BTreeMap<&str, &ModelStats> =
        rows.iter().map(|r| (r.identity.as_str(), r)).collect();
    assert_eq!(by_id["codex:unknown"].identity_kind, "label");
    assert_eq!(by_id["codex:unknown"].patchsets, 1);
    assert_eq!(
        by_id["claude:claude-opus-5-5#high"].identity_kind,
        "coordinate"
    );
    assert_eq!(by_id["claude:claude-opus-5-5#high"].patchsets, 1);
}

#[test]
fn atomic_landing_closures_appear_in_windowed_changes_and_by_model() {
    use crate::store::LocalEvent;

    let tmp = tempfile::TempDir::new().unwrap();
    let store = Store::for_tests(&tmp.path().join("store"));
    let change_id = "chg-atomic-land".to_string();

    let mut opened = LocalEvent::draft(
        serde_json::from_value(serde_json::json!({
            "schema_version": crate::model::SCHEMA_VERSION,
            "event_id": "",
            "repository_id": "repo",
            "change_id": change_id,
            "actor": "author",
            "harness": "codex",
            "model": "gpt-5#high",
            "created_at": "2026-10-01T10:00:00Z",
            "event_type": "change-opened",
            "slug": "atomic-landed",
            "title": "Atomic landed change",
            "profile": "default",
            "branch": "arc/atomic-landed",
            "target_branch": "master",
            "base": "1111111111111111111111111111111111111111",
        }))
        .unwrap(),
    );
    store.append_local_event(&mut opened).unwrap();

    let mut patchset = LocalEvent::draft(
        serde_json::from_value(serde_json::json!({
            "schema_version": crate::model::SCHEMA_VERSION,
            "event_id": "",
            "repository_id": "repo",
            "change_id": change_id,
            "actor": "author",
            "harness": "codex",
            "model": "gpt-5#high",
            "created_at": "2026-10-01T11:00:00Z",
            "event_type": "patchset-added",
            "patchset_id": "ps-01",
            "head": "2222222222222222222222222222222222222222",
            "base": "1111111111111111111111111111111111111111",
        }))
        .unwrap(),
    );
    store.append_local_event(&mut patchset).unwrap();

    let mut landing = LocalEvent::draft(
        serde_json::from_value(serde_json::json!({
            "schema_version": crate::model::SCHEMA_VERSION,
            "event_id": "",
            "repository_id": "repo",
            "change_id": Store::REPOSITORY_SCOPE,
            "actor": "integrator",
            "harness": "claude",
            "model": "claude-opus-5-5#high",
            "created_at": "2026-10-05T12:00:00Z",
            "event_type": "landing-completed",
            "attempt": "attempt-1",
            "target_branch": "master",
            "target_before": "1111111111111111111111111111111111111111",
            "target_after": "4444444444444444444444444444444444444444",
            "tree": "3333333333333333333333333333333333333333",
            "gate_evidence": {},
            "members": [{
                "change_id": change_id,
                "closure_event_id": "09zlanded00000000000000001",
                "source_patchset_id": "ps-01",
                "source_head": "2222222222222222222222222222222222222222",
                "range_base": "1111111111111111111111111111111111111111",
                "integrated_commit": "4444444444444444444444444444444444444444",
                "authorization": {
                    "gate_evidence": {},
                    "prerequisites": [],
                    "blocking_findings": [],
                    "holds": [],
                    "gates": {},
                    "policy": {
                        "forbid_self_approval": true,
                        "require_declared_actor": false,
                        "provenance_git_identity": "warn"
                    }
                }
            }]
        }))
        .unwrap(),
    );
    store.append_local_repository_event(&mut landing).unwrap();

    let window =
        StatsWindow::parse(Some("2026-10-05T00:00:00Z"), Some("2026-10-06T00:00:00Z")).unwrap();
    let ids = vec![change_id];

    // Windowed `arc stats` must include the change whose atomic landing
    // fell inside the window even though all change-local events predate it.
    let (changes, _) = collect_windowed_changes(&store, &ids, &window, None).unwrap();
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].slug, "atomic-landed");
    assert_eq!(changes[0].state, "closed");
    assert_eq!(changes[0].wall_time_seconds, Some(4 * 86_400 + 7_200));

    // Both windowed and unwindowed `by_model` must credit the atomic
    // landing's integrator via the derived ChangeIntegrated event.
    let loaded = load_by_model_changes(&store, &ids).unwrap();
    let windowed_rows = summarize_by_model_windowed(&loaded, &window);
    let windowed_by_id: BTreeMap<&str, &ModelStats> = windowed_rows
        .iter()
        .map(|row| (row.identity.as_str(), row))
        .collect();
    let integrator = windowed_by_id
        .get("claude:claude-opus-5-5#high")
        .expect("atomic landing integrator must appear in windowed by_model");
    assert_eq!(integrator.changes, 1);
    assert_eq!(integrator.changes_by_state.integrated, 1);
    assert!(!windowed_by_id.contains_key("codex:gpt-5#high"));

    let all_rows = summarize_by_model(&loaded);
    let all_by_id: BTreeMap<&str, &ModelStats> = all_rows
        .iter()
        .map(|row| (row.identity.as_str(), row))
        .collect();
    assert_eq!(all_by_id["codex:gpt-5#high"].changes_by_state.integrated, 1);
    assert_eq!(
        all_by_id["claude:claude-opus-5-5#high"]
            .changes_by_state
            .integrated,
        1
    );
}
