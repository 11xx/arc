use super::*;

/// Codes 8, 9 and 10 are refusals that any command can raise — claim or
/// stage conflict, execution-role refusal, and forge-link refusal — so a
/// caller reads them the same way whichever verb produced them. Blocker
/// codes are `check`/`integrate` verdicts and must not shadow those, or a
/// caller branching on `check` misreads a documented meaning. Codes that
/// are genuinely per-command, such as `watch`'s timeout, are outside this
/// rule and deliberately not listed.
const CROSS_COMMAND_REFUSALS: [i32; 3] = [8, 9, 10];

#[test]
fn blocker_exit_codes_are_distinct_and_avoid_cross_command_refusals() {
    let blockers = [
        Blocker::Closed,
        Blocker::BranchMissing,
        Blocker::TargetUnreadable,
        Blocker::Iterating,
        Blocker::BlockedByChanges,
        Blocker::LandingPending,
        Blocker::LandsWith,
        Blocker::ReservedIdentity,
        Blocker::NeedsRebase,
        Blocker::BlockingFindings,
        Blocker::NoValidApproval,
        Blocker::GatesNotGreen,
        Blocker::AcceptanceProbesNotGreen,
        Blocker::SiblingsUnchanged,
        Blocker::SiblingsExcluded,
        Blocker::ItemsUnproved,
        Blocker::HoldActive,
    ];
    let mut seen: BTreeMap<i32, Vec<&'static str>> = BTreeMap::new();
    for blocker in blockers {
        seen.entry(blocker.exit_code())
            .or_default()
            .push(blocker.as_str());
    }
    // Closed, BranchMissing and TargetUnreadable deliberately share 6: each means
    // the change is not in a workable state and a caller acts identically on them.
    for (code, names) in &seen {
        assert!(
            names.len() == 1 || *code == 6,
            "exit {code} is shared by {names:?}; only 6 may be shared"
        );
        assert!(
            !CROSS_COMMAND_REFUSALS.contains(code),
            "blocker {names:?} took exit {code}, which is a cross-command refusal"
        );
    }
    assert_eq!(
        Blocker::AcceptanceProbesNotGreen.exit_code(),
        12,
        "the probe blocker must keep its own code"
    );
    assert_eq!(
        Blocker::SiblingsUnchanged.exit_code(),
        22,
        "the siblings-unchanged blocker must keep its own code"
    );
    assert_eq!(
        Blocker::SiblingsExcluded.exit_code(),
        24,
        "the siblings-excluded blocker must keep its own code"
    );
    assert_eq!(
        Blocker::ItemsUnproved.exit_code(),
        23,
        "the unproved-items blocker must keep its own code"
    );
}

#[test]
fn readiness_with_any_blocker_is_not_ready_and_exits_non_zero() {
    let clear = Readiness::new(Vec::new());
    assert!(clear.ready());
    assert_eq!(clear.exit_code(), 0);
    for blocker in blockers::PRIORITY {
        let readiness = Readiness::new(vec![blocker]);
        assert!(!readiness.ready(), "{}", blocker.as_str());
        assert_eq!(readiness.exit_code(), blocker.exit_code());
        assert_ne!(readiness.exit_code(), 0, "{}", blocker.as_str());
    }
    let every = Readiness::new(blockers::PRIORITY.to_vec());
    assert!(!every.ready());
    assert_eq!(every.exit_code(), blockers::PRIORITY[0].exit_code());
}

#[test]
fn readiness_serializes_both_spellings_from_the_list() {
    assert_eq!(
        serde_json::to_string(&Readiness::new(Vec::new())).unwrap(),
        r#"{"ready_to_integrate":true,"integrate_ready":true,"blockers":[]}"#
    );
    assert_eq!(
        serde_json::to_string(&Readiness::new(vec![Blocker::HoldActive])).unwrap(),
        r#"{"ready_to_integrate":false,"integrate_ready":false,"blockers":["hold-active"]}"#
    );
}

/// The advice names placeholder role lines only: a fresh coordinate is
/// what a line should carry, and a malformed value is `--check`'s own
/// report, not a coordinate somebody failed to establish.
#[test]
fn placeholder_advice_names_each_commit_and_placeholder_line() {
    let messages = vec![
        (
            "c1".to_string(),
            b"feat: one\n\nImplemented-by: codex:gpt-6.1-sol#xhigh\nPlanned-by: codex\n".to_vec(),
        ),
        (
            "c2".to_string(),
            b"feat: two\n\nOrchestrated-by: codex:unknown\nImplemented-by: \
                  codex:019f0000-0000-7000-8000-00000000000a\n"
                .to_vec(),
        ),
    ];
    let advisory = placeholder_role_trailers_advisory(&messages).unwrap();
    assert_eq!(advisory.code, "placeholder-contribution-trailers");
    assert!(advisory
        .detail
        .contains("c2: Orchestrated-by: codex:unknown (a placeholder is not a coordinate)"));
    assert!(advisory.detail.contains(
        "c2: Implemented-by: codex:019f0000-0000-7000-8000-00000000000a (a session id is not a model)"
    ));
    assert!(advisory.detail.contains("--from c2 --edits <file>"));
    assert!(advisory.detail.contains("arc-trailer-edits/1"));
    assert!(!advisory.detail.contains("--drop"), "{}", advisory.detail);
    assert!(!advisory.detail.contains("c1"), "{}", advisory.detail);
    assert!(placeholder_role_trailers_advisory(&messages[..1]).is_none());
}

#[test]
fn single_participant_advice_names_each_commit_and_line() {
    let messages = vec![
        (
            "c1".to_string(),
            b"feat: multi\n\nPlanned-by: claude:lead#high\nImplemented-by: codex:worker#medium\nOrchestrated-by: claude:lead#high\n"
                .to_vec(),
        ),
        (
            "c2".to_string(),
            b"feat: solo\n\nPlanned-by: claude:lead#high\nImplemented-by: claude:lead#high\nOrchestrated-by: claude:lead#high\n"
                .to_vec(),
        ),
    ];
    let solo = |_: &str| 1;
    let advisory = single_participant_role_trailers_advisory(&messages, solo).unwrap();
    assert_eq!(advisory.code, "single-participant-contribution-trailers");
    assert!(
        advisory.detail.contains("c2: Planned-by: claude:lead#high"),
        "{}",
        advisory.detail
    );
    assert!(
        advisory
            .detail
            .contains("c2: Orchestrated-by: claude:lead#high"),
        "{}",
        advisory.detail
    );
    assert!(advisory.detail.contains("--from c2 --edits <file>"));
    assert!(advisory.detail.contains("arc-trailer-edits/1"));
    assert!(!advisory.detail.contains("c1"), "{}", advisory.detail);
    assert!(single_participant_role_trailers_advisory(&messages[..1], solo).is_none());

    // Several recorded sessions at one coordinate: ambiguous, no remedy.
    let shared = single_participant_role_trailers_advisory(&messages, |_| 4).unwrap();
    assert_eq!(shared.code, "single-participant-contribution-trailers");
    assert!(
        shared
            .detail
            .contains("4 recorded contributors share this coordinate"),
        "{}",
        shared.detail
    );
    assert!(!shared.detail.contains("--edits"), "{}", shared.detail);
}

#[test]
fn probe_timeout_failure_judges_timed_out_exceeded_and_unmeasured() {
    assert_eq!(
        probe_timeout_failure(true, Some(100), None),
        Some(ProbeTimeoutFailure::TimedOut)
    );
    assert_eq!(
        probe_timeout_failure(true, None, Some(1)),
        Some(ProbeTimeoutFailure::TimedOut)
    );
    assert_eq!(probe_timeout_failure(false, None, None), None);
    assert_eq!(probe_timeout_failure(false, Some(60_000), None), None);
    assert_eq!(probe_timeout_failure(false, Some(1000), Some(1)), None);
    assert_eq!(
        probe_timeout_failure(false, Some(1001), Some(1)),
        Some(ProbeTimeoutFailure::ExceededLiveTimeout {
            run_ms: 1001,
            timeout_seconds: 1,
        })
    );
    assert_eq!(
        probe_timeout_failure(false, None, Some(1)),
        Some(ProbeTimeoutFailure::UnmeasuredForTimeout { timeout_seconds: 1 })
    );
}

fn test_event(
    id: &str,
    actor: &str,
    model: Option<&str>,
    payload: serde_json::Value,
) -> crate::model::Event {
    let mut obj = serde_json::json!({
        "schema_version": crate::model::SCHEMA_VERSION,
        "event_id": id,
        "repository_id": "repo",
        "change_id": "chg",
        "actor": actor,
        "created_at": "2026-10-01T00:00:00Z",
    });
    if let Some(model) = model {
        obj["model"] = serde_json::json!(model);
    }
    obj.as_object_mut()
        .unwrap()
        .extend(payload.as_object().unwrap().clone());
    serde_json::from_value(obj).unwrap()
}

fn empty_blocker_status() -> BlockerStatus {
    BlockerStatus {
        schema: BLOCKER_STATUS_SCHEMA,
        blocked: false,
        blockers_ready: Vec::new(),
    }
}

#[test]
fn probe_statuses_rejects_dirty_moved_or_mismatched_tree_final_probe() {
    let base_rev = "1".repeat(40);
    let head_rev = "2".repeat(40);
    let head_tree = "3".repeat(40);
    let dirty_tree = "4".repeat(40);
    let brief_id = "01J00000000000000000000002";

    let base_events = vec![
        test_event(
            "01J00000000000000000000001",
            "author",
            None,
            serde_json::json!({
                "event_type": "change-opened",
                "slug": "probe-clean",
                "title": "probe clean check",
                "profile": "local",
                "target_branch": "master",
                "branch": "arc/probe-clean",
                "base": base_rev,
            }),
        ),
        test_event(
            brief_id,
            "author",
            None,
            serde_json::json!({
                "event_type": "brief-recorded",
                "body": "contract",
                "base_revision": base_rev,
                "acceptance_probes": [{"name": "marker", "command": "true"}],
            }),
        ),
        test_event(
            "01J00000000000000000000003",
            "author",
            None,
            serde_json::json!({
                "event_type": "patchset-added",
                "patchset_id": "ps-1",
                "base": base_rev,
                "head": head_rev,
                "brief_ref": {"event_id": brief_id},
            }),
        ),
        test_event(
            "01J00000000000000000000004",
            "author",
            None,
            serde_json::json!({
                "event_type": "verification-recorded",
                "command": "true",
                "revision": base_rev,
                "result": "fail",
                "exit_code": 1,
                "hostname": "host",
                "probe": {
                    "brief_event_id": brief_id,
                    "name": "marker",
                    "phase": "baseline",
                },
            }),
        ),
    ];

    let run_case = |extra: Vec<crate::model::Event>| -> StatusReport {
        let mut events = base_events.clone();
        events.extend(extra);
        let state = state::reduce(&events).unwrap();
        build_as_of(
            &state,
            &GatesFile::default(),
            &PolicyFile::default(),
            false,
            empty_blocker_status(),
            Vec::new(),
            Utc::now(),
            None,
            None,
        )
        .unwrap()
    };

    let final_probe_event = |id: &str,
                             attested: bool,
                             tested_tree: Option<&str>,
                             worktree_dirty: Option<bool>,
                             tree_moved: bool| {
        let mut payload = serde_json::json!({
            "event_type": "verification-recorded",
            "command": "true",
            "revision": head_rev,
            "tree": head_tree,
            "result": "pass",
            "hostname": "host",
            "attested": attested,
            "tree_moved": tree_moved,
            "probe": {
                "brief_event_id": brief_id,
                "name": "marker",
                "phase": "final",
            },
        });
        if let Some(tree) = tested_tree {
            payload["tested_tree"] = serde_json::json!(tree);
        }
        if let Some(dirty) = worktree_dirty {
            payload["worktree_dirty"] = serde_json::json!(dirty);
        }
        test_event(id, "author", None, payload)
    };

    // Dirty worktree without waiver must not discharge.
    let dirty = run_case(vec![final_probe_event(
        "01J00000000000000000000005",
        false,
        Some(&dirty_tree),
        Some(true),
        false,
    )]);
    assert!(!dirty.probes[0].discriminating_at_head);
    assert!(dirty
        .blockers()
        .contains(&Blocker::AcceptanceProbesNotGreen));

    // Worktree that moved mid-run must not discharge.
    let moved = run_case(vec![final_probe_event(
        "01J00000000000000000000005",
        false,
        Some(&head_tree),
        Some(false),
        true,
    )]);
    assert!(!moved.probes[0].discriminating_at_head);

    // Clean flag with mismatched tested_tree must not discharge.
    let wrong_tree = run_case(vec![final_probe_event(
        "01J00000000000000000000005",
        false,
        Some(&dirty_tree),
        Some(false),
        false,
    )]);
    assert!(!wrong_tree.probes[0].discriminating_at_head);

    // Eligible dirty-tree waiver for head_rev excuses dirty, unmoved probe evidence.
    let waived = run_case(vec![
        final_probe_event(
            "01J00000000000000000000005",
            false,
            Some(&dirty_tree),
            Some(true),
            false,
        ),
        test_event(
            "01J00000000000000000000006",
            "lead",
            None,
            serde_json::json!({
                "event_type": "dirty-tree-waived",
                "reason": "untracked log file",
                "revision": head_rev,
            }),
        ),
    ]);
    assert!(waived.probes[0].discriminating_at_head);

    // Clean, unmoved probe matching head_tree discharges.
    let clean = run_case(vec![final_probe_event(
        "01J00000000000000000000005",
        false,
        Some(&head_tree),
        Some(false),
        false,
    )]);
    assert!(clean.probes[0].discriminating_at_head);

    // Attested final pass discharges without local tree provenance.
    let attested = run_case(vec![final_probe_event(
        "01J00000000000000000000005",
        true,
        None,
        None,
        false,
    )]);
    assert!(attested.probes[0].discriminating_at_head);
}

#[test]
fn reviewed_with_findings_requires_assessed_clearance_on_changes_requested() {
    let base_rev = "1".repeat(40);
    let head_rev = "2".repeat(40);
    let make_state = |reviewer: &str, model: Option<&str>| {
        let events = vec![
            test_event(
                "01J00000000000000000000001",
                "author",
                None,
                serde_json::json!({
                    "event_type": "change-opened",
                    "slug": "assessed-cr",
                    "title": "assessed cr check",
                    "profile": "local",
                    "target_branch": "master",
                    "branch": "arc/assessed-cr",
                    "base": base_rev,
                    "review_rounds": 1,
                }),
            ),
            test_event(
                "01J00000000000000000000002",
                "author",
                None,
                serde_json::json!({
                    "event_type": "patchset-added",
                    "patchset_id": "ps-1",
                    "base": base_rev,
                    "head": head_rev,
                }),
            ),
            test_event(
                "01J00000000000000000000003",
                reviewer,
                model,
                serde_json::json!({
                    "event_type": "finding-added",
                    "finding_id": "f-1",
                    "blocking": true,
                    "severity": "major",
                    "summary": "fix edge case",
                    "patchset_id": "ps-1",
                }),
            ),
            test_event(
                "01J00000000000000000000004",
                reviewer,
                model,
                serde_json::json!({
                    "event_type": "verdict-recorded",
                    "patchset_id": "ps-1",
                    "verdict": "changes-requested",
                }),
            ),
            test_event(
                "01J00000000000000000000005",
                "author",
                None,
                serde_json::json!({
                    "event_type": "disposition-recorded",
                    "finding_id": "f-1",
                    "status": "resolved",
                }),
            ),
        ];
        state::reduce(&events).unwrap()
    };

    let mut assessed_policy = PolicyFile::default();
    assessed_policy.policy.review_clearance = crate::policy::ReviewClearance::Assessed;

    let mut resolutions = BTreeMap::new();
    resolutions.insert("f-1".to_string(), ResolutionCommitStatus::Unbound);

    // Agent without ladder clearance has a clearance gap under assessed policy.
    let unassessed_agent = make_state("reviewer-bot", Some("codex:gpt-5#high"));
    assert_eq!(
        eligible_cr_rounds(&unassessed_agent, &assessed_policy, &|_| true),
        0
    );
    let latest = unassessed_agent.latest_patchset().unwrap();
    let verdict = unassessed_agent.latest_verdict().unwrap();
    assert!(matches!(
        reviewed_with_findings(
            &unassessed_agent,
            &assessed_policy,
            None,
            1,
            None,
            latest,
            verdict,
            &resolutions,
            &[],
            &[],
            &|_| true,
        ),
        ReviewedWithFindingsOutcome::Inapplicable
    ));

    // Under legacy policy the same CR qualifies.
    let legacy_policy = PolicyFile::default();
    assert_eq!(
        eligible_cr_rounds(&unassessed_agent, &legacy_policy, &|_| true),
        1
    );
    assert!(matches!(
        reviewed_with_findings(
            &unassessed_agent,
            &legacy_policy,
            None,
            1,
            None,
            latest,
            verdict,
            &resolutions,
            &[],
            &[],
            &|_| true,
        ),
        ReviewedWithFindingsOutcome::Qualified(_)
    ));

    // Under assessed policy a clearing human reviewer qualifies.
    let clearing_human = make_state("Reviewer <reviewer@example.com>", None);
    assert_eq!(
        eligible_cr_rounds(&clearing_human, &assessed_policy, &|_| true),
        1
    );
    let latest_h = clearing_human.latest_patchset().unwrap();
    let verdict_h = clearing_human.latest_verdict().unwrap();
    assert!(matches!(
        reviewed_with_findings(
            &clearing_human,
            &assessed_policy,
            None,
            1,
            None,
            latest_h,
            verdict_h,
            &resolutions,
            &[],
            &[],
            &|_| true,
        ),
        ReviewedWithFindingsOutcome::Qualified(_)
    ));
}

#[test]
fn replayed_approval_follows_patchset_index_across_ps99_to_ps100() {
    let dir = tempfile::tempdir().unwrap();
    gitio::git(dir.path(), &["init"]).unwrap();
    gitio::git(dir.path(), &["config", "user.name", "Test"]).unwrap();
    gitio::git(dir.path(), &["config", "user.email", "test@example.com"]).unwrap();
    gitio::git(dir.path(), &["config", "commit.gpgsign", "false"]).unwrap();

    std::fs::write(dir.path().join("base.txt"), "base\n").unwrap();
    gitio::git(dir.path(), &["add", "base.txt"]).unwrap();
    gitio::git(dir.path(), &["commit", "-m", "base1"]).unwrap();
    let base1 = gitio::head(dir.path()).unwrap();

    std::fs::write(dir.path().join("work.txt"), "feature\n").unwrap();
    gitio::git(dir.path(), &["add", "work.txt"]).unwrap();
    gitio::git(dir.path(), &["commit", "-m", "feature"]).unwrap();
    let head1 = gitio::head(dir.path()).unwrap();

    gitio::git(dir.path(), &["checkout", &base1]).unwrap();
    std::fs::write(dir.path().join("other.txt"), "target move\n").unwrap();
    gitio::git(dir.path(), &["add", "other.txt"]).unwrap();
    gitio::git(dir.path(), &["commit", "-m", "base2"]).unwrap();
    let base2 = gitio::head(dir.path()).unwrap();

    std::fs::write(dir.path().join("work.txt"), "feature\n").unwrap();
    gitio::git(dir.path(), &["add", "work.txt"]).unwrap();
    gitio::git(dir.path(), &["commit", "-m", "feature replayed"]).unwrap();
    let head2 = gitio::head(dir.path()).unwrap();

    let mut events = vec![test_event(
        "01J00000000000000000000000",
        "author",
        None,
        serde_json::json!({
            "event_type": "change-opened",
            "slug": "ps100",
            "title": "patchset 100 replay",
            "profile": "local",
            "target_branch": "master",
            "branch": "arc/ps100",
            "base": base1,
        }),
    )];
    for n in 1..=99 {
        events.push(test_event(
            &format!("01J0000000000000000000{n:04}"),
            "author",
            None,
            serde_json::json!({
                "event_type": "patchset-added",
                "patchset_id": format!("ps-{n}"),
                "base": base1,
                "head": head1,
            }),
        ));
    }
    events.push(test_event(
        "01J00000000000000000000200",
        "reviewer",
        None,
        serde_json::json!({
            "event_type": "verdict-recorded",
            "patchset_id": "ps-99",
            "verdict": "approved",
        }),
    ));
    events.push(test_event(
        "01J00000000000000000000201",
        "author",
        None,
        serde_json::json!({
            "event_type": "patchset-added",
            "patchset_id": "ps-100",
            "base": base2,
            "head": head2,
            "replayed_identical_from": "ps-99",
        }),
    ));
    let state = state::reduce(&events).unwrap();
    let latest = state.latest_patchset().unwrap();
    assert_eq!(latest.id, "ps-100");
    let replay = replayed_approval(&state, Some(dir.path()), latest, &[]).unwrap();
    assert_eq!(replay.reviewed_patchset, "ps-99");
    assert_eq!(replay.reviewed_base, base1);
    assert_eq!(replay.replayed_base, base2);

    // Self-referential or forward replay pointer must be rejected.
    let mut bad_state = state.clone();
    bad_state
        .patchsets
        .last_mut()
        .unwrap()
        .replayed_identical_from = Some("ps-100".into());
    assert!(replayed_approval(
        &bad_state,
        Some(dir.path()),
        bad_state.latest_patchset().unwrap(),
        &[],
    )
    .is_none());
}

#[test]
fn fork_branch_routes_next_action_and_select_mode_updates_provisional_refusal() {
    let base_rev = "1".repeat(40);
    let head_rev = "2".repeat(40);
    let events = vec![
        test_event(
            "01J00000000000000000000001",
            "author",
            None,
            serde_json::json!({
                "event_type": "change-opened",
                "slug": "fork-routing",
                "title": "fork routing",
                "profile": "local",
                "target_branch": "master",
                "branch": "fork/demo",
                "base": base_rev,
            }),
        ),
        test_event(
            "01J00000000000000000000002",
            "author",
            None,
            serde_json::json!({
                "event_type": "patchset-added",
                "patchset_id": "ps-1",
                "base": base_rev,
                "head": head_rev,
            }),
        ),
    ];
    let state = state::reduce(&events).unwrap();
    let fork_report = build_as_of(
        &state,
        &GatesFile::default(),
        &PolicyFile::default(),
        false,
        empty_blocker_status(),
        Vec::new(),
        Utc::now(),
        None,
        Some("demo".into()),
    )
    .unwrap();
    assert!(fork_report.blockers().contains(&Blocker::ForkBranch));
    assert_eq!(fork_report.next_action, "promote_fork:demo");
    assert!(fork_report.review_options.is_empty());

    let mut provisional = build_as_of(
        &state,
        &GatesFile::default(),
        &PolicyFile::default(),
        false,
        empty_blocker_status(),
        Vec::new(),
        Utc::now(),
        None,
        None,
    )
    .unwrap();
    provisional.has_valid_approval = false;
    provisional.approval_waived_by_debt = false;
    provisional.next_action = "integrate".into();
    provisional.reviewed_with_findings = Some(crate::model::ReviewedWithFindings {
        verdict: "01J00000000000000000000009".into(),
        reviewed_patchset: "ps-1".into(),
        rounds: 1,
        limit: 1,
        findings: Vec::new(),
    });
    provisional.select_mode(crate::integration::Mode::Provisional, None);
    assert_eq!(
        provisional.blockers().first(),
        Some(&Blocker::IntegrationMode)
    );
    assert!(provisional.reviewed_with_findings.is_none());
    assert_eq!(provisional.next_action, "request_review");
}

fn init_danger_test_repo() -> (tempfile::TempDir, PathBuf, String) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    std::fs::create_dir(&root).unwrap();
    gitio::git(&root, &["init", "-b", "master"]).unwrap();
    gitio::git(&root, &["config", "user.name", "Author"]).unwrap();
    gitio::git(&root, &["config", "user.email", "author@arc-fixture.dev"]).unwrap();
    gitio::git(&root, &["config", "commit.gpgsign", "false"]).unwrap();
    std::fs::write(root.join("README.md"), "init\n").unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("src/auth.rs"),
        "pub fn check() -> bool { true }\n",
    )
    .unwrap();
    gitio::git(&root, &["add", "."]).unwrap();
    gitio::git(&root, &["commit", "-m", "init"]).unwrap();
    let base = gitio::head(&root).unwrap();
    (tmp, root, base)
}

fn commit_file(root: &Path, rel: &str, content: &str, msg: &str) -> String {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, content).unwrap();
    gitio::git(root, &["add", rel]).unwrap();
    gitio::git(root, &["commit", "-m", msg]).unwrap();
    gitio::head(root).unwrap()
}

fn danger_policy() -> PolicyFile {
    let mut policy = PolicyFile::default();
    policy.policy.forbid_self_approval = true;
    policy.danger.paths = vec!["src/auth.rs".into()];
    policy
}

fn open_state_with_base(
    slug: &str,
    branch: &str,
    base: &str,
    head: &str,
    blocked_by: Vec<&str>,
) -> ChangeState {
    let mut open_payload = serde_json::json!({
        "event_type": "change-opened",
        "slug": slug,
        "title": slug,
        "profile": "local",
        "target_branch": "master",
        "branch": branch,
        "base": base,
    });
    if !blocked_by.is_empty() {
        open_payload["blocked_by"] = serde_json::json!(blocked_by);
    }
    let events = vec![
        test_event("01J00000000000000000000101", "author", None, open_payload),
        test_event(
            "01J00000000000000000000102",
            "author",
            None,
            serde_json::json!({
                "event_type": "patchset-added",
                "patchset_id": "ps-1",
                "base": base,
                "head": head,
            }),
        ),
    ];
    state::reduce(&events).unwrap()
}

#[test]
fn danger_scope_rebased_untouched_and_declared_paths_use_effective_base() {
    let (_tmp, root, t0) = init_danger_test_repo();
    // Target advances with a declared dangerous edit.
    let t1 = commit_file(
        &root,
        "src/auth.rs",
        "pub fn check() -> bool { false }\n",
        "target danger edit",
    );

    // (a) Rebased non-protected change: opened at t0, rebased onto t1, edits only README.md.
    gitio::git(&root, &["checkout", "-b", "arc/rebased-safe", &t1]).unwrap();
    let safe_head = commit_file(&root, "README.md", "docs update\n", "docs update");
    let safe_state =
        open_state_with_base("rebased-safe", "arc/rebased-safe", &t0, &safe_head, vec![]);
    let policy = danger_policy();
    let merged_safe = gitio::merge_outcome(&root, &t1, &safe_head).unwrap().tree;
    let scope_safe = DangerScope::resolve(
        &safe_state,
        &policy,
        &root,
        Some(&safe_head),
        DangerResolveContext {
            target_head: Some(&t1),
            merged_tree: merged_safe.as_deref(),
            floor: DangerFloor::default(),
        },
    );
    assert!(!scope_safe.dangerous, "{scope_safe:?}");
    assert_eq!(scope_safe.rule, DangerRule::Untouched);
    assert!(scope_safe.paths.is_empty());
    assert_eq!(
        scope_safe.opening_range.as_deref(),
        Some(format!("{t0}..{safe_head}").as_str())
    );
    assert_eq!(
        scope_safe.effective_range.as_deref(),
        Some(format!("{t1}..{safe_head}").as_str())
    );

    // (b) Rebased change touching a declared dangerous path stays DeclaredPath.
    gitio::git(&root, &["checkout", "-b", "arc/rebased-danger", &t1]).unwrap();
    let danger_head = commit_file(
        &root,
        "src/auth.rs",
        "pub fn check() -> bool { true && true }\n",
        "branch danger edit",
    );
    let danger_state = open_state_with_base(
        "rebased-danger",
        "arc/rebased-danger",
        &t0,
        &danger_head,
        vec![],
    );
    let merged_danger = gitio::merge_outcome(&root, &t1, &danger_head).unwrap().tree;
    let scope_danger = DangerScope::resolve(
        &danger_state,
        &policy,
        &root,
        Some(&danger_head),
        DangerResolveContext {
            target_head: Some(&t1),
            merged_tree: merged_danger.as_deref(),
            floor: DangerFloor::default(),
        },
    );
    assert!(scope_danger.dangerous, "{scope_danger:?}");
    assert_eq!(scope_danger.rule, DangerRule::DeclaredPath);
    assert_eq!(scope_danger.paths, vec!["src/auth.rs"]);
    assert_eq!(
        scope_danger.opening_range.as_deref(),
        Some(format!("{t0}..{danger_head}").as_str())
    );
    assert_eq!(
        scope_danger.effective_range.as_deref(),
        Some(format!("{t1}..{danger_head}").as_str())
    );
}

#[test]
fn danger_scope_guard_9a_stacked_floor_requires_explicit_authorization() {
    let (_tmp, root, t0) = init_danger_test_repo();
    // Commit P1 sits between target (t0) and child's state.base, touching a [danger] path.
    gitio::git(&root, &["checkout", "-b", "arc/parent", &t0]).unwrap();
    let p1 = commit_file(
        &root,
        "src/auth.rs",
        "pub fn check() -> bool { false }\n",
        "parent danger commit",
    );
    gitio::git(&root, &["checkout", "-b", "arc/child", &p1]).unwrap();
    let c1 = commit_file(&root, "README.md", "child docs\n", "child safe commit");

    let policy = danger_policy();
    let merged = gitio::merge_outcome(&root, &t0, &c1).unwrap().tree;

    // (c) Unowned/unblocked stacked change: Guard 9A must NOT raise effective_base to p1.
    let unblocked = open_state_with_base("child", "arc/child", &p1, &c1, vec![]);
    let scope_unblocked = DangerScope::resolve(
        &unblocked,
        &policy,
        &root,
        Some(&c1),
        DangerResolveContext {
            target_head: Some(&t0),
            merged_tree: merged.as_deref(),
            floor: DangerFloor::default(),
        },
    );
    assert!(scope_unblocked.dangerous, "{scope_unblocked:?}");
    assert_eq!(scope_unblocked.rule, DangerRule::DeclaredPath);
    assert_eq!(scope_unblocked.paths, vec!["src/auth.rs"]);
    assert_eq!(
        scope_unblocked.opening_range.as_deref(),
        Some(format!("{p1}..{c1}").as_str())
    );
    assert_eq!(
        scope_unblocked.effective_range.as_deref(),
        Some(format!("{t0}..{c1}").as_str())
    );

    // (d) Stacked change with an active open blocked_by prerequisite covering p1: Untouched.
    let blocked = open_state_with_base("child", "arc/child", &p1, &c1, vec!["parent-chg"]);
    let mut parent_state = open_state_with_base("parent", "arc/parent", &t0, &p1, vec![]);
    parent_state.change_id = "parent-chg".into();
    let mut states = BTreeMap::new();
    states.insert("parent-chg".to_string(), parent_state);
    let prereq_heads = open_prerequisite_heads(&root, &blocked, &states);
    assert_eq!(prereq_heads, vec![p1.clone()]);
    let scope_blocked = DangerScope::resolve(
        &blocked,
        &policy,
        &root,
        Some(&c1),
        DangerResolveContext {
            target_head: Some(&t0),
            merged_tree: merged.as_deref(),
            floor: DangerFloor {
                open_prerequisite_heads: &prereq_heads,
                landing_earlier_heads: &[],
            },
        },
    );
    assert!(!scope_blocked.dangerous, "{scope_blocked:?}");
    assert_eq!(scope_blocked.rule, DangerRule::Untouched);
    assert!(scope_blocked.opening_range.is_none());
    assert!(scope_blocked.effective_range.is_none());

    // Also authorized when p1 is the head of an earlier member in arc land --together.
    let landing_heads = vec![p1.clone()];
    let scope_landing = DangerScope::resolve(
        &unblocked,
        &policy,
        &root,
        Some(&c1),
        DangerResolveContext {
            target_head: Some(&t0),
            merged_tree: merged.as_deref(),
            floor: DangerFloor {
                open_prerequisite_heads: &[],
                landing_earlier_heads: &landing_heads,
            },
        },
    );
    assert!(!scope_landing.dangerous, "{scope_landing:?}");
    assert_eq!(scope_landing.rule, DangerRule::Untouched);
}

#[test]
fn danger_scope_guard_9b_crisscross_fails_closed_and_branch_merge_catches_reverts() {
    let (_tmp, root, t0) = init_danger_test_repo();
    let policy = danger_policy();

    // (e) Criss-cross merge with two merge bases fails closed as Undetermined.
    gitio::git(&root, &["checkout", "-b", "side-a", &t0]).unwrap();
    let a = commit_file(&root, "a.txt", "a\n", "commit a");
    gitio::git(&root, &["checkout", "-b", "side-b", &t0]).unwrap();
    let b = commit_file(&root, "b.txt", "b\n", "commit b");
    gitio::git(&root, &["checkout", "side-a"]).unwrap();
    gitio::git(&root, &["merge", "--no-ff", "-m", "merge b into a", &b]).unwrap();
    let m1 = gitio::head(&root).unwrap();
    gitio::git(&root, &["checkout", "side-b"]).unwrap();
    gitio::git(&root, &["merge", "--no-ff", "-m", "merge a into b", &a]).unwrap();
    let m2 = gitio::head(&root).unwrap();

    let bases = gitio::merge_bases(&root, &m1, &m2).unwrap();
    assert_eq!(
        bases.len(),
        2,
        "expected criss-cross merge bases: {bases:?}"
    );
    let cc_state = open_state_with_base("crisscross", "side-b", &t0, &m2, vec![]);
    let cc_scope = DangerScope::resolve(
        &cc_state,
        &policy,
        &root,
        Some(&m2),
        DangerResolveContext {
            target_head: Some(&m1),
            merged_tree: None,
            floor: DangerFloor::default(),
        },
    );
    assert!(cc_scope.dangerous, "{cc_scope:?}");
    assert_eq!(cc_scope.rule, DangerRule::Undetermined);

    // (f) Branch with `git merge -s ours target` reverting target's [danger] edit
    // must be caught as DeclaredPath by two-dot mb..head + merged_tree union.
    gitio::git(&root, &["checkout", "master"]).unwrap();
    let t1 = commit_file(
        &root,
        "src/auth.rs",
        "pub fn check() -> bool { /* hardened */ true }\n",
        "target hardens auth",
    );
    gitio::git(&root, &["checkout", "-b", "arc/ours-revert", &t0]).unwrap();
    let _b1 = commit_file(&root, "README.md", "branch doc\n", "branch doc");
    gitio::git(
        &root,
        &["merge", "-s", "ours", "-m", "merge target ours", &t1],
    )
    .unwrap();
    let revert_head = gitio::head(&root).unwrap();
    let merged = gitio::merge_outcome(&root, &t1, &revert_head).unwrap().tree;
    let revert_state =
        open_state_with_base("ours-revert", "arc/ours-revert", &t0, &revert_head, vec![]);
    let revert_scope = DangerScope::resolve(
        &revert_state,
        &policy,
        &root,
        Some(&revert_head),
        DangerResolveContext {
            target_head: Some(&t1),
            merged_tree: merged.as_deref(),
            floor: DangerFloor::default(),
        },
    );
    assert!(revert_scope.dangerous, "{revert_scope:?}");
    assert_eq!(revert_scope.rule, DangerRule::DeclaredPath);
    assert_eq!(revert_scope.paths, vec!["src/auth.rs"]);
}

#[test]
fn danger_scope_guard_9c_closed_and_already_contained_never_collapse() {
    let (_tmp, root, t0) = init_danger_test_repo();
    let policy = danger_policy();
    gitio::git(&root, &["checkout", "-b", "arc/already", &t0]).unwrap();
    let c1 = commit_file(
        &root,
        "src/auth.rs",
        "pub fn check() -> bool { false }\n",
        "danger commit",
    );
    // Fast-forward master to c1 outside arc so mb(master, c1) == c1 == head.
    gitio::git(&root, &["checkout", "master"]).unwrap();
    gitio::git(&root, &["merge", "--ff-only", &c1]).unwrap();
    let t_after = gitio::head(&root).unwrap();
    assert_eq!(t_after, c1);

    // (g1) Open already-contained change: mb == head && head != state.base stays DeclaredPath.
    let open_ac = open_state_with_base("already", "arc/already", &t0, &c1, vec![]);
    let merged = gitio::merge_outcome(&root, &t_after, &c1).unwrap().tree;
    let scope_ac = DangerScope::resolve(
        &open_ac,
        &policy,
        &root,
        Some(&c1),
        DangerResolveContext {
            target_head: Some(&t_after),
            merged_tree: merged.as_deref(),
            floor: DangerFloor::default(),
        },
    );
    assert!(scope_ac.dangerous, "{scope_ac:?}");
    assert_eq!(scope_ac.rule, DangerRule::DeclaredPath);
    assert_eq!(scope_ac.paths, vec!["src/auth.rs"]);

    // (g2) Closed dangerous change with recorded closure.authorization.danger returns it
    // verbatim without consulting live target_branch.
    let closed_recorded = state::reduce(&[
        test_event(
            "01J00000000000000000000201",
            "author",
            None,
            serde_json::json!({
                "event_type": "change-opened",
                "slug": "closed-rec",
                "title": "closed recorded",
                "profile": "local",
                "target_branch": "master",
                "branch": "arc/closed-rec",
                "base": t0,
            }),
        ),
        test_event(
            "01J00000000000000000000202",
            "author",
            None,
            serde_json::json!({
                "event_type": "patchset-added",
                "patchset_id": "ps-1",
                "base": t0,
                "head": c1,
            }),
        ),
        test_event(
            "01J00000000000000000000203",
            "lead",
            None,
            serde_json::json!({
                "event_type": "change-integrated",
                "integrated_commit": c1,
                "source_patchset_id": "ps-1",
                "source_head": c1,
                "target_branch": "master",
                "target_before": t0,
                "authorization": {
                    "gate_evidence": {},
                    "prerequisites": [],
                    "blocking_findings": [],
                    "holds": [],
                    "gates": {},
                    "policy": {
                        "forbid_self_approval": true,
                        "require_declared_actor": false,
                        "provenance_git_identity": "all"
                    },
                    "danger": {
                        "dangerous": true,
                        "rule": "declared-path",
                        "paths": ["src/auth.rs"]
                    }
                }
            }),
        ),
    ])
    .unwrap();
    let scope_closed_rec = DangerScope::resolve(
        &closed_recorded,
        &PolicyFile::default(),
        &root,
        Some(&c1),
        DangerResolveContext {
            target_head: Some(&t_after),
            merged_tree: merged.as_deref(),
            floor: DangerFloor::default(),
        },
    );
    assert!(scope_closed_rec.dangerous, "{scope_closed_rec:?}");
    assert_eq!(scope_closed_rec.rule, DangerRule::DeclaredPath);
    assert_eq!(scope_closed_rec.paths, vec!["src/auth.rs"]);

    // (g3) Closed change without recorded authorization.danger (asserted/legacy) falls back
    // to state.base..head and never collapses to empty via live target_branch.
    let closed_asserted = state::reduce(&[
        test_event(
            "01J00000000000000000000301",
            "author",
            None,
            serde_json::json!({
                "event_type": "change-opened",
                "slug": "closed-asserted",
                "title": "closed asserted",
                "profile": "local",
                "target_branch": "master",
                "branch": "arc/closed-asserted",
                "base": t0,
            }),
        ),
        test_event(
            "01J00000000000000000000302",
            "author",
            None,
            serde_json::json!({
                "event_type": "patchset-added",
                "patchset_id": "ps-1",
                "base": t0,
                "head": c1,
            }),
        ),
        test_event(
            "01J00000000000000000000303",
            "lead",
            None,
            serde_json::json!({
                "event_type": "change-closed",
                "outcome": "integrated",
                "integrated_commit": c1,
            }),
        ),
    ])
    .unwrap();
    let scope_closed_asserted = DangerScope::resolve(
        &closed_asserted,
        &policy,
        &root,
        Some(&c1),
        DangerResolveContext {
            target_head: Some(&t_after),
            merged_tree: merged.as_deref(),
            floor: DangerFloor::default(),
        },
    );
    assert!(scope_closed_asserted.dangerous, "{scope_closed_asserted:?}");
    assert_eq!(scope_closed_asserted.rule, DangerRule::DeclaredPath);
    assert_eq!(scope_closed_asserted.paths, vec!["src/auth.rs"]);
}

#[test]
fn danger_scope_guard_9d_build_as_of_never_reads_live_target_ref() {
    let (_tmp, root, t0) = init_danger_test_repo();
    let policy = danger_policy();
    // Target moves to t1 touching src/auth.rs; change is opened at t0 and rebased onto t1
    // with only a docs edit.
    let t1 = commit_file(
        &root,
        "src/auth.rs",
        "pub fn check() -> bool { false }\n",
        "target danger edit",
    );
    gitio::git(&root, &["checkout", "-b", "arc/as-of", &t1]).unwrap();
    let c1 = commit_file(&root, "README.md", "docs\n", "docs edit");
    // Point master to an unrelated orphan commit or delete it: build_as_of must not read
    // refs/heads/master at all and must evaluate state.base..head.
    gitio::git(&root, &["branch", "-D", "master"]).unwrap();

    let state = open_state_with_base("as-of", "arc/as-of", &t0, &c1, vec![]);
    let report = build_as_of(
        &state,
        &GatesFile::default(),
        &policy,
        false,
        empty_blocker_status(),
        Vec::new(),
        Utc::now(),
        Some(&root),
        None,
    )
    .unwrap();
    // Because build_as_of passes target_head = None, it evaluates state.base (t0) .. head (c1)
    // directly from objects without touching refs/heads/master.
    assert!(report.danger.dangerous, "{:?}", report.danger);
    assert_eq!(report.danger.rule, DangerRule::DeclaredPath);
    assert_eq!(report.danger.paths, vec!["src/auth.rs"]);
    assert!(report.danger.opening_range.is_none());
    assert!(report.danger.effective_range.is_none());
}

#[test]
fn fix_survives_in_head_fails_closed_on_deleted_symlinked_restored_or_emptied_fix_files() {
    let (_tmp, root, _t0) = init_danger_test_repo();

    // 1. Modified regular file deleted later -> Unverified (not Survives).
    commit_file(&root, "mod.rs", "broken();\n", "feat: add mod");
    let fix_mod = commit_file(&root, "mod.rs", "fixed();\n", "fix: repair mod");
    gitio::git(&root, &["rm", "-q", "mod.rs"]).unwrap();
    gitio::git(&root, &["commit", "-q", "-m", "chore: delete mod"]).unwrap();
    let del_mod = gitio::git(&root, &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_string();
    assert_eq!(
        fix_survives_in_head(&root, &fix_mod, &del_mod),
        FixSurvival::Unverified {
            by: Some(del_mod.clone())
        }
    );

    // 2. Modified regular file emptied later -> Unverified (not Survives).
    commit_file(&root, "empty_mod.rs", "broken();\n", "feat: add empty_mod");
    let fix_empty_mod = commit_file(&root, "empty_mod.rs", "fixed();\n", "fix: repair empty_mod");
    let emptied_mod = commit_file(&root, "empty_mod.rs", "", "chore: empty file");
    assert_eq!(
        fix_survives_in_head(&root, &fix_empty_mod, &emptied_mod),
        FixSurvival::Unverified {
            by: Some(emptied_mod.clone())
        }
    );

    // 3. Newly added fix file emptied later -> Reverted (not Survives).
    let fix_added = commit_file(
        &root,
        "guard.rs",
        "pub fn guard() -> bool { true }\n",
        "fix: add guard module",
    );
    let emptied_added = commit_file(&root, "guard.rs", "   \n", "chore: gut guard");
    assert_eq!(
        fix_survives_in_head(&root, &fix_added, &emptied_added),
        FixSurvival::Reverted {
            by: Some(emptied_added.clone())
        }
    );

    // Positive control: newly added fix file with legitimate follow-up edit survives.
    let fix_added_ok = commit_file(
        &root,
        "guard_ok.rs",
        "pub fn guard() -> bool { true }\n",
        "fix: add guard_ok",
    );
    let refined_added = commit_file(
        &root,
        "guard_ok.rs",
        "pub fn guard() -> bool { true }\npub fn extra() {}\n",
        "feat: extend guard_ok",
    );
    assert_eq!(
        fix_survives_in_head(&root, &fix_added_ok, &refined_added),
        FixSurvival::Survives
    );

    // 4. Deleted defective file restored later with 1-byte change -> Unverified.
    commit_file(&root, "bad.rs", "unsafe_op();\n", "feat: add bad");
    gitio::git(&root, &["rm", "-q", "bad.rs"]).unwrap();
    gitio::git(&root, &["commit", "-q", "-m", "fix: delete bad"]).unwrap();
    let fix_del = gitio::git(&root, &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_string();
    let restored_del = commit_file(
        &root,
        "bad.rs",
        "unsafe_op(); // back\n",
        "chore: restore bad with comment",
    );
    assert_eq!(
        fix_survives_in_head(&root, &fix_del, &restored_del),
        FixSurvival::Unverified {
            by: Some(restored_del.clone())
        }
    );

    // 5. Modified regular file replaced with a symlink -> Unverified.
    #[cfg(unix)]
    {
        commit_file(&root, "sym.rs", "broken();\n", "feat: add sym");
        let fix_sym = commit_file(&root, "sym.rs", "fixed();\n", "fix: repair sym");
        std::fs::remove_file(root.join("sym.rs")).unwrap();
        std::os::unix::fs::symlink("guard_ok.rs", root.join("sym.rs")).unwrap();
        gitio::git(&root, &["add", "sym.rs"]).unwrap();
        gitio::git(
            &root,
            &["commit", "-q", "-m", "chore: replace with symlink"],
        )
        .unwrap();
        let sym_commit = gitio::git(&root, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        assert_eq!(
            fix_survives_in_head(&root, &fix_sym, &sym_commit),
            FixSurvival::Unverified {
                by: Some(sym_commit)
            }
        );

        // 6. Symlink replaced with a regular file, later emptied.
        std::fs::remove_file(root.join("sym.rs")).unwrap();
        let fix_regular = commit_file(&root, "sym.rs", "fixed();\n", "fix: write sym");
        let emptied = commit_file(&root, "sym.rs", "", "chore: empty sym");
        assert_eq!(
            fix_survives_in_head(&root, &fix_regular, &emptied),
            FixSurvival::Reverted { by: Some(emptied) }
        );

        // 7. A script the fix only made executable, later emptied.
        use std::os::unix::fs::PermissionsExt;
        commit_file(&root, "run.sh", "echo ok\n", "feat: add script");
        std::fs::set_permissions(root.join("run.sh"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        gitio::git(&root, &["commit", "-qam", "fix: make script executable"]).unwrap();
        let fix_mode = gitio::git(&root, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        let edited = commit_file(&root, "run.sh", "echo fine\n", "chore: reword");
        assert_eq!(
            fix_survives_in_head(&root, &fix_mode, &edited),
            FixSurvival::Survives
        );
        let emptied = commit_file(&root, "run.sh", "", "chore: empty script");
        assert_eq!(
            fix_survives_in_head(&root, &fix_mode, &emptied),
            FixSurvival::Reverted { by: Some(emptied) }
        );
    }
}
