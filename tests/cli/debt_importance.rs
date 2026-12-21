//! Debt importance ranks orthogonal to deficit kind: declared ranks,
//! ledger-derived danger minimum, unified queue ordering & filtering,
//! transport/import validation, and `arc integrate --debt --importance`.

use super::common::*;
use serde_json::Value;

fn repo_with_policy(policy_toml: &str) -> Repo {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(repo.root.join(".arc/policy.toml"), policy_toml).unwrap();
    git(&repo.root, &["add", ".arc/policy.toml"]);
    git(&repo.root, &["commit", "-m", "policy"]);
    repo
}

fn begin_and_snapshot(
    repo: &Repo,
    slug: &str,
    file: &str,
    extra_begin: &[&str],
) -> (String, PathBuf) {
    let mut begin = repo.arc(&repo.root);
    begin.args(["begin", slug]).args(extra_begin);
    let change_id = opened_change_id(&stdout(&mut begin));
    let wt = repo.home.join(".worktrees").join(format!("repo-{slug}"));
    if let Some(parent) = wt.join(file).parent() {
        fs::create_dir_all(parent).unwrap();
    }
    repo.commit(
        &wt,
        file,
        &format!("content for {slug}\n"),
        &format!("add {file}"),
    );
    repo.arc(&wt).args(["snapshot", slug]).assert().success();
    (change_id, wt)
}

fn integrate_with_debt(repo: &Repo, slug: &str, extra: &[&str]) {
    repo.arc(&repo.root)
        .args(["integrate", slug, "--debt", "deferred batch review"])
        .args(extra)
        .assert()
        .success();
}

#[test]
fn low_importance_never_weakens_or_discharges_debt() {
    let repo = repo_with_policy("[policy]\nforbid_self_approval = true\n");
    let (change_id, _) = begin_and_snapshot(&repo, "routine-docs", "README.md", &[]);
    integrate_with_debt(&repo, "routine-docs", &["--importance", "low"]);

    let status = json_stdout(
        repo.arc(&repo.root)
            .args(["status", "routine-docs", "--json"]),
    );
    assert_eq!(status["debt_standing"], "owed", "{status}");
    assert_eq!(status["debt_outstanding"], true, "{status}");
    assert_eq!(status["debt"]["missing"], "nothing-read", "{status}");
    assert_eq!(status["debt"]["importance"]["rank"], "low", "{status}");
    assert_eq!(
        status["debt"]["importance"]["source"], "declared",
        "{status}"
    );

    let queued = stdout(repo.arc(&repo.root).args(["list", "--debt"]));
    assert!(
        queued
            .lines()
            .any(|line| line.split_whitespace().next() == Some(change_id.as_str())),
        "{queued}"
    );

    // Same independent audit discharges it.
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Reviewer")
        .args(["audit", "routine-docs", "--verdict", "approved"])
        .assert()
        .success();
    let after = json_stdout(
        repo.arc(&repo.root)
            .args(["status", "routine-docs", "--json"]),
    );
    assert_eq!(after["debt_standing"], "discharged", "{after}");
    assert_eq!(after["debt_outstanding"], false, "{after}");
}

#[test]
fn unified_queue_ordering_and_importance_filters_across_all_views() {
    let repo = repo_with_policy("[policy]\nforbid_self_approval = true\n");
    let (low_id, _) = begin_and_snapshot(&repo, "a-low", "a.txt", &[]);
    // Give the low debt a higher numeric scheduling priority to prove
    // importance governs debt queues rather than change priority.
    repo.arc(&repo.root)
        .args(["metadata", "a-low", "--priority", "99"])
        .assert()
        .success();
    integrate_with_debt(&repo, "a-low", &["--importance", "low"]);

    let (normal_id, _) = begin_and_snapshot(&repo, "b-normal", "b.txt", &[]);
    integrate_with_debt(&repo, "b-normal", &[]);

    let (high_id, _) = begin_and_snapshot(&repo, "c-high", "c.txt", &[]);
    integrate_with_debt(&repo, "c-high", &["--importance", "high"]);

    let (crit_id, _) = begin_and_snapshot(&repo, "d-crit", "d.txt", &[]);
    integrate_with_debt(&repo, "d-crit", &["--importance", "critical"]);

    let expected = vec![
        crit_id.clone(),
        high_id.clone(),
        normal_id.clone(),
        low_id.clone(),
    ];

    // 1. arc list --debt
    let query_ids: Vec<String> = stdout(repo.arc(&repo.root).args(["list", "--debt"]))
        .lines()
        .map(|line| line.split_whitespace().next().unwrap().to_string())
        .collect();
    assert_eq!(query_ids, expected);

    // 1b. --importance repeatable exact set & --min-importance
    let crit_only: Vec<String> =
        stdout(
            repo.arc(&repo.root)
                .args(["list", "--debt", "--importance", "critical"]),
        )
        .lines()
        .map(|line| line.split_whitespace().next().unwrap().to_string())
        .collect();
    assert_eq!(crit_only, vec![crit_id.clone()]);

    let crit_and_low: Vec<String> = stdout(repo.arc(&repo.root).args([
        "list",
        "--debt",
        "--importance",
        "critical",
        "--importance",
        "low",
    ]))
    .lines()
    .map(|line| line.split_whitespace().next().unwrap().to_string())
    .collect();
    assert_eq!(crit_and_low, vec![crit_id.clone(), low_id.clone()]);

    let high_plus: Vec<String> =
        stdout(
            repo.arc(&repo.root)
                .args(["list", "--debt", "--min-importance", "high"]),
        )
        .lines()
        .map(|line| line.split_whitespace().next().unwrap().to_string())
        .collect();
    assert_eq!(high_plus, vec![crit_id.clone(), high_id.clone()]);

    // 1c. list --debt --json exposes debt.importance.rank and debt.importance.source
    let query_json =
        json_stdout(repo.arc(&repo.root).args(["list", "--debt", "--json"]))["items"].clone();
    assert_eq!(query_json[0]["change_id"], crit_id);
    assert_eq!(query_json[0]["debt"]["importance"]["rank"], "critical");
    assert_eq!(query_json[0]["debt"]["importance"]["source"], "declared");
    assert_eq!(query_json[2]["debt"]["importance"]["rank"], "normal");
    assert_eq!(query_json[2]["debt"]["importance"]["source"], "default");

    // 2. arc inbox (--json & text)
    let inbox = json_stdout(repo.arc(&repo.root).args(["catchup", "--json"]))["ledger"].clone();
    let inbox_ids: Vec<String> = inbox["debt-owed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["change_id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(inbox_ids, expected, "{inbox}");
    assert_eq!(inbox["debt-owed"][0]["debt_importance"], "critical");
    assert_eq!(
        inbox["debt-owed-by-importance"][0]["importance"],
        "critical"
    );
    assert_eq!(inbox["debt-owed-by-importance"][0]["count"], 1);
    let inbox_text = stdout(repo.arc(&repo.root).args(["catchup"]));
    assert!(
        inbox_text.contains("by importance: critical 1, high 1, normal 1, low 1"),
        "{inbox_text}"
    );

    // 3. arc catchup (--json & text)
    let catchup = json_stdout(repo.arc(&repo.root).args(["catchup", "--json"]));
    let catchup_ids: Vec<String> = catchup["ledger"]["debt-owed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["change_id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(catchup_ids, expected, "{catchup}");
    let catchup_text = stdout(repo.arc(&repo.root).args(["catchup"]));
    assert!(
        catchup_text.contains("by importance: critical 1, high 1, normal 1, low 1"),
        "{catchup_text}"
    );

    // 4. arc workspace backlog (--json & text)
    // Register this repo in the workspace first via a journal write.
    repo.arc(&repo.root)
        .args(["journal", "log", "setup", "register workspace"])
        .assert()
        .success();
    let backlog = json_stdout(
        repo.arc(&repo.root)
            .args(["workspace", "backlog", "--json"]),
    );
    let backlog_ids: Vec<String> = backlog["projects"][0]["debt_owed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["change_id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(backlog_ids, expected, "{backlog}");
    assert_eq!(
        backlog["summary"]["debt_owed_by_importance"][0]["importance"],
        "critical"
    );
    let backlog_text = stdout(repo.arc(&repo.root).args(["workspace", "backlog"]));
    assert!(
        backlog_text.contains("[importance: critical 1, high 1, normal 1, low 1]"),
        "{backlog_text}"
    );
}

#[test]
fn changing_rank_never_alters_debt_event_id_or_expect_basis() {
    let repo = repo_with_policy("[policy]\nforbid_self_approval = true\n");
    let (_, _) = begin_and_snapshot(&repo, "stable-debt", "stable.rs", &[]);
    repo.arc(&repo.root)
        .args([
            "debt",
            "stable-debt",
            "--reason",
            "batch audit",
            "--importance",
            "low",
            "--note",
            "initial low",
        ])
        .assert()
        .success();
    let before = json_stdout(repo.arc(&repo.root).args(["show", "stable-debt", "--json"]));
    let debt_event_id = before["debt"]["event_id"].as_str().unwrap().to_string();
    let patchset_id = before["debt"]["patchset_id"].as_str().unwrap().to_string();

    // Capture an integration dry-run plan before changing importance.
    let plan_path = repo.home.join("plan.json");
    let plan =
        stdout(
            repo.arc(&repo.root)
                .args(["integrate", "stable-debt", "--dry-run", "--json"]),
        );
    fs::write(&plan_path, &plan).unwrap();

    // Re-declare the same debt with a different rank; debt event stays reused!
    repo.arc(&repo.root)
        .args([
            "debt",
            "stable-debt",
            "--reason",
            "batch audit",
            "--importance",
            "critical",
            "--note",
            "touches allocator",
        ])
        .assert()
        .success();

    let after = json_stdout(repo.arc(&repo.root).args(["show", "stable-debt", "--json"]));
    assert_eq!(after["debt"]["event_id"], debt_event_id);
    assert_eq!(after["debt"]["patchset_id"], patchset_id);
    assert_eq!(after["debt"]["importance"]["rank"], "critical");
    assert_eq!(
        after["debt_importance_history"].as_array().unwrap().len(),
        2
    );

    // The earlier --expect-basis plan still integrates cleanly because ranking
    // never changes integration authorization.
    repo.arc(&repo.root)
        .args([
            "integrate",
            "stable-debt",
            "--expect-basis",
            plan_path.to_str().unwrap(),
        ])
        .assert()
        .success();

    // Post-integration retriage is idempotent when rank/note/actor repeat.
    let repeat_out = stdout(repo.arc(&repo.root).args([
        "debt",
        "stable-debt",
        "--importance",
        "critical",
        "--note",
        "touches allocator",
    ]));
    assert!(
        repeat_out.contains("debt importance already critical"),
        "{repeat_out}"
    );
    let final_state = json_stdout(repo.arc(&repo.root).args(["show", "stable-debt", "--json"]));
    assert_eq!(
        final_state["debt_importance_history"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn declared_danger_path_and_dangerous_flag_enforce_high_minimum() {
    let repo = repo_with_policy(
        "[policy]\nforbid_self_approval = true\n\n[danger]\npaths = [\"src/gpu/**\"]\n",
    );
    let (fix_id, _) = begin_and_snapshot(&repo, "gpu-fix", "src/gpu/mem.rs", &[]);
    integrate_with_debt(&repo, "gpu-fix", &[]);

    let status = json_stdout(repo.arc(&repo.root).args(["status", "gpu-fix", "--json"]));
    assert_eq!(status["debt"]["importance"]["rank"], "high", "{status}");
    assert_eq!(status["debt"]["importance"]["source"], "danger", "{status}");
    assert_eq!(
        status["debt"]["importance"]["danger"]["rule"],
        "declared-path"
    );
    assert_eq!(
        status["debt"]["importance"]["danger"]["paths"][0],
        "src/gpu/mem.rs"
    );

    // Declaring low on a declared-path danger change overrides the high default
    // while retaining danger provenance and leaving the debt owed.
    let low_out = stdout(repo.arc(&repo.root).args([
        "debt",
        "gpu-fix",
        "--importance",
        "low",
        "--note",
        "comment-only edit",
    ]));
    assert!(
        low_out.contains(
            "debt importance set to low (danger default high: declared path: src/gpu/mem.rs)"
        ),
        "{low_out}"
    );
    let after_low = json_stdout(repo.arc(&repo.root).args(["show", "gpu-fix", "--json"]));
    assert_eq!(after_low["debt"]["importance"]["rank"], "low");
    assert_eq!(after_low["debt"]["importance"]["source"], "declared");
    assert_eq!(after_low["debt"]["importance"]["declared"]["rank"], "low");
    assert_eq!(
        after_low["debt"]["importance"]["declared"]["note"],
        "comment-only edit"
    );
    assert_eq!(
        after_low["debt"]["importance"]["danger"]["rule"],
        "declared-path"
    );
    assert_eq!(
        after_low["debt"]["importance"]["danger"]["paths"][0],
        "src/gpu/mem.rs"
    );
    assert_eq!(after_low["debt"]["standing"], "owed");
    let show_low_text = stdout(repo.arc(&repo.root).args(["show", "gpu-fix"]));
    assert!(
        show_low_text.contains("danger default high: declared path: src/gpu/mem.rs"),
        "{show_low_text}"
    );

    // A second undeclared declared-path debt stays high and sorts ahead of the
    // explicitly downgraded low debt.
    let (real_id, _) = begin_and_snapshot(&repo, "gpu-real", "src/gpu/alloc.rs", &[]);
    integrate_with_debt(&repo, "gpu-real", &[]);
    let debt_queue =
        json_stdout(repo.arc(&repo.root).args(["list", "--debt", "--json"]))["items"].clone();
    let change_ids: Vec<&str> = debt_queue
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["change_id"].as_str().unwrap())
        .collect();
    assert_eq!(
        change_ids,
        vec![real_id.as_str(), fix_id.as_str()],
        "{debt_queue}"
    );

    // Declaring critical raises effective rank above the default.
    repo.arc(&repo.root)
        .args(["debt", "gpu-fix", "--importance", "critical"])
        .assert()
        .success();
    let after_crit = json_stdout(repo.arc(&repo.root).args(["show", "gpu-fix", "--json"]));
    assert_eq!(after_crit["debt"]["importance"]["rank"], "critical");
    assert_eq!(after_crit["debt"]["importance"]["source"], "declared");

    // Untouched path in the same repo stays normal (default).
    let (_, _) = begin_and_snapshot(&repo, "safe-doc", "docs/note.md", &[]);
    integrate_with_debt(&repo, "safe-doc", &[]);
    let safe_status = json_stdout(repo.arc(&repo.root).args(["status", "safe-doc", "--json"]));
    assert_eq!(safe_status["debt"]["importance"]["rank"], "normal");
    assert_eq!(safe_status["debt"]["importance"]["source"], "default");

    // Repo without [danger] stays normal unless opened --dangerous.
    let plain = repo_with_policy("[policy]\nforbid_self_approval = true\n");
    let (_, _) = begin_and_snapshot(&plain, "plain-ordinary", "a.rs", &[]);
    integrate_with_debt(&plain, "plain-ordinary", &[]);
    let ordinary = json_stdout(
        plain
            .arc(&plain.root)
            .args(["status", "plain-ordinary", "--json"]),
    );
    assert_eq!(ordinary["debt"]["importance"]["rank"], "normal");
    assert_eq!(ordinary["debt"]["importance"]["source"], "default");

    let (_, _) = begin_and_snapshot(&plain, "plain-esc", "b.rs", &["--dangerous"]);
    integrate_with_debt(&plain, "plain-esc", &[]);
    let escalated = json_stdout(
        plain
            .arc(&plain.root)
            .args(["status", "plain-esc", "--json"]),
    );
    assert_eq!(escalated["debt"]["importance"]["rank"], "high");
    assert_eq!(escalated["debt"]["importance"]["source"], "danger");
    assert_eq!(
        escalated["debt"]["importance"]["danger"]["rule"],
        "escalated"
    );

    // Explicit --dangerous keeps its hard high floor against a low declaration.
    let esc_low = stdout(plain.arc(&plain.root).args([
        "debt",
        "plain-esc",
        "--importance",
        "low",
        "--note",
        "attempt lower",
    ]));
    assert!(
        esc_low.contains("declared low (effective high: opened --dangerous)"),
        "{esc_low}"
    );
    let esc_after = json_stdout(plain.arc(&plain.root).args(["show", "plain-esc", "--json"]));
    assert_eq!(esc_after["debt"]["importance"]["rank"], "high");
    assert_eq!(esc_after["debt"]["importance"]["source"], "danger");
    assert_eq!(esc_after["debt"]["importance"]["declared"]["rank"], "low");
    assert_eq!(
        esc_after["debt"]["importance"]["danger"]["rule"],
        "escalated"
    );
}

#[test]
fn refusals_leave_ledger_unchanged_and_redeclaration_carries_rank() {
    let repo = repo_with_policy("[policy]\nforbid_self_approval = true\n");
    let (no_debt_id, wt) = begin_and_snapshot(&repo, "no-debt", "x.rs", &[]);
    let events_dir = event_dir(&repo, &no_debt_id);
    let before = fs::read_dir(&events_dir).unwrap().count();

    // No debt in force refuses without writing.
    repo.arc(&repo.root)
        .args(["debt", "no-debt", "--importance", "high"])
        .assert()
        .failure();
    assert_eq!(fs::read_dir(&events_dir).unwrap().count(), before);

    // Blank note refuses without writing.
    repo.arc(&repo.root)
        .args([
            "debt",
            "no-debt",
            "--reason",
            "owe review",
            "--importance",
            "high",
            "--note",
            "   ",
        ])
        .assert()
        .failure();
    assert_eq!(fs::read_dir(&events_dir).unwrap().count(), before);

    // Declare & rank on ps-01, then re-declare on ps-02: rank carries forward
    // with `against` naming the ps-01 debt event.
    repo.arc(&repo.root)
        .args([
            "debt",
            "no-debt",
            "--reason",
            "first waiver",
            "--importance",
            "critical",
        ])
        .assert()
        .success();
    let first_debt_id = json_stdout(repo.arc(&repo.root).args(["show", "no-debt", "--json"]))
        ["debt"]["event_id"]
        .as_str()
        .unwrap()
        .to_string();

    // Non-lead role refuses ranking without writing.
    let mid = fs::read_dir(&events_dir).unwrap().count();
    repo.arc(&repo.root)
        .env("ARC_ROLE", "reviewer")
        .args(["debt", "no-debt", "--importance", "low"])
        .assert()
        .failure();
    assert_eq!(fs::read_dir(&events_dir).unwrap().count(), mid);

    repo.commit(&wt, "x.rs", "updated\n", "second commit");
    repo.arc(&wt)
        .args(["snapshot", "no-debt"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["debt", "no-debt", "--reason", "second waiver"])
        .assert()
        .success();
    let carried = json_stdout(repo.arc(&repo.root).args(["show", "no-debt", "--json"]));
    assert_ne!(carried["debt"]["event_id"], first_debt_id);
    assert_eq!(carried["debt"]["importance"]["rank"], "critical");
    assert_eq!(
        carried["debt"]["importance"]["declared"]["against"],
        first_debt_id
    );

    // Integrate and discharge -> ranking a discharged debt refuses without writing.
    repo.arc(&repo.root)
        .args(["integrate", "no-debt"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Reviewer")
        .args(["audit", "no-debt", "--verdict", "approved"])
        .assert()
        .success();
    let after_discharge = fs::read_dir(&events_dir).unwrap().count();
    repo.arc(&repo.root)
        .args(["debt", "no-debt", "--importance", "low"])
        .assert()
        .failure();
    assert_eq!(fs::read_dir(&events_dir).unwrap().count(), after_discharge);

    // Retired waiver (approved after earlier debt on ps-01) refuses ranking.
    let (ret_id, ret_wt) = begin_and_snapshot(&repo, "retired-waiver", "r.rs", &[]);
    repo.arc(&repo.root)
        .args(["debt", "retired-waiver", "--reason", "early waiver"])
        .assert()
        .success();
    repo.commit(&ret_wt, "r.rs", "fixed\n", "second");
    repo.arc(&ret_wt)
        .args(["snapshot", "retired-waiver"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Reviewer")
        .args(["review", "retired-waiver", "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["integrate", "retired-waiver"])
        .assert()
        .success();
    let ret_events = event_dir(&repo, &ret_id);
    let ret_count = fs::read_dir(&ret_events).unwrap().count();
    repo.arc(&repo.root)
        .args(["debt", "retired-waiver", "--importance", "high"])
        .assert()
        .failure();
    assert_eq!(fs::read_dir(&ret_events).unwrap().count(), ret_count);
}

#[test]
fn bundle_transport_preserves_importance_and_refuses_dangling_debt_ref() {
    let source = repo_with_policy("[policy]\nforbid_self_approval = true\n");
    let (change_id, _) = begin_and_snapshot(&source, "portable", "p.rs", &[]);
    source
        .arc(&source.root)
        .args([
            "debt",
            "portable",
            "--reason",
            "owed",
            "--importance",
            "high",
            "--note",
            "portable note",
        ])
        .assert()
        .success();

    let bundle_path = source.home.join("portable.json");
    source
        .arc(&source.root)
        .args([
            "replica",
            "bundle",
            "export",
            "portable",
            "--output",
            bundle_path.to_str().unwrap(),
        ])
        .assert()
        .success();

    // Valid import preserves importance and history.
    let dest = Repo::new();
    deliver_git_objects(&source, &dest);
    dest.arc(&dest.root)
        .args(["replica", "bundle", "import", bundle_path.to_str().unwrap()])
        .assert()
        .success();
    let imported = json_stdout(dest.arc(&dest.root).args(["show", &change_id, "--json"]));
    assert_eq!(imported["debt"]["importance"]["rank"], "high", "{imported}");
    assert_eq!(
        imported["debt"]["importance"]["declared"]["note"],
        "portable note"
    );

    // Tamper debt_event_id in the event file and re-export so the bundle
    // checksum is valid and import's semantic validator must refuse it.
    let mut patched = false;
    for entry in fs::read_dir(event_dir(&source, &change_id)).unwrap() {
        let path = entry.unwrap().path();
        let mut ev: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        if ev["event_type"] == "debt-importance-declared" {
            ev["debt_event_id"] = serde_json::json!("01ZZZZZZZZZZZZZZZZZZZZZZZZ");
            fs::write(&path, serde_json::to_vec_pretty(&ev).unwrap()).unwrap();
            patched = true;
        }
    }
    assert!(patched, "expected debt-importance-declared event file");
    let bad_bundle = source.home.join("tampered.json");
    source
        .arc(&source.root)
        .args([
            "replica",
            "bundle",
            "export",
            "portable",
            "--output",
            bad_bundle.to_str().unwrap(),
        ])
        .assert()
        .success();

    let dest2 = Repo::new();
    deliver_git_objects(&source, &dest2);
    let out = dest2
        .arc(&dest2.root)
        .args(["replica", "bundle", "import", bad_bundle.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!out.status.success(), "dangling debt_event_id must refuse");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("unknown or non-debt event"), "{stderr}");
    assert!(
        !dest2
            .root
            .join(".git/arc/changes")
            .join(&change_id)
            .exists(),
        "refused import must write nothing"
    );
}

#[test]
fn integrate_dry_run_and_final_round_support_importance() {
    // 1. Dry-run shows planned rank without writing anything.
    let repo = repo_with_policy("[policy]\nforbid_self_approval = true\n");
    let (dry_id, _) = begin_and_snapshot(&repo, "dry-rank", "d.rs", &[]);
    let dry_events = event_dir(&repo, &dry_id);
    let before = fs::read_dir(&dry_events).unwrap().count();
    let dry_text = stdout(repo.arc(&repo.root).args([
        "integrate",
        "dry-rank",
        "--debt",
        "batch",
        "--importance",
        "high",
        "--dry-run",
    ]));
    assert!(dry_text.contains("would rank high"), "{dry_text}");
    let dry_json = json_stdout(repo.arc(&repo.root).args([
        "integrate",
        "dry-rank",
        "--debt",
        "batch",
        "--importance",
        "high",
        "--dry-run",
        "--json",
    ]));
    assert_eq!(dry_json["debt"]["importance"], "high", "{dry_json}");
    assert_eq!(fs::read_dir(&dry_events).unwrap().count(), before);

    // 2. Final-round integration ranks the derived findings-deferred debt.
    let fr = repo_with_policy("[policy]\nforbid_self_approval = true\n\n[review]\nrounds = 1\n");
    let (_, wt) = begin_and_snapshot(&fr, "final-round", "f.rs", &[]);
    let rev = fr
        .arc(&wt)
        .env("ARC_ACTOR", "Reviewer")
        .env("ARC_SESSION", "reviewer-session")
        .args([
            "review",
            "final-round",
            "--verdict",
            "changes-requested",
            "--cause",
            "executor",
            "--findings-json",
            "-",
        ])
        .write_stdin(r#"[{"severity":"major","blocking":true,"summary":"follow up"}]"#)
        .output()
        .unwrap();
    assert!(
        rev.status.success(),
        "{}",
        String::from_utf8_lossy(&rev.stderr)
    );
    let finding_id = String::from_utf8_lossy(&rev.stdout)
        .lines()
        .find_map(|line| line.strip_prefix("finding: "))
        .unwrap()
        .to_string();
    let todo_out = fr
        .arc(&fr.root)
        .args(["journal", "todo", "followup-fix", "--body-file", "-"])
        .write_stdin("address minor finding\n")
        .output()
        .unwrap();
    assert!(
        todo_out.status.success(),
        "{}",
        String::from_utf8_lossy(&todo_out.stderr)
    );
    let todo = String::from_utf8(todo_out.stdout).unwrap();
    let todo_file = Path::new(todo.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    fr.arc(&fr.root)
        .args([
            "resolve",
            "final-round",
            &finding_id,
            "--status",
            "deferred",
            "--to",
            &todo_file,
        ])
        .assert()
        .success();

    let fr_dry = json_stdout(fr.arc(&fr.root).args([
        "integrate",
        "final-round",
        "--debt",
        "final-round triage",
        "--importance",
        "low",
        "--dry-run",
        "--json",
    ]));
    assert_eq!(fr_dry["debt"]["kind"], "findings-deferred", "{fr_dry}");
    assert_eq!(fr_dry["debt"]["importance"], "low", "{fr_dry}");

    fr.arc(&fr.root)
        .args([
            "integrate",
            "final-round",
            "--debt",
            "final-round triage",
            "--importance",
            "low",
        ])
        .assert()
        .success();

    let shown = json_stdout(fr.arc(&fr.root).args(["show", "final-round", "--json"]));
    assert_eq!(shown["debt"]["missing"], "findings-deferred", "{shown}");
    assert_eq!(shown["debt"]["importance"]["rank"], "low", "{shown}");
    assert_eq!(shown["debt"]["importance"]["source"], "declared", "{shown}");

    let explained = json_stdout(fr.arc(&fr.root).args(["explain", "final-round", "--json"]));
    let after_rows = explained["later_knowledge"]["rows"].as_array().unwrap();
    assert!(
        after_rows
            .iter()
            .any(|r| r["item"] == "debt-importance-declared" && r["rank"] == "low"),
        "{explained}"
    );
}

#[test]
fn importance_requires_debt_input_or_waiver_and_views_display_it() {
    let source = repo_with_policy("[policy]\nforbid_self_approval = true\n");
    let (change_id, _) = begin_and_snapshot(&source, "auth-imp", "a.rs", &[]);
    source
        .arc(&source.root)
        .args([
            "debt",
            "auth-imp",
            "--reason",
            "owed",
            "--importance",
            "critical",
            "--note",
            "auth check",
        ])
        .assert()
        .success();

    // Check show, status, check, and explain text/JSON output on source.
    let show_text = stdout(source.arc(&source.root).args(["show", "auth-imp"]));
    assert!(
        show_text.contains("Importance: critical (declared by"),
        "{show_text}"
    );
    assert!(show_text.contains("auth check"), "{show_text}");
    let check_json = json_stdout(
        source
            .arc(&source.root)
            .args(["check", "auth-imp", "--json"]),
    );
    assert_eq!(
        check_json["debt_importance"]["rank"], "critical",
        "{check_json}"
    );
    let check_text = stdout(source.arc(&source.root).args(["check", "auth-imp"]));
    assert!(
        check_text.contains("debt importance: critical (declared by"),
        "{check_text}"
    );
    let explain_text = stdout(source.arc(&source.root).args(["explain", "auth-imp"]));
    assert!(
        explain_text.contains("importance critical (declared by"),
        "{explain_text}"
    );

    // Export bundle and compute its SHA-256 for enrolled publisher import.
    let bundle_path = source.home.join("auth-imp.json");
    source
        .arc(&source.root)
        .args([
            "replica",
            "bundle",
            "export",
            "auth-imp",
            "--output",
            bundle_path.to_str().unwrap(),
        ])
        .assert()
        .success();
    let bundle_bytes = fs::read(&bundle_path).unwrap();
    let bundle: serde_json::Value = serde_json::from_slice(&bundle_bytes).unwrap();
    let repo_id = bundle["repository_id"].as_str().unwrap();
    let sha = {
        use std::io::Write;
        let mut child = std::process::Command::new("sha256sum")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(&bundle_bytes)
            .unwrap();
        let out = child.wait_with_output().unwrap();
        String::from_utf8(out.stdout)
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap()
            .to_string()
    };

    // Publisher granting only debt-input (without facts) refuses.
    let receiver_no_facts = Repo::new();
    deliver_git_objects(&source, &receiver_no_facts);
    receiver_no_facts.declare_gates_locally(&format!(
        "[[replica.publishers]]\nprincipal='channel'\nsource_replica_id='{repo_id}'\n[[replica.publishers.origins]]\nreplica_id='{repo_id}'\nroles=['debt-input']\nactors=[]\n"
    ));
    receiver_no_facts
        .arc(&receiver_no_facts.root)
        .args([
            "replica",
            "bundle",
            "import",
            bundle_path.to_str().unwrap(),
            "--publisher",
            "channel",
            "--received-sha256",
            &sha,
        ])
        .assert()
        .code(18);

    // Publisher granting only facts (without debt-input or waiver) refuses the
    // debt-importance-declared event, even when the base change + debt already exist!
    let receiver_facts_only = Repo::new();
    deliver_git_objects(&source, &receiver_facts_only);
    receiver_facts_only.declare_gates_locally(&format!(
        "[[replica.publishers]]\nprincipal='channel'\nsource_replica_id='{repo_id}'\n[[replica.publishers.origins]]\nreplica_id='{repo_id}'\nroles=['facts', 'debt-input']\nactors=[]\n"
    ));
    receiver_facts_only
        .arc(&receiver_facts_only.root)
        .args([
            "replica",
            "bundle",
            "import",
            bundle_path.to_str().unwrap(),
            "--publisher",
            "channel",
            "--received-sha256",
            &sha,
        ])
        .assert()
        .success();

    // Now record a second importance change on source and export a bundle
    // containing only the new debt-importance-declared delta event.
    source
        .arc(&source.root)
        .args([
            "debt",
            "auth-imp",
            "--importance",
            "low",
            "--note",
            "lowered after triage",
        ])
        .assert()
        .success();
    let delta_bundle = source.home.join("auth-imp-delta.json");
    source
        .arc(&source.root)
        .args([
            "replica",
            "bundle",
            "export",
            "auth-imp",
            "--output",
            delta_bundle.to_str().unwrap(),
        ])
        .assert()
        .success();
    let delta_bytes = fs::read(&delta_bundle).unwrap();
    let delta_sha = {
        use std::io::Write;
        let mut child = std::process::Command::new("sha256sum")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(&delta_bytes)
            .unwrap();
        let out = child.wait_with_output().unwrap();
        String::from_utf8(out.stdout)
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap()
            .to_string()
    };

    // Restrict the publisher to `facts` only: importing the new
    // `debt-importance-declared` event must refuse (exit 18).
    receiver_facts_only.declare_gates_locally(&format!(
        "[[replica.publishers]]\nprincipal='channel'\nsource_replica_id='{repo_id}'\n[[replica.publishers.origins]]\nreplica_id='{repo_id}'\nroles=['facts']\nactors=[]\n"
    ));
    receiver_facts_only
        .arc(&receiver_facts_only.root)
        .args([
            "replica",
            "bundle",
            "import",
            delta_bundle.to_str().unwrap(),
            "--publisher",
            "channel",
            "--received-sha256",
            &delta_sha,
        ])
        .assert()
        .code(18);

    // Granting `waiver` alongside `facts` (with explicit actor allowlist)
    // admits `debt-importance-declared` cleanly.
    receiver_facts_only.declare_gates_locally(&format!(
        "[[replica.publishers]]\nprincipal='channel'\nsource_replica_id='{repo_id}'\n[[replica.publishers.origins]]\nreplica_id='{repo_id}'\nroles=['facts', 'waiver']\nactors=['tester']\n"
    ));
    receiver_facts_only
        .arc(&receiver_facts_only.root)
        .args([
            "replica",
            "bundle",
            "import",
            delta_bundle.to_str().unwrap(),
            "--publisher",
            "channel",
            "--received-sha256",
            &delta_sha,
        ])
        .assert()
        .success();
    let after_delta = json_stdout(
        receiver_facts_only
            .arc(&receiver_facts_only.root)
            .args(["show", &change_id, "--json"]),
    );
    assert_eq!(after_delta["debt"]["importance"]["rank"], "low");

    // Publisher granting facts + debt-input admits the original bundle cleanly.
    let receiver_ok = Repo::new();
    deliver_git_objects(&source, &receiver_ok);
    receiver_ok.declare_gates_locally(&format!(
        "[[replica.publishers]]\nprincipal='channel'\nsource_replica_id='{repo_id}'\n[[replica.publishers.origins]]\nreplica_id='{repo_id}'\nroles=['facts', 'debt-input']\nactors=[]\n"
    ));
    receiver_ok
        .arc(&receiver_ok.root)
        .args([
            "replica",
            "bundle",
            "import",
            bundle_path.to_str().unwrap(),
            "--publisher",
            "channel",
            "--received-sha256",
            &sha,
        ])
        .assert()
        .success();
    let imported = json_stdout(
        receiver_ok
            .arc(&receiver_ok.root)
            .args(["show", &change_id, "--json"]),
    );
    assert_eq!(imported["debt"]["importance"]["rank"], "critical");
}

#[test]
fn schemas_names_the_import_authority_for_debt_importance() {
    let repo = Repo::new();
    let schemas = stdout(repo.arc(&repo.root).args(["guide", "schemas"]));
    let paragraph = schemas
        .split("\n\n")
        .find(|p| p.contains("`debt-importance-declared`"))
        .unwrap();
    assert!(
        paragraph.contains("`debt-input`")
            && paragraph.contains("`waiver`")
            && !paragraph.contains("`Facts`"),
        "{paragraph}"
    );
}

#[test]
fn report_orders_equal_ranks_by_kind_below_floor_and_age() {
    let repo = repo_with_policy("[policy]\nforbid_self_approval = true\n");
    for (slug, qualifier) in [("a-mild", "same-family"), ("b-weak", "below-floor")] {
        super::ineligible_review::read_change(&repo, slug);
        integrate_with_debt(
            &repo,
            slug,
            &["--kind", "ineligible-review", "--qualifier", qualifier],
        );
    }
    for slug in ["z-old", "y-young", "x-critical"] {
        begin_and_snapshot(&repo, slug, slug, &[]);
        integrate_with_debt(
            &repo,
            slug,
            if slug == "x-critical" {
                &["--importance", "critical"]
            } else {
                &[]
            },
        );
    }
    let backlog = json_stdout(
        repo.arc(&repo.root)
            .args(["workspace", "backlog", "--json"]),
    );
    let expected = backlog["projects"][0]["debt_owed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["change_id"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        expected
            .iter()
            .map(|id| id.split('-').next().unwrap())
            .collect::<Vec<_>>(),
        ["x", "z", "y", "b", "a"]
    );
    let report = json_stdout(repo.arc(&repo.root).args(["workspace", "report", "--json"]));
    let rows = report["sections"]["review_owed"].as_array().unwrap();
    assert_eq!(
        rows.iter()
            .map(|row| row["change_id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        expected
    );
    let text = stdout(repo.arc(&repo.root).args(["workspace", "report"]));
    assert_eq!(
        text.lines()
            .filter(|line| line.starts_with("review owed  "))
            .map(|line| line.split_whitespace().nth(3).unwrap())
            .collect::<Vec<_>>(),
        expected
    );
}

fn importance_rows<'a>(explanation: &'a Value, slot: &str) -> Vec<&'a Value> {
    explanation[slot]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["item"] == "debt-importance-declared")
        .collect()
}

#[test]
fn explain_partitions_rank_history_at_integration_and_respects_at() {
    let repo = Repo::new();
    let (id, _) = begin_and_snapshot(&repo, "history", "h", &[]);
    stdout(repo.arc(&repo.root).args([
        "debt",
        &id,
        "--reason",
        "owed",
        "--importance",
        "low",
        "--note",
        "first",
    ]));
    stdout(
        repo.arc(&repo.root)
            .args(["debt", &id, "--importance", "high"]),
    );
    let open = json_stdout(repo.arc(&repo.root).args(["explain", &id, "--json"]));
    stdout(repo.arc(&repo.root).args(["integrate", &id]));
    for rank in ["normal", "critical"] {
        stdout(
            repo.arc(&repo.root)
                .args(["debt", &id, "--importance", rank]),
        );
    }
    let state = json_stdout(repo.arc(&repo.root).args(["show", &id, "--json"]));
    let history = state["debt_importance_history"].as_array().unwrap();
    assert_eq!(history.len(), 4);
    let integrated = json_stdout(repo.arc(&repo.root).args(["explain", &id, "--json"]));
    let coverage = integrated["coverage_at_acceptance"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["item"] == "debt")
        .unwrap();
    assert_eq!(coverage["importance"]["rank"], "high");
    let check = |explanation: &Value, before: usize, later: usize| {
        let mut rows = importance_rows(explanation, "declared_facts");
        assert_eq!(rows.len(), before);
        rows.extend(importance_rows(explanation, "later_knowledge"));
        assert_eq!(rows.len(), before + later);
        assert!(importance_rows(explanation, "coverage_at_acceptance").is_empty());
        for (row, entry) in rows.iter().zip(history) {
            assert_eq!(row["standing"], "recorded");
            for field in ["event_id", "rank", "note", "against"] {
                assert_eq!(row[field], entry[field]);
            }
        }
    };
    check(&open, 2, 0);
    check(&integrated, 2, 2);
    for (at, before, later) in [
        (&history[0]["event_id"], 1, 0),
        (&integrated["integration_event_id"], 2, 0),
        (&history[2]["event_id"], 2, 1),
    ] {
        let bounded = json_stdout(repo.arc(&repo.root).args([
            "explain",
            &id,
            "--at",
            at.as_str().unwrap(),
            "--json",
        ]));
        check(&bounded, before, later);
    }
    let text = stdout(repo.arc(&repo.root).args(["explain", &id]));
    assert_eq!(text.matches("debt importance declared `").count(), 4);
}

#[test]
fn importance_requires_preceding_debt_even_when_held_locally() {
    check_debt_predecessor(false);
}

#[test]
fn importance_requires_preceding_debt_even_when_joined_from_a_landing() {
    check_debt_predecessor(true);
}

fn check_debt_predecessor(land: bool) {
    let source = Repo::new();
    if land {
        source.redeclare_gates("[gates.smoke]\ncommand = 'true'\n");
    }
    let (id, tree) = begin_and_snapshot(&source, "ranked", "ranked.txt", &[]);
    if land {
        let head = source.head(&tree);
        let (other, _) = begin_and_snapshot(&source, "other", "other.txt", &["--base", &head]);
        stdout(source.arc(&source.root).args([
            "integrate",
            "--together",
            &id,
            &other,
            "--debt",
            "owed",
        ]));
    } else {
        stdout(
            source
                .arc(&source.root)
                .args(["debt", &id, "--reason", "owed"]),
        );
    }
    let prefix = source.home.join("prefix.json");
    let exported = stdout(source.arc(&source.root).args([
        "replica",
        "bundle",
        "export",
        &id,
        "--output",
        prefix.to_str().unwrap(),
    ]));
    let token = exported
        .lines()
        .find_map(|line| line.strip_prefix("sha256: "))
        .unwrap();
    stdout(
        source
            .arc(&source.root)
            .args(["debt", &id, "--importance", "high"]),
    );
    let full = source.home.join("full.json");
    stdout(source.arc(&source.root).args([
        "replica",
        "bundle",
        "export",
        &id,
        "--output",
        full.to_str().unwrap(),
    ]));
    let dest = Repo::new();
    deliver_git_objects(&source, &dest);
    let import = |path: &Path| {
        stdout(
            dest.arc(&dest.root)
                .args(["replica", "bundle", "import", path.to_str().unwrap()]),
        );
    };
    import(&prefix);
    let delta = source.home.join("delta.json");
    stdout(source.arc(&source.root).args([
        "replica",
        "bundle",
        "export",
        &id,
        "--since",
        token,
        "--output",
        delta.to_str().unwrap(),
    ]));
    import(&delta);
    import(&full);
    let state = json_stdout(dest.arc(&dest.root).args(["show", &id, "--json"]));
    assert_eq!(state["debt"]["importance"]["rank"], "high");
    assert_eq!(
        state["debt_importance_history"].as_array().unwrap().len(),
        1
    );

    // Give the rank an unused ID just after the snapshot, before the debt.
    let mut bundle: Value = serde_json::from_slice(&fs::read(&full).unwrap()).unwrap();
    let events = bundle["events"].as_array_mut().unwrap();
    let snapshot = events
        .iter()
        .find(|e| e["event_type"] == "patchset-added")
        .unwrap();
    let after = snapshot["event_id"]
        .as_str()
        .unwrap()
        .parse::<ulid::Ulid>()
        .unwrap()
        .increment()
        .unwrap()
        .to_string();
    let rank = events
        .iter_mut()
        .find(|e| e["event_type"] == "debt-importance-declared")
        .unwrap();
    assert!(after.as_str() < rank["debt_event_id"].as_str().unwrap());
    rank["event_id"] = Value::String(after);
    events.sort_by(|a, b| a["event_id"].as_str().cmp(&b["event_id"].as_str()));
    refresh_bundle_checksum(&mut bundle);
    let bad = source.home.join("forward.json");
    fs::write(&bad, serde_json::to_vec(&bundle).unwrap()).unwrap();
    let fresh = Repo::new();
    deliver_git_objects(&source, &fresh);
    for dry in [true, false] {
        let mut cmd = fresh.arc(&fresh.root);
        cmd.args(["replica", "bundle", "import", bad.to_str().unwrap()]);
        if dry {
            cmd.arg("--dry-run");
        }
        let result = cmd.output().unwrap();
        assert!(!result.status.success(), "forward reference was accepted");
        let err = String::from_utf8_lossy(&result.stderr);
        assert!(
            err.contains("debt importance") && err.contains("preceding"),
            "{err}"
        );
        assert!(!fresh.root.join(".git/arc/changes").join(&id).exists());
    }
    stdout(
        fresh
            .arc(&fresh.root)
            .args(["replica", "bundle", "import", full.to_str().unwrap()]),
    );
    if land {
        let explanation = json_stdout(fresh.arc(&fresh.root).args(["explain", &id, "--json"]));
        assert!(importance_rows(&explanation, "declared_facts").is_empty());
        let later = importance_rows(&explanation, "later_knowledge");
        assert_eq!(later.len(), 1);
        assert_eq!(later[0]["against"], state["debt"]["event_id"]);
    }
}
