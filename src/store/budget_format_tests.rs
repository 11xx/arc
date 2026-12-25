use super::*;

/// Claim: batch adoption and imported batch fields fence readers and stale
/// writers through format 10. Rejects a pre-batch binary accepting receipts
/// or authorization whose safety depends on measured concurrency.
#[test]
fn concurrency_adoption_fences_pre_batch_readers_and_importers() {
    for imported in [false, true] {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join("config.json"),
            serde_json::to_vec(&StoreConfig {
                schema_version: 10,
                repository_id: "fixture".into(),
                created_at: chrono::Utc::now(),
            })
            .unwrap(),
        )
        .unwrap();
        let store = Store::open_at(root.path()).unwrap().unwrap();
        let stale = Store::open_at(root.path()).unwrap().unwrap();
        if imported {
            store
                .stamp_format_for_value(Some(
                    &serde_json::json!({"authorization": {"gates": {"a": {"concurrent": true}}}}),
                ))
                .unwrap();
        } else {
            store.adopt_concurrency().unwrap();
        }
        let _lock = stale.lock_format().unwrap();
        let config: StoreConfig =
            serde_json::from_slice(&fs::read(root.path().join("config.json")).unwrap()).unwrap();
        assert_eq!(config.schema_version, 11);
        assert!(ensure_readable_format_at(config.schema_version, 10).is_err());
        assert!(ensure_readable_format_at(config.schema_version, 11).is_ok());
    }
}

/// Claim: base-pass adoption fences all pre-S6 readers, including a writer
/// opened before adoption when it rechecks its format under the write lock.
/// Rejects reusing format 9 with executables that do not understand base passes.
#[test]
fn base_pass_adoption_fences_budget_aware_and_stale_readers() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("config.json"),
        serde_json::to_vec(&StoreConfig {
            schema_version: 9,
            repository_id: "fixture".into(),
            created_at: chrono::Utc::now(),
        })
        .unwrap(),
    )
    .unwrap();
    let store = Store::open_at(root.path()).unwrap().unwrap();
    let stale = Store::open_at(root.path()).unwrap().unwrap();
    store.adopt_base_passes().unwrap();
    let _lock = stale.lock_format().unwrap();
    let config: StoreConfig =
        serde_json::from_slice(&fs::read(root.path().join("config.json")).unwrap()).unwrap();
    assert_eq!(config.schema_version, 10);
    assert!(ensure_readable_format_at(config.schema_version, 9).is_err());
    assert!(ensure_readable_format_at(config.schema_version, 10).is_ok());
}

/// Claim: adopting budgets fences every reader through format 8, while a
/// budget-free ledger keeps its format. Rejects adoption that an executable
/// ignoring budget keys can still open and authorize.
#[test]
fn budget_adoption_fences_older_readers_only_when_needed() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::discover(dir.path());
    assert!(store.is_err());
    for budgeted in [false, true] {
        let root = dir.path().join(if budgeted { "budgeted" } else { "plain" });
        fs::create_dir(&root).unwrap();
        fs::write(
            root.join("config.json"),
            serde_json::to_vec(&StoreConfig {
                schema_version: 1,
                repository_id: "fixture".into(),
                created_at: chrono::Utc::now(),
            })
            .unwrap(),
        )
        .unwrap();
        let store = Store::open_at(&root).unwrap().unwrap();
        if budgeted {
            store.adopt_budgets().unwrap();
        }
        let config: StoreConfig =
            serde_json::from_slice(&fs::read(root.join("config.json")).unwrap()).unwrap();
        assert_eq!(config.schema_version, if budgeted { 9 } else { 1 });
        assert_eq!(
            ensure_readable_format_at(config.schema_version, 8).is_err(),
            budgeted
        );
    }
}

/// Claim: budget-mode (`advisory`/`hard`) and `advisory-overrun` receipts
/// stamp store format 17 locally and on import, fencing format <= 16
/// readers, while legacy-only receipts keep their prior format and closed-
/// change caching round-trips the typed fields intact.
#[test]
fn budget_mode_adoption_fences_format_16_readers_and_preserves_closed_cache() {
    use crate::gate_budget::{BudgetAcceptanceBasis, BudgetJudgement, BudgetMode, BudgetVerdict};

    // 1. Typed payload & imported JSON stamping for advisory-overrun, advisory, and hard.
    for case in [
        "typed-advisory-overrun",
        "typed-hard",
        "import-advisory-overrun",
        "import-budget-mode-advisory",
        "import-budget-mode-hard",
        "import-batch-advisory",
        "legacy-within-budget",
    ] {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join("config.json"),
            serde_json::to_vec(&StoreConfig {
                schema_version: 16,
                repository_id: "fixture".into(),
                created_at: chrono::Utc::now(),
            })
            .unwrap(),
        )
        .unwrap();
        let store = Store::open_at(root.path()).unwrap().unwrap();
        let expect_17 = case != "legacy-within-budget";
        match case {
            "typed-advisory-overrun" => {
                let event: Event = serde_json::from_value(serde_json::json!({
                    "schema_version": crate::model::SCHEMA_VERSION,
                    "event_id": "01J00000000000000000000001",
                    "repository_id": "fixture",
                    "change_id": "chg",
                    "actor": "tester",
                    "created_at": "2026-10-01T00:00:00Z",
                    "event_type": "verification-recorded",
                    "gate": "unit",
                    "revision": "a".repeat(40),
                    "tree": "b".repeat(40),
                    "tested_tree": "b".repeat(40),
                    "command": "true",
                    "result": "pass",
                    "exit_code": 0,
                    "attested": false,
                    "worktree_dirty": false,
                    "tree_moved": false,
                    "timed_out": false,
                    "hostname": "host",
                    "run_ms": 12000,
                    "budget_at_run": BudgetJudgement {
                        excuse: None,
                        suspension: None,
                        raise_allowance_ms: None,
                        raise_budget_max_ms: None,
                        budget_mode: Some(BudgetMode::Advisory),
                        budget_acceptance_basis: Some(
                            BudgetAcceptanceBasis::AdvisoryOverrun,
                        ),
                        verdict: BudgetVerdict::AdvisoryOverrun,
                        budget_ms: Some(10_000),
                        run_ms: Some(12_000),
                        excess_ms: Some(2_000),
                        sources: Vec::new(),
                    }
                }))
                .unwrap();
                store.stamp_format_for(&event.payload).unwrap();
            }
            "typed-hard" => {
                let event: Event = serde_json::from_value(serde_json::json!({
                    "schema_version": crate::model::SCHEMA_VERSION,
                    "event_id": "01J00000000000000000000001",
                    "repository_id": "fixture",
                    "change_id": "chg",
                    "actor": "tester",
                    "created_at": "2026-10-01T00:00:00Z",
                    "event_type": "verification-recorded",
                    "gate": "unit",
                    "revision": "a".repeat(40),
                    "tree": "b".repeat(40),
                    "tested_tree": "b".repeat(40),
                    "command": "true",
                    "result": "pass",
                    "exit_code": 0,
                    "attested": false,
                    "worktree_dirty": false,
                    "tree_moved": false,
                    "timed_out": false,
                    "hostname": "host",
                    "run_ms": 9000,
                    "budget_at_run": BudgetJudgement {
                        excuse: None,
                        suspension: None,
                        raise_allowance_ms: None,
                        raise_budget_max_ms: None,
                        budget_mode: Some(BudgetMode::Hard),
                        budget_acceptance_basis: Some(BudgetAcceptanceBasis::WithinBudget),
                        verdict: BudgetVerdict::WithinBudget,
                        budget_ms: Some(10_000),
                        run_ms: Some(9_000),
                        excess_ms: Some(0),
                        sources: Vec::new(),
                    }
                }))
                .unwrap();
                store.stamp_format_for(&event.payload).unwrap();
            }
            "import-advisory-overrun" => {
                store
                    .stamp_format_for_value(Some(&serde_json::json!({
                        "event_type": "verification-recorded",
                        "budget_at_run": { "verdict": "advisory-overrun" }
                    })))
                    .unwrap();
            }
            "import-budget-mode-advisory" => {
                store
                    .stamp_format_for_value(Some(&serde_json::json!({
                        "event_type": "change-integrated",
                        "authorization": { "gates": { "unit": { "budget_mode": "advisory" } } }
                    })))
                    .unwrap();
            }
            "import-budget-mode-hard" => {
                store
                    .stamp_format_for_value(Some(&serde_json::json!({
                        "event_type": "change-integrated",
                        "authorization": { "gates": { "unit": { "budget_mode": "hard" } } }
                    })))
                    .unwrap();
            }
            "import-batch-advisory" => {
                let batch = ImportBatch {
                    schema: "arc-import-batch/1".into(),
                    change_id: "chg-1".into(),
                    events: vec![serde_json::json!({
                        "schema_version": crate::model::SCHEMA_VERSION,
                        "event_id": "01J00000000000000000000001",
                        "repository_id": "foreign",
                        "change_id": "chg-1",
                        "actor": "tester",
                        "created_at": "2026-10-01T00:00:00Z",
                        "event_type": "verification-recorded",
                        "budget_at_run": {
                            "verdict": "advisory-overrun",
                            "budget_mode": "advisory",
                            "budget_acceptance_basis": "advisory-overrun"
                        }
                    })],
                    repository_events: Vec::new(),
                    authorization: None,
                };
                store.publish_import(&batch).unwrap();
            }
            "legacy-within-budget" => {
                store
                    .stamp_format_for_value(Some(&serde_json::json!({
                        "event_type": "verification-recorded",
                        "budget_at_run": { "verdict": "within-budget", "budget_ms": 10000 }
                    })))
                    .unwrap();
            }
            _ => unreachable!(),
        }
        let config: StoreConfig =
            serde_json::from_slice(&fs::read(root.path().join("config.json")).unwrap()).unwrap();
        assert_eq!(
            config.schema_version,
            if expect_17 { 17 } else { 16 },
            "{case}"
        );
        assert_eq!(
            ensure_readable_format_at(config.schema_version, 16).is_err(),
            expect_17,
            "{case}"
        );
        assert!(ensure_readable_format_at(config.schema_version, 17).is_ok());
    }

    // 2. Closed-change cache round-trips BudgetJudgement with AdvisoryOverrun + mode + basis.
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("config.json"),
        serde_json::to_vec(&StoreConfig {
            schema_version: 1,
            repository_id: "cache-repo".into(),
            created_at: chrono::Utc::now(),
        })
        .unwrap(),
    )
    .unwrap();
    let store = Store::open_at(dir.path()).unwrap().unwrap();
    let change_id = "closed-advisory-1";
    let events_dir = dir.path().join("changes").join(change_id).join("events");
    fs::create_dir_all(&events_dir).unwrap();
    let mut seq = 1u32;
    let mut write_ev = |payload: serde_json::Value| {
        let id = format!("01J0000000000000000000{:04}", seq);
        seq += 1;
        let mut obj = serde_json::json!({
            "schema_version": crate::model::SCHEMA_VERSION,
            "event_id": id,
            "repository_id": "cache-repo",
            "change_id": change_id,
            "actor": "tester",
            "created_at": "2026-10-01T00:00:00Z",
        });
        obj.as_object_mut()
            .unwrap()
            .extend(payload.as_object().unwrap().clone());
        fs::write(
            events_dir.join(format!("{id}.json")),
            serde_json::to_vec(&obj).unwrap(),
        )
        .unwrap();
    };
    write_ev(serde_json::json!({
        "event_type": "change-opened",
        "slug": "closed-advisory",
        "title": "Closed Advisory",
        "profile": "local",
        "target_branch": "master",
        "branch": "arc/closed-advisory",
        "base": "a".repeat(40),
        "blocked_by": [],
        "tags": []
    }));
    write_ev(serde_json::json!({
        "event_type": "verification-recorded",
        "gate": "unit",
        "revision": "a".repeat(40),
        "tree": "b".repeat(40),
        "tested_tree": "b".repeat(40),
        "command": "true",
        "result": "pass",
        "exit_code": 0,
        "attested": false,
        "worktree_dirty": false,
        "tree_moved": false,
        "timed_out": false,
        "hostname": "host",
        "run_ms": 12000,
        "budget_at_run": {
            "verdict": "advisory-overrun",
            "budget_mode": "advisory",
            "budget_acceptance_basis": "advisory-overrun",
            "budget_ms": 10000,
            "run_ms": 12000,
            "excess_ms": 2000,
            "sources": []
        }
    }));
    write_ev(serde_json::json!({
        "event_type": "change-closed",
        "outcome": "abandoned"
    }));
    let cold = store.state(change_id).unwrap();
    let warm = store.state(change_id).unwrap();
    let cold_b = cold.verifications[0]
        .timing
        .budget_at_run
        .as_deref()
        .unwrap();
    let warm_b = warm.verifications[0]
        .timing
        .budget_at_run
        .as_deref()
        .unwrap();
    assert_eq!(cold_b, warm_b);
    assert_eq!(warm_b.verdict, BudgetVerdict::AdvisoryOverrun);
    assert_eq!(warm_b.budget_mode, Some(BudgetMode::Advisory));
    assert_eq!(
        warm_b.budget_acceptance_basis,
        Some(BudgetAcceptanceBasis::AdvisoryOverrun)
    );
}

#[test]
fn closed_cache_round_trips_gate_budget_authorizations_and_normalized_mode() {
    use crate::gate_budget::{BudgetAcceptanceBasis, BudgetMode, BudgetSurface};
    let dir = tempfile::tempdir().unwrap();
    let store = Store::for_tests(dir.path());
    let change_id = "chg-cache-auth";
    let repo_id = store.repository_id.clone();
    let dir_ev = store.root.join("changes").join(change_id).join("events");
    std::fs::create_dir_all(&dir_ev).unwrap();
    let mut seq = 1_u32;
    let mut write_ev = |payload: serde_json::Value| {
        let id = format!("01ARZ3NDEKTSV4RRFFQ69G5F{seq:02}");
        seq += 1;
        let mut obj = serde_json::json!({
            "schema_version": 17,
            "event_id": id,
            "repository_id": repo_id,
            "change_id": change_id,
            "actor": "tester",
            "created_at": format!("2026-12-13T00:00:{seq:02}Z"),
        });
        for (k, v) in payload.as_object().unwrap() {
            obj.as_object_mut().unwrap().insert(k.clone(), v.clone());
        }
        std::fs::write(
            dir_ev.join(format!("{id}.json")),
            serde_json::to_vec(&obj).unwrap(),
        )
        .unwrap();
    };
    write_ev(serde_json::json!({
        "event_type": "change-opened",
        "slug": "cache-auth",
        "title": "cache auth",
        "profile": "local",
        "branch": "arc/cache-auth",
        "target_branch": "master",
        "base": "a".repeat(40),
        "blocked_by": [],
        "tags": []
    }));
    write_ev(serde_json::json!({
        "event_type": "change-integrated",
        "integrated_commit": "a".repeat(40),
        "source_patchset_id": "ps-1",
        "source_head": "a".repeat(40),
        "target_branch": "master",
        "target_before": "a".repeat(40),
        "authorization": {
            "verdict_event_id": "v1",
            "gate_evidence": { "unit": "ev1" },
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
        }
    }));
    let cold = store.state(change_id).unwrap();
    let warm = store.state(change_id).unwrap();
    let cold_auth = cold
        .closure
        .as_ref()
        .unwrap()
        .authorization
        .as_ref()
        .unwrap();
    let warm_auth = warm
        .closure
        .as_ref()
        .unwrap()
        .authorization
        .as_ref()
        .unwrap();
    assert_eq!(cold_auth, warm_auth);
    let unit = &warm_auth.gate_budget_authorizations["unit"];
    assert_eq!(unit.budget_mode, BudgetMode::Advisory);
    assert_eq!(unit.effective_mode, BudgetMode::Advisory);
    assert_eq!(unit.surface, BudgetSurface::Integration);
    assert_eq!(
        unit.budget_acceptance_basis,
        BudgetAcceptanceBasis::AdvisoryOverrun
    );
    assert_eq!(unit.effective_budget_ms, Some(10_000));
    assert_eq!(unit.run_ms, Some(12_000));
    assert_eq!(unit.excess_ms, Some(2_000));
    assert_eq!(
        warm_auth.gates["unit"].budget_mode,
        Some(BudgetMode::Advisory)
    );
}

#[test]
fn stamp_format_for_base_pass_payloads_requires_format_ten() {
    let zero = "0".repeat(40);
    let dummy_digest = format!("sha256:{}", "a".repeat(64));
    let baseline = crate::base_pass::Baseline {
        project_id: "repo".into(),
        repository_id: "repo".into(),
        target: "master".into(),
        revision: zero.clone(),
        tree: zero.clone(),
        profile: "local".into(),
        completion: crate::base_pass::Completion {
            event_id: "01J00000000000000000000003".into(),
            repository_id: "repo".into(),
            digest: dummy_digest.clone(),
            event_type: "change-integrated".into(),
            target: "master".into(),
            revision: zero.clone(),
            gate_evidence: BTreeMap::new(),
        },
        gates: BTreeMap::new(),
    };
    let reuse = crate::base_pass::Reuse {
        baseline_event_id: "01J00000000000000000000004".into(),
        baseline_digest: dummy_digest,
        gate: "unit".into(),
        revision: zero.clone(),
        tree: zero.clone(),
        against_target: None,
        changed_paths: Vec::new(),
        algorithm: "arc-base-paths/1".into(),
        target_revision: zero.clone(),
    };
    let payloads = [
        (
            "gate-baseline-recorded",
            Payload::GateBaselineRecorded {
                baseline: Box::new(baseline),
            },
        ),
        (
            "verification-base-reused",
            Payload::VerificationBaseReused {
                run_id: "01J00000000000000000000005".into(),
                gate: "unit".into(),
                revision: zero.clone(),
                tree: zero,
                witness: Box::new(reuse),
            },
        ),
    ];
    for (label, payload) in payloads {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join("config.json"),
            serde_json::to_vec(&StoreConfig {
                schema_version: 9,
                repository_id: "repo".into(),
                created_at: chrono::Utc::now(),
            })
            .unwrap(),
        )
        .unwrap();
        let store = Store::open_at(root.path()).unwrap().unwrap();
        store.stamp_format_for(&payload).unwrap();
        let config: StoreConfig =
            serde_json::from_slice(&fs::read(root.path().join("config.json")).unwrap()).unwrap();
        assert_eq!(config.schema_version, 10, "{label}");
        assert!(
            ensure_readable_format_at(config.schema_version, 9).is_err(),
            "{label} must fence format-9 readers"
        );
    }
}

#[test]
fn warm_repo_inputs_reads_verification_base_reused_without_unreadable_warning() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    let run_git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .current_dir(repo)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    run_git(&["init", "-b", "master"]);
    run_git(&["config", "user.name", "Tester"]);
    run_git(&["config", "user.email", "tester@example.com"]);
    fs::create_dir_all(repo.join(".arc")).unwrap();
    fs::write(
        repo.join(".arc/gates.toml"),
        "[selection]\nbase_passes = true\ninert = ['**/*.md']\n[gates.unit]\ncommand = 'true'\npaths = ['src/']\nevents = ['integration']\n",
    )
    .unwrap();
    run_git(&["add", ".arc/gates.toml"]);
    run_git(&["commit", "-m", "init gates"]);
    let base_commit = run_git(&["rev-parse", "HEAD"]);
    let base_tree = run_git(&["rev-parse", "HEAD^{tree}"]);

    fs::write(repo.join("notes.md"), "doc only\n").unwrap();
    run_git(&["add", "notes.md"]);
    run_git(&["commit", "-m", "docs change"]);
    let head_commit = run_git(&["rev-parse", "HEAD"]);
    let head_tree = run_git(&["rev-parse", "HEAD^{tree}"]);

    let gates = crate::gates::load_at(repo, &base_commit).unwrap();
    let gate = &gates.gates["unit"];
    let declaration = crate::gates::declaration_value(gate);
    let identity = crate::gates::declaration_identity(gate);

    let now = chrono::Utc::now();
    let make_id =
        |seq: u64| ulid::Ulid::from_parts(1_700_000_000_000 + seq * 1000, seq as u128).to_string();
    let run_id = make_id(1);
    let exec_id = make_id(2);
    let completion_id = make_id(3);
    let baseline_id = make_id(4);
    let opened_id = make_id(5);
    let change_run_id = make_id(6);
    let reuse_id = make_id(7);

    let baseline = crate::base_pass::Baseline {
        project_id: "repo".into(),
        repository_id: "repo".into(),
        target: "master".into(),
        revision: base_commit.clone(),
        tree: base_tree.clone(),
        profile: "local".into(),
        completion: crate::base_pass::Completion {
            event_id: completion_id,
            repository_id: "repo".into(),
            digest: format!("sha256:{}", "a".repeat(64)),
            event_type: "change-integrated".into(),
            target: "master".into(),
            revision: base_commit.clone(),
            gate_evidence: BTreeMap::from([("unit".into(), exec_id.clone())]),
        },
        gates: BTreeMap::from([(
            "unit".into(),
            crate::base_pass::Entry {
                declaration,
                identity: identity.clone(),
                authorized_identity: identity.clone(),
                budget_ms: None,
                execution: crate::base_pass::Execution {
                    event_id: exec_id,
                    digest: format!("sha256:{}", "b".repeat(64)),
                    repository_id: "repo".into(),
                    change_id: "prior-chg".into(),
                    created_at: now,
                    gate: Some("unit".into()),
                    run_id: Some(run_id.clone()),
                    revision: base_commit.clone(),
                    tree: Some(base_tree.clone()),
                    tested_tree: Some(base_tree),
                    declaration: Some(identity),
                    command: "true".into(),
                    timeout_seconds: None,
                    result: crate::model::VerifyResult::Pass,
                    exit_code: Some(0),
                    attested: false,
                    worktree_dirty: Some(false),
                    tree_moved: false,
                    timed_out: false,
                    environment: None,
                    hostname: "host".into(),
                    timing: crate::verification_timing::VerificationTiming {
                        run_ms: Some(10),
                        ..Default::default()
                    },
                },
                run: crate::base_pass::Run {
                    event_id: run_id.clone(),
                    digest: format!("sha256:{}", "c".repeat(64)),
                    repository_id: "repo".into(),
                    change_id: "prior-chg".into(),
                    revision: base_commit.clone(),
                    profile: Some("local".into()),
                    event: crate::model::GateEvent::Integration,
                    gate: crate::model::VerificationRunGate {
                        name: "unit".into(),
                        command: "true".into(),
                        timeout_seconds: None,
                    },
                },
            },
        )]),
    };
    let witness = crate::base_pass::Reuse {
        baseline_event_id: baseline_id.clone(),
        baseline_digest: crate::base_pass::digest(&baseline),
        gate: "unit".into(),
        revision: head_commit.clone(),
        tree: head_tree.clone(),
        against_target: None,
        changed_paths: vec!["notes.md".into()],
        algorithm: "arc-base-paths/1".into(),
        target_revision: base_commit.clone(),
    };

    let store_root = repo.join(".git").join("arc");
    let change_id = "base-reuse-a1b2c3";
    let repo_events_dir = store_root.join("repository").join("events");
    let change_events_dir = store_root.join("changes").join(change_id).join("events");
    fs::create_dir_all(&repo_events_dir).unwrap();
    fs::create_dir_all(&change_events_dir).unwrap();
    fs::write(
        store_root.join("config.json"),
        serde_json::to_vec(&StoreConfig {
            schema_version: 10,
            repository_id: "repo".into(),
            created_at: now,
        })
        .unwrap(),
    )
    .unwrap();

    let make_event = |event_id: String, scope: &str, payload: Payload| Event {
        schema_version: crate::model::SCHEMA_VERSION,
        event_id,
        repository_id: "repo".into(),
        change_id: scope.into(),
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
        created_at: now,
        payload,
    };

    let baseline_event = make_event(
        baseline_id.clone(),
        Store::REPOSITORY_SCOPE,
        Payload::GateBaselineRecorded {
            baseline: Box::new(baseline),
        },
    );
    fs::write(
        repo_events_dir.join(format!("{baseline_id}.json")),
        serde_json::to_vec(&baseline_event).unwrap(),
    )
    .unwrap();

    let opened_payload: Payload = serde_json::from_value(serde_json::json!({
        "event_type": "change-opened",
        "slug": "base-reuse",
        "title": "Base reuse",
        "profile": "local",
        "target_branch": "master",
        "branch": "arc/base-reuse",
        "base": base_commit,
        "blocked_by": [],
        "tags": []
    }))
    .unwrap();
    let opened_event = make_event(opened_id.clone(), change_id, opened_payload);
    fs::write(
        change_events_dir.join(format!("{opened_id}.json")),
        serde_json::to_vec(&opened_event).unwrap(),
    )
    .unwrap();

    let run_started_event = make_event(
        change_run_id.clone(),
        change_id,
        Payload::VerificationRunStarted {
            profile: Some("local".into()),
            event: crate::model::GateEvent::Integration,
            revision: head_commit.clone(),
            mode: crate::model::VerificationRunMode::Declared,
            skip_green: false,
            gates: vec![crate::model::VerificationRunGate {
                name: "unit".into(),
                command: "true".into(),
                timeout_seconds: None,
            }],
        },
    );
    fs::write(
        change_events_dir.join(format!("{change_run_id}.json")),
        serde_json::to_vec(&run_started_event).unwrap(),
    )
    .unwrap();

    let reuse_event = make_event(
        reuse_id.clone(),
        change_id,
        Payload::VerificationBaseReused {
            run_id: change_run_id,
            gate: "unit".into(),
            revision: head_commit,
            tree: head_tree,
            witness: Box::new(witness),
        },
    );
    fs::write(
        change_events_dir.join(format!("{reuse_id}.json")),
        serde_json::to_vec(&reuse_event).unwrap(),
    )
    .unwrap();

    let store = Store::open_at(&store_root).unwrap().unwrap();
    let (cold, cold_skipped) = store.read_orientation_states().unwrap();
    assert!(cold_skipped.is_empty(), "cold skipped: {cold_skipped:?}");
    assert_eq!(cold[change_id].verifications.len(), 1);
    let repo_inputs_path = store_root.join("cache").join("repo-inputs-v1.json");
    assert!(repo_inputs_path.is_file());
    let repo_inputs: serde_json::Value =
        serde_json::from_slice(&fs::read(&repo_inputs_path).unwrap()).unwrap();
    assert_eq!(repo_inputs["has_gate_baselines"], serde_json::json!(true));

    let (warm, warm_skipped) = store.read_orientation_states().unwrap();
    assert!(warm_skipped.is_empty(), "warm skipped: {warm_skipped:?}");
    assert_eq!(warm[change_id].verifications.len(), 1);
}
