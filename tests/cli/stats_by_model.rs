use super::common::*;

fn find_row<'a>(output: &'a serde_json::Value, identity: &str) -> &'a serde_json::Value {
    output["models"]
        .as_array()
        .expect("models array")
        .iter()
        .find(|row| row["identity"] == identity)
        .unwrap_or_else(|| panic!("missing row for {identity:?} in {output}"))
}

/// Claim: `arc stats --by-model` groups rows by canonical `harness:model#effort`
/// coordinate across direct and delegated records, keeps label-only rows
/// separate without guessing, computes land rate strictly over `integrated` and
/// `abandoned` (excluding `open`, `closed`, and `superseded`), computes
/// first-patchset approval over closed-out changes only, and exposes all counts
/// in `arc-stats-by-model/2` JSON and text.
#[test]
fn stats_by_model_groups_coordinates_separates_labels_and_computes_rates() {
    let repo = Repo::new();
    let sol = "codex:gpt-6.1-sol#xhigh";
    let opus = "claude:claude-opus-5-5#high";
    let session_reviewer = "claude:9f6db7f4-103d-48ef-be2a-c9948ff02c46:claude-opus-5-5#high";

    // Change 1: integrated, ps-01 approved on first pass.
    // Recorded directly with --harness/--model (not --on-behalf-of) to verify
    // canonical grouping with delegated records of the same coordinate.
    let (c1, wt1) = begin_with_worktree(&repo, "land-first-pass", |cmd| {
        cmd.args([
            "--actor",
            "sol-exec",
            "--harness",
            "codex",
            "--model",
            "gpt-6.1-sol#xhigh",
        ]);
    });
    commit_file(&repo, &wt1, "c1.txt", "v1\n", "feat: c1");
    repo.arc(&wt1)
        .args([
            "--actor",
            "sol-exec",
            "--harness",
            "codex",
            "--model",
            "gpt-6.1-sol#xhigh",
            "snapshot",
            "--solo",
        ])
        .assert()
        .success();
    repo.arc(&wt1)
        .args([
            "--actor",
            "lead",
            "--on-behalf-of",
            session_reviewer,
            "review",
            "--verdict",
            "approved",
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "--actor",
            "sol-exec",
            "--harness",
            "codex",
            "--model",
            "gpt-6.1-sol#xhigh",
            "integrate",
            &c1,
        ])
        .assert()
        .success();

    // Change 2: integrated after rework (ps-01 changes-requested, ps-02 approved).
    // Uses --on-behalf-of codex:gpt-6.1-sol#xhigh so it must group with c1.
    // Reviewer uses a free-form label (`codex-sol`) that must stay separate.
    let (c2, wt2) = begin_with_worktree(&repo, "land-after-rework", |cmd| {
        cmd.args(["--actor", "lead", "--on-behalf-of", sol]);
    });
    commit_file(&repo, &wt2, "c2.txt", "v1\n", "feat: c2 v1");
    repo.arc(&wt2)
        .args(["--actor", "lead", "--on-behalf-of", sol, "snapshot"])
        .assert()
        .success();
    repo.arc(&wt2)
        .args([
            "--actor",
            "lead",
            "--on-behalf-of",
            "codex-sol",
            "review",
            "--verdict",
            "changes-requested",
            "--cause",
            "executor",
        ])
        .assert()
        .success();
    commit_file(&repo, &wt2, "c2.txt", "v2\n", "fix: c2 v2");
    repo.arc(&wt2)
        .args(["--actor", "lead", "--on-behalf-of", sol, "snapshot"])
        .assert()
        .success();
    repo.arc(&wt2)
        .args([
            "--actor",
            "lead",
            "--on-behalf-of",
            "codex-sol",
            "review",
            "--verdict",
            "approved",
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["--actor", "lead", "--on-behalf-of", sol, "integrate", &c2])
        .assert()
        .success();

    // Change 3: abandoned after review requested changes.
    let (c3, wt3) = begin_with_worktree(&repo, "abandoned-work", |cmd| {
        cmd.args(["--actor", "lead", "--on-behalf-of", sol]);
    });
    commit_file(&repo, &wt3, "c3.txt", "v1\n", "feat: c3");
    repo.arc(&wt3)
        .args(["--actor", "lead", "--on-behalf-of", sol, "snapshot"])
        .assert()
        .success();
    repo.arc(&wt3)
        .args([
            "--actor",
            "lead",
            "--on-behalf-of",
            "Codex Sol Reviewer",
            "review",
            "--verdict",
            "changes-requested",
            "--cause",
            "executor",
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "--actor",
            "lead",
            "--on-behalf-of",
            sol,
            "close",
            &c3,
            "--abandoned",
        ])
        .assert()
        .success();

    // Change 4: closed via --assert-integrated (no arc merge), ps-01 approved.
    // Must stay out of land_rate denominator, and count in first_patchset_approval.
    let (c4, wt4) = begin_with_worktree(&repo, "asserted-close", |cmd| {
        cmd.args(["--actor", "lead", "--on-behalf-of", sol]);
    });
    commit_file(&repo, &wt4, "c4.txt", "v1\n", "feat: c4");
    let c4_head = git_out(&wt4, &["rev-parse", "HEAD"]);
    repo.arc(&wt4)
        .args(["--actor", "lead", "--on-behalf-of", sol, "snapshot"])
        .assert()
        .success();
    repo.arc(&wt4)
        .args([
            "--actor",
            "lead",
            "--on-behalf-of",
            opus,
            "review",
            "--verdict",
            "approved",
        ])
        .assert()
        .success();
    git_out(
        &repo.root,
        &["merge", "--no-ff", "-m", "external merge", &c4_head],
    );
    let merged_rev = git_out(&repo.root, &["rev-parse", "HEAD"]);
    repo.arc(&repo.root)
        .args([
            "--actor",
            "lead",
            "--on-behalf-of",
            sol,
            "close",
            &c4,
            "--assert-integrated",
            &merged_rev,
        ])
        .assert()
        .success();

    // Change 5: superseded by c1. Must stay out of land_rate denominator.
    let (c5, wt5) = begin_with_worktree(&repo, "superseded-work", |cmd| {
        cmd.args(["--actor", "lead", "--on-behalf-of", sol]);
    });
    commit_file(&repo, &wt5, "c5.txt", "v1\n", "feat: c5");
    repo.arc(&wt5)
        .args(["--actor", "lead", "--on-behalf-of", sol, "snapshot"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "--actor",
            "lead",
            "--on-behalf-of",
            sol,
            "close",
            &c5,
            "--superseded",
            &c1,
        ])
        .assert()
        .success();

    // Change 6: still open, with ps-01 approved. Excluded from both rates.
    let (_c6, wt6) = begin_with_worktree(&repo, "open-work", |cmd| {
        cmd.args(["--actor", "lead", "--on-behalf-of", sol]);
    });
    commit_file(&repo, &wt6, "c6.txt", "v1\n", "feat: c6");
    repo.arc(&wt6)
        .args(["--actor", "lead", "--on-behalf-of", sol, "snapshot"])
        .assert()
        .success();
    repo.arc(&wt6)
        .args([
            "--actor",
            "lead",
            "--on-behalf-of",
            "GPT-5.6 Sol",
            "review",
            "--verdict",
            "approved",
        ])
        .assert()
        .success();

    // Verify JSON output (`arc-stats-by-model/2`).
    let stats = json_stdout(repo.arc(&repo.root).args(["stats", "--by-model", "--json"]));
    assert_eq!(stats["schema"], "arc-stats-by-model/2", "{stats}");

    let sol_row = find_row(&stats, sol);
    assert_eq!(sol_row["identity_kind"], "coordinate");
    assert_eq!(sol_row["changes"], 6);
    assert_eq!(
        sol_row["changes_by_state"],
        serde_json::json!({
            "integrated": 2,
            "abandoned": 1,
            "closed": 1,
            "superseded": 1,
            "open": 1,
        })
    );
    assert_eq!(sol_row["land_rate"]["count"], 2);
    assert_eq!(sol_row["land_rate"]["of"], 3);
    assert!((sol_row["land_rate"]["rate"].as_f64().unwrap() - (2.0 / 3.0)).abs() < 1e-12);
    assert_eq!(sol_row["first_patchset_approval"]["count"], 2);
    assert_eq!(sol_row["first_patchset_approval"]["of"], 5);
    assert!((sol_row["first_patchset_approval"]["rate"].as_f64().unwrap() - 0.4).abs() < 1e-12);
    assert_eq!(sol_row["patchsets"], 7);
    assert_eq!(sol_row["rework_rounds_caused"], 1);
    assert_eq!(sol_row["verdicts"], 0);

    // Session-subject reviewer (`claude:<uuid>:claude-opus-5-5#high`) merged
    // with direct coordinate `claude:claude-opus-5-5#high`.
    let opus_row = find_row(&stats, opus);
    assert_eq!(opus_row["identity_kind"], "coordinate");
    assert_eq!(opus_row["changes"], 2);
    assert_eq!(
        opus_row["changes_by_state"],
        serde_json::json!({
            "integrated": 1,
            "abandoned": 0,
            "closed": 1,
            "superseded": 0,
            "open": 0,
        })
    );
    assert_eq!(opus_row["land_rate"]["count"], 1);
    assert_eq!(opus_row["land_rate"]["of"], 1);
    assert_eq!(opus_row["land_rate"]["rate"], 1.0);
    assert_eq!(opus_row["first_patchset_approval"]["count"], 2);
    assert_eq!(opus_row["first_patchset_approval"]["of"], 2);
    assert_eq!(opus_row["first_patchset_approval"]["rate"], 1.0);
    assert_eq!(opus_row["verdicts"], 2);

    // Label-only rows stay separate and are never merged into `codex:gpt-6.1-sol#xhigh`.
    let label_rework = find_row(&stats, "codex-sol");
    assert_eq!(label_rework["identity_kind"], "label");
    assert_eq!(label_rework["changes"], 1);
    assert_eq!(label_rework["changes_by_state"]["integrated"], 1);
    assert_eq!(label_rework["verdicts"], 2);

    let label_abandoned = find_row(&stats, "Codex Sol Reviewer");
    assert_eq!(label_abandoned["identity_kind"], "label");
    assert_eq!(label_abandoned["changes_by_state"]["abandoned"], 1);
    assert_eq!(label_abandoned["land_rate"]["count"], 0);
    assert_eq!(label_abandoned["land_rate"]["of"], 1);
    assert_eq!(label_abandoned["land_rate"]["rate"], 0.0);

    // Open-only label has 0/0 denominator -> null rates.
    let label_open = find_row(&stats, "GPT-5.6 Sol");
    assert_eq!(label_open["identity_kind"], "label");
    assert_eq!(label_open["changes_by_state"]["open"], 1);
    assert_eq!(label_open["land_rate"]["count"], 0);
    assert_eq!(label_open["land_rate"]["of"], 0);
    assert!(label_open["land_rate"]["rate"].is_null());
    assert_eq!(label_open["first_patchset_approval"]["count"], 0);
    assert_eq!(label_open["first_patchset_approval"]["of"], 0);
    assert!(label_open["first_patchset_approval"]["rate"].is_null());

    // Verify text output shows rates with counts beside them and n/a when denominator is 0.
    let text = stdout(repo.arc(&repo.root).args(["stats", "--by-model"]));
    assert!(text.contains("land-rate"), "{text}");
    assert!(text.contains("first-pass"), "{text}");
    assert!(text.contains("66.7% (2/3)"), "{text}");
    assert!(text.contains("40.0% (2/5)"), "{text}");
    assert!(text.contains("n/a (0/0)"), "{text}");
    assert!(text.contains("codex-sol"), "{text}");
    assert!(text.contains("Codex Sol Reviewer"), "{text}");
    assert!(text.contains("GPT-5.6 Sol"), "{text}");
    let _ = c2;
}

fn begin_with_worktree(
    repo: &Repo,
    slug: &str,
    configure: impl FnOnce(&mut AssertCommand),
) -> (String, PathBuf) {
    let mut cmd = repo.arc(&repo.root);
    configure(&mut cmd);
    let out = stdout(cmd.args(["begin", slug]));
    let change_id = out
        .lines()
        .find_map(|line| line.strip_prefix("change: "))
        .expect("change line")
        .trim()
        .to_string();
    let worktree = out
        .lines()
        .find_map(|line| line.strip_prefix("worktree: "))
        .expect("worktree line")
        .trim()
        .to_string();
    (change_id, PathBuf::from(worktree))
}

fn commit_file(repo: &Repo, dir: &Path, name: &str, content: &str, msg: &str) {
    let _ = repo;
    fs::write(dir.join(name), content).unwrap();
    git_out(dir, &["add", name]);
    git_out(dir, &["commit", "-m", msg]);
}

/// A recorder listed as a contributor can use separate model evidence.
/// A sessionless worker declaration alone cannot establish the recorder.
#[test]
fn contributing_recorder_uses_only_its_own_model_evidence() {
    for (slug, recorded, expected) in [
        ("separate", Some("lead.2#low"), "fixture:lead.2#low"),
        ("missing", None, "lead"),
    ] {
        let repo = Repo::new();
        let (_, wt) = begin_with_worktree(&repo, slug, |cmd| {
            cmd.args(["--actor", "lead"]);
        });
        commit_file(&repo, &wt, "work", "content", "feat: work");
        let mut snapshot = repo.arc(&wt);
        snapshot.env_remove("ARC_MODEL");
        if let Some(model) = recorded {
            snapshot.env("ARC_MODEL", model);
        }
        snapshot
            .args([
                "snapshot",
                "--solo",
                "--actor",
                "lead",
                "--harness",
                "fixture",
                "--on-behalf-of",
                "agent:worker.7#high",
            ])
            .assert()
            .success();
        let stats = json_stdout(repo.arc(&repo.root).args(["stats", "--by-model", "--json"]));
        let authors: Vec<_> = stats["models"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["patchsets"] == 1)
            .map(|row| row["identity"].as_str().unwrap())
            .collect();
        assert_eq!(authors, [expected]);
    }
}

/// Regression tests covering contributor attribution, session-subject
/// normalization, verbatim label whitespace preservation, and first-patchset
/// approval after rework.
#[test]
fn stats_by_model_attribution_edges_and_post_approval_rework() {
    let repo = Repo::new();
    let uuid1 = "01a1d771-d401-7bd0-8b41-dd9ce2d9410a";
    let uuid2 = "01a1d771-d401-7bd0-8b41-dd9ce2d9410b";
    let uuid3 = "01a1d771-d401-7bd0-8b41-dd9ce2d9410c";
    let uuid4 = "01a1d771-d401-7bd0-8b41-dd9ce2d9410d";

    // 1. Unrelated bare-session contributor with --on-behalf-of codex:gpt-guess#high
    //    must keep the bare-session label and never credit codex:gpt-guess#high.
    let (_c1, wt1) = begin_with_worktree(&repo, "edge-unrelated-contrib", |cmd| {
        cmd.args(["--actor", "lead"]);
    });
    commit_file(&repo, &wt1, "a.txt", "1\n", "feat: a");
    let bare_session_1 = format!("codex:{uuid1}");
    repo.arc(&wt1)
        .args([
            "--actor",
            "lead",
            "--on-behalf-of",
            "codex:gpt-guess#high",
            "snapshot",
            "--contributors",
            &bare_session_1,
        ])
        .assert()
        .success();

    // 2. Shared patchset with --contributors codex:<uuid2>,other,
    //    --on-behalf-of codex:<uuid2>, and --model gpt-flag#high must credit
    //    codex:gpt-flag#high for the named session and keep `other` as a label.
    let (_c2, wt2) = begin_with_worktree(&repo, "edge-shared-flag-model", |cmd| {
        cmd.args(["--actor", "lead"]);
    });
    commit_file(&repo, &wt2, "b.txt", "1\n", "feat: b");
    let bare_session_2 = format!("codex:{uuid2}");
    repo.arc(&wt2)
        .args([
            "--actor",
            "lead",
            "--on-behalf-of",
            &bare_session_2,
            "--model",
            "gpt-flag#high",
            "snapshot",
            "--contributors",
            &format!("{bare_session_2},other-shared"),
        ])
        .assert()
        .success();

    // 3. Shared patchset with --actor lead --harness claude
    //    --on-behalf-of codex:<uuid3>:gpt-test#high --contributors lead,other
    //    must NOT emit a bogus claude:gpt-test#high coordinate.
    let (_c3, wt3) = begin_with_worktree(&repo, "edge-delegated-recorder", |cmd| {
        cmd.args(["--actor", "lead"]);
    });
    commit_file(&repo, &wt3, "c.txt", "1\n", "feat: c");
    let delegated_subject = format!("codex:{uuid3}:gpt-test#high");
    repo.arc(&wt3)
        .args([
            "--actor",
            "lead",
            "--harness",
            "claude",
            "--on-behalf-of",
            &delegated_subject,
            "snapshot",
            "--contributors",
            "lead,other-delegated",
        ])
        .assert()
        .success();

    // 4. Session-form contributor `codex:<uuid4>:gpt-contributor#high` must
    //    normalize to `codex:gpt-contributor#high` without retaining the UUID.
    let (_c4, wt4) = begin_with_worktree(&repo, "edge-session-contrib", |cmd| {
        cmd.args(["--actor", "lead"]);
    });
    commit_file(&repo, &wt4, "d.txt", "1\n", "feat: d");
    let session_contrib = format!("codex:{uuid4}:gpt-contributor#high");
    repo.arc(&wt4)
        .args([
            "--actor",
            "lead",
            "snapshot",
            "--contributors",
            &session_contrib,
        ])
        .assert()
        .success();

    // 5. ps-01 approved, then changes requested on ps-01, then revised ps-02
    //    approved, then abandoned: must report rework_rounds_caused == 1 AND
    //    first_patchset_approval == 0/1 (NOT 1/1).
    let (c5, wt5) = begin_with_worktree(&repo, "edge-post-approval-rework", |cmd| {
        cmd.args(["--actor", "lead", "--on-behalf-of", "codex:gpt-rework#high"]);
    });
    commit_file(&repo, &wt5, "e.txt", "v1\n", "feat: e v1");
    repo.arc(&wt5)
        .args([
            "--actor",
            "lead",
            "--on-behalf-of",
            "codex:gpt-rework#high",
            "snapshot",
        ])
        .assert()
        .success();
    repo.arc(&wt5)
        .args([
            "--actor",
            "rev-a",
            "--on-behalf-of",
            "claude:claude-opus-5-5#high",
            "review",
            "--verdict",
            "approved",
        ])
        .assert()
        .success();
    repo.arc(&wt5)
        .args([
            "--actor",
            "rev-b",
            "--on-behalf-of",
            "claude:claude-opus-5-5#xhigh",
            "review",
            "--verdict",
            "changes-requested",
            "--cause",
            "executor",
        ])
        .assert()
        .success();
    commit_file(&repo, &wt5, "e.txt", "v2\n", "fix: e v2");
    repo.arc(&wt5)
        .args([
            "--actor",
            "lead",
            "--on-behalf-of",
            "codex:gpt-rework#high",
            "snapshot",
        ])
        .assert()
        .success();
    repo.arc(&wt5)
        .args([
            "--actor",
            "rev-b",
            "--on-behalf-of",
            "claude:claude-opus-5-5#xhigh",
            "review",
            "--verdict",
            "approved",
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "--actor",
            "lead",
            "--on-behalf-of",
            "codex:gpt-rework#high",
            "close",
            &c5,
            "--abandoned",
        ])
        .assert()
        .success();

    // 6. Whitespace-distinct labels `'  Label  '` and `'Label'` stay distinct
    //    and preserve verbatim spelling.
    let (_c6, wt6) = begin_with_worktree(&repo, "edge-whitespace-labels", |cmd| {
        cmd.args(["--actor", "lead", "--on-behalf-of", "  Label  "]);
    });
    commit_file(&repo, &wt6, "f.txt", "1\n", "feat: f");
    repo.arc(&wt6)
        .args(["--actor", "lead", "--on-behalf-of", "Label", "snapshot"])
        .assert()
        .success();

    let stats = json_stdout(repo.arc(&repo.root).args(["stats", "--by-model", "--json"]));
    let models = stats["models"].as_array().expect("models array");
    let has = |id: &str| models.iter().any(|row| row["identity"] == id);

    // Edge 1 assertions
    assert!(!has("codex:gpt-guess#high"), "{stats}");
    let row1 = find_row(&stats, &bare_session_1);
    assert_eq!(row1["identity_kind"], "label");
    assert_eq!(row1["patchsets"], 1);

    // Edge 2 assertions
    let row2 = find_row(&stats, "codex:gpt-flag#high");
    assert_eq!(row2["identity_kind"], "coordinate");
    assert_eq!(row2["patchsets"], 1);
    assert!(!has(&bare_session_2), "{stats}");
    let row2_other = find_row(&stats, "other-shared");
    assert_eq!(row2_other["identity_kind"], "label");
    assert_eq!(row2_other["patchsets"], 1);

    // Edge 3 assertions
    assert!(!has("claude:gpt-test#high"), "{stats}");
    let row3_lead = find_row(&stats, "lead");
    assert_eq!(row3_lead["identity_kind"], "label");
    assert_eq!(row3_lead["patchsets"], 1);
    let row3_other = find_row(&stats, "other-delegated");
    assert_eq!(row3_other["identity_kind"], "label");
    assert_eq!(row3_other["patchsets"], 1);

    // Edge 4 assertions
    assert!(!has(&session_contrib), "{stats}");
    let row4 = find_row(&stats, "codex:gpt-contributor#high");
    assert_eq!(row4["identity_kind"], "coordinate");
    assert_eq!(row4["patchsets"], 1);

    // Edge 5 assertions
    let row5 = find_row(&stats, "codex:gpt-rework#high");
    assert_eq!(row5["rework_rounds_caused"], 1);
    assert_eq!(row5["first_patchset_approval"]["count"], 0);
    assert_eq!(row5["first_patchset_approval"]["of"], 1);
    assert_eq!(row5["first_patchset_approval"]["rate"], 0.0);

    // Edge 6 assertions
    let row6_padded = find_row(&stats, "  Label  ");
    assert_eq!(row6_padded["identity_kind"], "label");
    assert_eq!(row6_padded["patchsets"], 0);
    let row6_plain = find_row(&stats, "Label");
    assert_eq!(row6_plain["identity_kind"], "label");
    assert_eq!(row6_plain["patchsets"], 1);
}

/// Regression test for clean rebase replay: when `ps-01` was recorded with a
/// delegated session subject and shared contributors including the recorder,
/// advancing `master` and running `arc rebase` must preserve the source
/// attribution on `lead` without emitting a phantom `<recorder-harness>:<delegated-model>`
/// coordinate.
#[test]
fn stats_by_model_clean_rebase_preserves_source_attribution_without_phantom_coordinate() {
    let repo = Repo::new();
    let uuid = "01a1d771-d401-7bd0-8b41-dd9ce2d9410e";
    let delegated = format!("codex:{uuid}:gpt-carry#high");

    let (change_id, wt) = begin_with_worktree(&repo, "rebase-carry", |cmd| {
        cmd.args(["--actor", "lead"]);
    });
    commit_file(&repo, &wt, "feature.txt", "v1\n", "feat: feature");
    repo.arc(&wt)
        .args([
            "--actor",
            "lead",
            "--harness",
            "claude",
            "--on-behalf-of",
            &delegated,
            "snapshot",
            "--contributors",
            "lead,helper",
        ])
        .assert()
        .success();

    // Advance master with a disjoint file, then run a clean `arc rebase`.
    commit_file(&repo, &repo.root, "upstream.txt", "u1\n", "chore: upstream");
    repo.arc(&wt)
        .args([
            "--actor",
            "lead",
            "--harness",
            "claude",
            "rebase",
            &change_id,
        ])
        .assert()
        .success();

    let stats = json_stdout(repo.arc(&repo.root).args(["stats", "--by-model", "--json"]));
    let models = stats["models"].as_array().expect("models array");
    let has = |id: &str| models.iter().any(|row| row["identity"] == id);

    assert!(!has("claude:gpt-carry#high"), "{stats}");
    let lead = find_row(&stats, "lead");
    assert_eq!(lead["identity_kind"], "label");
    assert_eq!(lead["changes"], 1);
    assert_eq!(lead["patchsets"], 2);
    let helper = find_row(&stats, "helper");
    assert_eq!(helper["identity_kind"], "label");
    assert_eq!(helper["changes"], 1);
    assert_eq!(helper["patchsets"], 2);
}

/// Regression test for two-snapshot attribution: when `ps-01` establishes a
/// model for an exact `harness:<uuid>` contributor and `ps-02` names the same
/// bare `harness:<uuid>` contributor without `--on-behalf-of` or `--model`,
/// stats must reuse the established coordinate instead of splitting the change
/// across the coordinate and the bare-session label.
#[test]
fn stats_by_model_later_snapshot_reuses_exact_session_coordinate() {
    let repo = Repo::new();
    let uuid = "01a1d771-d401-7bd0-8b41-dd9ce2d9410f";
    let bare = format!("codex:{uuid}");
    let delegated = format!("codex:{uuid}:gpt-repeat#high");
    let contributors = format!("{bare},helper");

    let (_change_id, wt) = begin_with_worktree(&repo, "repeat-session", |cmd| {
        cmd.args(["--actor", "lead"]);
    });
    commit_file(&repo, &wt, "work.txt", "v1\n", "feat: v1");
    repo.arc(&wt)
        .args([
            "--actor",
            "lead",
            "--on-behalf-of",
            &delegated,
            "snapshot",
            "--contributors",
            &contributors,
        ])
        .assert()
        .success();

    commit_file(&repo, &wt, "work.txt", "v2\n", "feat: v2");
    repo.arc(&wt)
        .args([
            "--actor",
            "lead",
            "snapshot",
            "--contributors",
            &contributors,
        ])
        .assert()
        .success();

    let stats = json_stdout(repo.arc(&repo.root).args(["stats", "--by-model", "--json"]));
    let models = stats["models"].as_array().expect("models array");
    let has = |id: &str| models.iter().any(|row| row["identity"] == id);

    assert!(!has(&bare), "{stats}");
    let coord = find_row(&stats, "codex:gpt-repeat#high");
    assert_eq!(coord["identity_kind"], "coordinate");
    assert_eq!(coord["changes"], 1);
    assert_eq!(coord["patchsets"], 2);
    let helper = find_row(&stats, "helper");
    assert_eq!(helper["identity_kind"], "label");
    assert_eq!(helper["changes"], 1);
    assert_eq!(helper["patchsets"], 2);
}

/// Regression test for same-session alias lookup: explicit contributor models
/// sharing one session UUID must both be credited, and a bare session paired
/// with an explicit session-qualified model must resolve to that coordinate
/// rather than emitting raw labels.
#[test]
fn stats_by_model_same_session_contributors_preserve_explicit_models() {
    let repo = Repo::new();
    let uuid1 = "01a1d771-d401-7bd0-8b41-dd9ce2d94110";
    let uuid2 = "01a1d771-d401-7bd0-8b41-dd9ce2d94111";
    let probe1 = format!("codex:{uuid1}:gpt-probe#high");
    let newer1 = format!("codex:{uuid1}:gpt-new#medium");
    let bare2 = format!("codex:{uuid2}");
    let probe2 = format!("codex:{uuid2}:gpt-pair#high");

    // Case 1: two explicit session-qualified models on one snapshot.
    let (_c1, wt1) = begin_with_worktree(&repo, "same-session-two-models", |cmd| {
        cmd.args(["--actor", "lead"]);
    });
    commit_file(&repo, &wt1, "a.txt", "1\n", "feat: a");
    repo.arc(&wt1)
        .args([
            "--actor",
            "lead",
            "--harness",
            "claude",
            "snapshot",
            "--contributors",
            &format!("{probe1},{newer1}"),
        ])
        .assert()
        .success();

    // Case 2: bare session followed by explicit session-qualified model.
    let (_c2, wt2) = begin_with_worktree(&repo, "same-session-bare-and-explicit", |cmd| {
        cmd.args(["--actor", "lead"]);
    });
    commit_file(&repo, &wt2, "b.txt", "1\n", "feat: b");
    repo.arc(&wt2)
        .args([
            "--actor",
            "lead",
            "--harness",
            "claude",
            "snapshot",
            "--contributors",
            &format!("{bare2},{probe2}"),
        ])
        .assert()
        .success();

    let stats = json_stdout(repo.arc(&repo.root).args(["stats", "--by-model", "--json"]));
    let models = stats["models"].as_array().expect("models array");
    let has = |id: &str| models.iter().any(|row| row["identity"] == id);

    let r_probe = find_row(&stats, "codex:gpt-probe#high");
    assert_eq!(r_probe["identity_kind"], "coordinate");
    assert_eq!(r_probe["patchsets"], 1);
    let r_new = find_row(&stats, "codex:gpt-new#medium");
    assert_eq!(r_new["identity_kind"], "coordinate");
    assert_eq!(r_new["patchsets"], 1);
    assert!(!has(&probe1), "{stats}");
    assert!(!has(&newer1), "{stats}");

    let r_pair = find_row(&stats, "codex:gpt-pair#high");
    assert_eq!(r_pair["identity_kind"], "coordinate");
    assert_eq!(r_pair["patchsets"], 1);
    assert!(!has(&bare2), "{stats}");
    assert!(!has(&probe2), "{stats}");
}

/// Regression test for multi-model session ambiguity: when `ps-01` establishes
/// two distinct models for one session UUID and `ps-02` names only the bare
/// session UUID, `ps-02` must remain a bare-session label rather than
/// arbitrarily inheriting the lexically last model (regardless of contributor
/// argument order).
#[test]
fn stats_by_model_bare_session_stays_label_after_multi_model_snapshot() {
    let uuid = "01a1d771-d401-7bd0-8b41-dd9ce2d94199";
    let bare = format!("codex:{uuid}");
    let alpha = format!("codex:{uuid}:gpt-alpha#high");
    let beta = format!("codex:{uuid}:gpt-beta#medium");

    for contributors_arg in [format!("{alpha},{beta}"), format!("{beta},{alpha}")] {
        let repo = Repo::new();
        let (_change_id, wt) = begin_with_worktree(&repo, "ambiguous-session", |cmd| {
            cmd.args(["--actor", "lead"]);
        });
        commit_file(&repo, &wt, "work.txt", "v1\n", "feat: v1");
        repo.arc(&wt)
            .args([
                "--actor",
                "lead",
                "--on-behalf-of",
                "observer",
                "snapshot",
                "--contributors",
                &contributors_arg,
            ])
            .assert()
            .success();

        commit_file(&repo, &wt, "work.txt", "v2\n", "feat: v2");
        repo.arc(&wt)
            .args([
                "--actor",
                "lead",
                "--on-behalf-of",
                "observer",
                "snapshot",
                "--contributors",
                &bare,
            ])
            .assert()
            .success();

        let stats = json_stdout(repo.arc(&repo.root).args(["stats", "--by-model", "--json"]));

        let r_alpha = find_row(&stats, "codex:gpt-alpha#high");
        assert_eq!(r_alpha["identity_kind"], "coordinate", "{contributors_arg}");
        assert_eq!(r_alpha["patchsets"], 1, "{contributors_arg}");

        let r_beta = find_row(&stats, "codex:gpt-beta#medium");
        assert_eq!(r_beta["identity_kind"], "coordinate", "{contributors_arg}");
        assert_eq!(r_beta["patchsets"], 1, "{contributors_arg}");

        let r_bare = find_row(&stats, &bare);
        assert_eq!(r_bare["identity_kind"], "label", "{contributors_arg}");
        assert_eq!(r_bare["patchsets"], 1, "{contributors_arg}");
    }
}

/// Regression test for current-patchset session ambiguity blocking historical
/// session inference: when `ps-01` establishes only a session-qualified prior
/// model (`S:gpt-prior#low`) and `ps-02` declares competing explicit models
/// alongside the bare session (`S:gpt-alpha#high,S:gpt-beta#medium,S`), bare
/// `S` must stay a label instead of falling back to `gpt-prior#low`.
#[test]
fn stats_by_model_current_ambiguous_session_blocks_historical_fallback() {
    let repo = Repo::new();
    let uuid = "01a1d771-d401-7bd0-8b41-dd9ce2d94999";
    let bare = format!("codex:{uuid}");
    let prior = format!("codex:{uuid}:gpt-prior#low");
    let alpha = format!("codex:{uuid}:gpt-alpha#high");
    let beta = format!("codex:{uuid}:gpt-beta#medium");

    let (_change_id, wt) = begin_with_worktree(&repo, "ambiguous-blocks-history", |cmd| {
        cmd.args(["--actor", "lead", "--on-behalf-of", "observer"]);
    });
    commit_file(&repo, &wt, "work.txt", "v1\n", "feat: v1");
    repo.arc(&wt)
        .args([
            "--actor",
            "lead",
            "--on-behalf-of",
            "observer",
            "snapshot",
            "--contributors",
            &prior,
        ])
        .assert()
        .success();

    commit_file(&repo, &wt, "work.txt", "v2\n", "feat: v2");
    repo.arc(&wt)
        .args([
            "--actor",
            "lead",
            "--on-behalf-of",
            "observer",
            "snapshot",
            "--contributors",
            &format!("{alpha},{beta},{bare}"),
        ])
        .assert()
        .success();

    let stats = json_stdout(repo.arc(&repo.root).args(["stats", "--by-model", "--json"]));

    let r_prior = find_row(&stats, "codex:gpt-prior#low");
    assert_eq!(r_prior["identity_kind"], "coordinate");
    assert_eq!(r_prior["patchsets"], 1);

    let r_alpha = find_row(&stats, "codex:gpt-alpha#high");
    assert_eq!(r_alpha["identity_kind"], "coordinate");
    assert_eq!(r_alpha["patchsets"], 1);

    let r_beta = find_row(&stats, "codex:gpt-beta#medium");
    assert_eq!(r_beta["identity_kind"], "coordinate");
    assert_eq!(r_beta["patchsets"], 1);

    let r_bare = find_row(&stats, &bare);
    assert_eq!(r_bare["identity_kind"], "label");
    assert_eq!(r_bare["patchsets"], 1);
}

/// Regression test for mixed-source session ambiguity persisting across
/// snapshots: when `ps-02` has conflicting `--on-behalf-of` (`S:gpt-beta#medium`)
/// and explicit contributor peer (`S:gpt-alpha#high,S`), `ps-02` credits `alpha`
/// and bare `S` (not `beta`), and `ps-03` with bare `S` alone must stay a bare
/// label rather than inheriting `alpha`.
#[test]
fn stats_by_model_mixed_source_session_ambiguity_persists_across_snapshots() {
    let repo = Repo::new();
    let uuid = "01a1d771-d401-7bd0-8b41-dd9ce2d94121";
    let bare = format!("codex:{uuid}");
    let prior = format!("codex:{uuid}:gpt-prior#low");
    let alpha = format!("codex:{uuid}:gpt-alpha#high");
    let beta = format!("codex:{uuid}:gpt-beta#medium");

    let (_change_id, wt) = begin_with_worktree(&repo, "mixed-source-ambiguity", |cmd| {
        cmd.args(["--actor", "lead", "--on-behalf-of", "observer"]);
    });
    commit_file(&repo, &wt, "work.txt", "v1\n", "feat: v1");
    repo.arc(&wt)
        .args([
            "--actor",
            "lead",
            "--on-behalf-of",
            "observer",
            "snapshot",
            "--contributors",
            &prior,
        ])
        .assert()
        .success();

    commit_file(&repo, &wt, "work.txt", "v2\n", "feat: v2");
    repo.arc(&wt)
        .args([
            "--actor",
            "lead",
            "--on-behalf-of",
            &beta,
            "snapshot",
            "--contributors",
            &format!("{alpha},{bare}"),
        ])
        .assert()
        .success();

    commit_file(&repo, &wt, "work.txt", "v3\n", "feat: v3");
    repo.arc(&wt)
        .args([
            "--actor",
            "lead",
            "--on-behalf-of",
            "observer",
            "snapshot",
            "--contributors",
            &bare,
        ])
        .assert()
        .success();

    let stats = json_stdout(repo.arc(&repo.root).args(["stats", "--by-model", "--json"]));
    let models = stats["models"].as_array().expect("models array");
    let has = |id: &str| models.iter().any(|row| row["identity"] == id);

    assert!(!has("codex:gpt-beta#medium"), "{stats}");

    let r_prior = find_row(&stats, "codex:gpt-prior#low");
    assert_eq!(r_prior["identity_kind"], "coordinate");
    assert_eq!(r_prior["patchsets"], 1);

    let r_alpha = find_row(&stats, "codex:gpt-alpha#high");
    assert_eq!(r_alpha["identity_kind"], "coordinate");
    assert_eq!(r_alpha["patchsets"], 1);

    let r_bare = find_row(&stats, &bare);
    assert_eq!(r_bare["identity_kind"], "label");
    assert_eq!(r_bare["patchsets"], 2);
}

/// Regression test for labeled session alias + explicit `--model` conflict:
/// `--on-behalf-of "S (alias)" --model gpt-beta#medium --contributors "S:gpt-alpha#high,S"`
/// must detect the conflict on the recording snapshot itself (crediting `alpha`
/// once and bare `S` once, never `beta`), and a subsequent snapshot with bare
/// `S` must credit bare `S` a second time.
#[test]
fn stats_by_model_labeled_session_alias_flag_model_conflicts_immediately_and_persists() {
    let repo = Repo::new();
    let uuid = "01a1d771-d401-7bd0-8b41-dd9ce2d94121";
    let bare = format!("codex:{uuid}");
    let alias = format!("{bare} (alias)");
    let alpha = format!("codex:{uuid}:gpt-alpha#high");

    let (_change_id, wt) = begin_with_worktree(&repo, "labeled-alias-flag-conflict", |cmd| {
        cmd.args(["--actor", "lead", "--on-behalf-of", "observer"]);
    });
    commit_file(&repo, &wt, "work.txt", "v1\n", "feat: v1");
    repo.arc(&wt)
        .args([
            "--actor",
            "lead",
            "--on-behalf-of",
            &alias,
            "--model",
            "gpt-beta#medium",
            "snapshot",
            "--contributors",
            &format!("{alpha},{bare}"),
        ])
        .assert()
        .success();

    commit_file(&repo, &wt, "work.txt", "v2\n", "feat: v2");
    repo.arc(&wt)
        .args([
            "--actor",
            "lead",
            "--on-behalf-of",
            "observer",
            "snapshot",
            "--contributors",
            &bare,
        ])
        .assert()
        .success();

    let stats = json_stdout(repo.arc(&repo.root).args(["stats", "--by-model", "--json"]));
    let models = stats["models"].as_array().expect("models array");
    let has = |id: &str| models.iter().any(|row| row["identity"] == id);

    assert!(!has("codex:gpt-beta#medium"), "{stats}");

    let r_alpha = find_row(&stats, "codex:gpt-alpha#high");
    assert_eq!(r_alpha["identity_kind"], "coordinate");
    assert_eq!(r_alpha["patchsets"], 1);

    let r_bare = find_row(&stats, &bare);
    assert_eq!(r_bare["identity_kind"], "label");
    assert_eq!(r_bare["patchsets"], 2);
}

/// Claim: `arc stats --reviews` (`arc-stats-reviews/1`) keys rows lexically by
/// `(reviewer, author)` plus per-reviewer subtotals, uses distinct-CR-patchset
/// rounds (not panel verdict count), keeps standalone findings under their own
/// event actor without joining onto verdicts, separates `deferred` from
/// `recorded_pushback_share`, and computes pair-only `post_first_cr_growth`
/// strictly via `RecordedOnly` with zero Git diff forks.
#[test]
fn stats_reviews_reports_lexical_pairs_rounds_attribution_pushback_and_zero_git_fork_growth() {
    let repo = Repo::new();
    let neon = "antigravity:gemini-4-neon#xhigh";
    let opus = "claude:claude-opus-5-5#high";
    let sol = "codex:gpt-6.2-sol#medium";

    // Create a hot todo so a finding can be deferred cleanly.
    let todo_out = stdout(
        repo.arc(&repo.root)
            .args(["journal", "todo", "deferred-home", "--body-file", "-"])
            .write_stdin("# Deferred home\n\nTarget home for deferred finding.\n"),
    );
    let todo_file = PathBuf::from(todo_out.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();

    // Change 1 (authored by Neon, reviewed by Sol with a 2-verdict CR panel on
    // ps-01, 5 inline findings across dispositions, 1 unlinked standalone
    // finding filed directly by Neon as lead, and 2->6 line growth on ps-02).
    let (c1, wt1) = begin_with_worktree(&repo, "reviews-c1", |cmd| {
        cmd.args(["--actor", "lead", "--on-behalf-of", neon]);
    });
    commit_file(&repo, &wt1, "c1.txt", "line1\nline2\n", "feat: c1 v1");
    repo.arc(&wt1)
        .args(["--actor", "lead", "--on-behalf-of", neon, "snapshot"])
        .assert()
        .success();

    let rev1 = stdout(
        repo.arc(&wt1)
            .args([
                "--actor",
                "lead",
                "--on-behalf-of",
                sol,
                "review",
                "--verdict",
                "changes-requested",
                "--cause",
                "executor",
                "--findings-json",
                "-",
            ])
            .write_stdin(
                r#"[
                    {"summary":"Real bug","severity":"major","blocking":true},
                    {"summary":"Speculative claim","severity":"minor","blocking":true},
                    {"summary":"Later cleanup","severity":"minor","blocking":true},
                    {"summary":"Disputed claim","severity":"major","blocking":true},
                    {"summary":"Open note","severity":"note","blocking":false}
                ]"#,
            ),
    );
    let fids: Vec<&str> = rev1
        .lines()
        .filter_map(|line| line.strip_prefix("finding: "))
        .collect();
    assert_eq!(fids.len(), 5, "{rev1}");

    // Second CR verdict on the SAME ps-01 (panel / re-read): verdicts = 2,
    // rounds_opened must still be 1!
    repo.arc(&wt1)
        .args([
            "--actor",
            "lead",
            "--on-behalf-of",
            sol,
            "review",
            "--verdict",
            "changes-requested",
            "--cause",
            "brief",
        ])
        .assert()
        .success();

    // Standalone finding filed by Neon (lead) WITHOUT --on-behalf-of: must
    // attribute to Neon, NOT Sol!
    repo.arc(&wt1)
        .args([
            "--actor",
            "lead",
            "--harness",
            "antigravity",
            "--model",
            "gemini-4-neon#xhigh",
            "rounds",
            "finding",
            &c1,
            "--severity",
            "minor",
            "--summary",
            "Lead transcribed note",
        ])
        .assert()
        .success();

    // Grow diff from 2 lines to 6 lines on ps-02 and record distinct dispositions.
    commit_file(
        &repo,
        &wt1,
        "c1.txt",
        "line1\nline2\nline3\nline4\nline5\nline6\n",
        "fix: expand c1",
    );
    repo.arc(&wt1)
        .args([
            "resolve", &c1, fids[0], "--status", "resolved", "--commit", "HEAD",
        ])
        .assert()
        .success();
    repo.arc(&wt1)
        .args(["resolve", &c1, fids[1], "--status", "obsolete"])
        .assert()
        .success();
    repo.arc(&wt1)
        .args([
            "resolve", &c1, fids[2], "--status", "deferred", "--to", &todo_file,
        ])
        .assert()
        .success();
    repo.arc(&wt1)
        .args(["resolve", &c1, fids[3], "--status", "disputed"])
        .assert()
        .success();
    repo.arc(&wt1)
        .args(["--actor", "lead", "--on-behalf-of", neon, "snapshot"])
        .assert()
        .success();

    // Change 2 (authored by Neon, reviewed by Sol, footprint stripped on disk
    // to simulate a legacy change -> counts in `growth_unavailable` without
    // spawning Git).
    let (c2, wt2) = begin_with_worktree(&repo, "reviews-legacy", |cmd| {
        cmd.args(["--actor", "lead", "--on-behalf-of", neon]);
    });
    commit_file(&repo, &wt2, "c2.txt", "a\nb\n", "feat: c2 v1");
    repo.arc(&wt2)
        .args(["--actor", "lead", "--on-behalf-of", neon, "snapshot"])
        .assert()
        .success();
    repo.arc(&wt2)
        .args([
            "--actor",
            "lead",
            "--on-behalf-of",
            sol,
            "review",
            "--verdict",
            "changes-requested",
            "--cause",
            "executor",
        ])
        .assert()
        .success();
    // Strip `footprint` from c2's patchset event file to simulate a legacy change.
    let c2_events_dir = repo.root.join(".git/arc/changes").join(&c2).join("events");
    for entry in fs::read_dir(&c2_events_dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "json") {
            let mut val: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
            if val["event_type"] == "patchset-added" {
                val.as_object_mut().unwrap().remove("footprint");
                fs::write(&path, serde_json::to_string_pretty(&val).unwrap()).unwrap();
            }
        }
    }

    // Change 3 (authored by Neon, approved by Opus: Opus has 0% CR, Sol has
    // 100% CR; lexical order must still put Opus BEFORE Sol).
    let (_c3, wt3) = begin_with_worktree(&repo, "reviews-c3", |cmd| {
        cmd.args(["--actor", "lead", "--on-behalf-of", neon]);
    });
    commit_file(&repo, &wt3, "c3.txt", "ok\n", "feat: c3");
    repo.arc(&wt3)
        .args(["--actor", "lead", "--on-behalf-of", neon, "snapshot"])
        .assert()
        .success();
    repo.arc(&wt3)
        .args([
            "--actor",
            "lead",
            "--on-behalf-of",
            opus,
            "review",
            "--verdict",
            "approved",
        ])
        .assert()
        .success();

    let git_trace = repo.home.join("stats-reviews-trace2.jsonl");
    let trace_out = repo
        .arc(&repo.root)
        .env("GIT_TRACE2_EVENT", &git_trace)
        .args(["stats", "--reviews", "--json"])
        .assert()
        .success()
        .get_output()
        .clone();
    let stats: serde_json::Value = serde_json::from_slice(&trace_out.stdout).unwrap();
    let diff_runs = fs::read_to_string(&git_trace)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|event| event["event"] == "cmd_name" && event["name"] == "diff")
        .count();
    assert_eq!(
        diff_runs, 0,
        "arc stats --reviews must never spawn git diff even for legacy footprintless patchsets"
    );
    assert_eq!(stats["schema"], "arc-stats-reviews/1", "{stats}");
    let raw_json = String::from_utf8_lossy(&trace_out.stdout).to_lowercase();
    assert!(!raw_json.contains("precision"), "{stats}");
    assert!(!raw_json.contains("noise"), "{stats}");
    assert!(!raw_json.contains("quality"), "{stats}");

    // Lexical order on reviewers: antigravity < claude < codex regardless of CR rate.
    let reviewers: Vec<&str> = stats["reviewers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["reviewer"].as_str().unwrap())
        .collect();
    assert_eq!(reviewers, vec![neon, opus, sol], "{stats}");

    // Standalone finding filed by Neon without --on-behalf-of credits Neon, not Sol.
    let neon_row = &stats["reviewers"][0];
    assert_eq!(neon_row["findings"]["inline"], 0, "{neon_row}");
    assert_eq!(neon_row["findings"]["standalone"], 1, "{neon_row}");
    assert_eq!(neon_row["verdicts"]["total"], 0, "{neon_row}");

    // Sol × Neon pair row:
    // - 3 CR verdicts (2 panel CRs on c1 ps-01 + 1 CR on c2 ps-01)
    // - rounds_opened = 2 (1 distinct CR patchset on c1 + 1 on c2; NOT 3!)
    // - findings: 5 inline, 0 standalone, 4 blocking
    // - dispositions: resolved=1, obsolete=1, deferred=1, disputed=1, undisposed=1
    //   recorded_pushback_share = 2/4 (0.5), deferred excluded from numerator
    // - post_first_cr_growth: n=1 (c1: 2->6 => 3.0x, +4 lines), growth_unavailable=1 (c2)
    let sol_neon = stats["pairs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["reviewer"] == sol && row["author"] == neon)
        .unwrap_or_else(|| panic!("missing (sol, neon) row in {stats}"));
    assert_eq!(sol_neon["verdicts"]["total"], 3, "{sol_neon}");
    assert_eq!(sol_neon["verdicts"]["changes_requested"], 3, "{sol_neon}");
    assert_eq!(sol_neon["rounds_opened"], 2, "{sol_neon}");
    assert_eq!(sol_neon["changes_with_cr"], 2, "{sol_neon}");
    assert_eq!(sol_neon["findings"]["inline"], 5, "{sol_neon}");
    assert_eq!(sol_neon["findings"]["standalone"], 0, "{sol_neon}");
    assert_eq!(sol_neon["findings"]["blocking"], 4, "{sol_neon}");
    assert_eq!(sol_neon["dispositions"]["resolved"], 1, "{sol_neon}");
    assert_eq!(sol_neon["dispositions"]["obsolete"], 1, "{sol_neon}");
    assert_eq!(sol_neon["dispositions"]["deferred"], 1, "{sol_neon}");
    assert_eq!(sol_neon["dispositions"]["disputed"], 1, "{sol_neon}");
    assert_eq!(sol_neon["dispositions"]["undisposed"], 1, "{sol_neon}");
    assert_eq!(sol_neon["dispositions"]["still_open"], 2, "{sol_neon}");
    assert_eq!(
        sol_neon["dispositions"]["recorded_pushback_share"]["count"], 2,
        "{sol_neon}"
    );
    assert_eq!(
        sol_neon["dispositions"]["recorded_pushback_share"]["of"], 4,
        "{sol_neon}"
    );
    assert_eq!(sol_neon["post_first_cr_growth"]["n"], 1, "{sol_neon}");
    assert_eq!(
        sol_neon["post_first_cr_growth"]["growth_unavailable"], 1,
        "{sol_neon}"
    );
    assert_eq!(
        sol_neon["post_first_cr_growth"]["median_factor"], 3.0,
        "{sol_neon}"
    );
    assert_eq!(
        sol_neon["post_first_cr_growth"]["median_added_lines"], 4,
        "{sol_neon}"
    );

    // Reviewer subtotal omits pair-level post_first_cr_growth.
    let sol_sub = &stats["reviewers"][2];
    assert!(sol_sub.get("post_first_cr_growth").is_none(), "{sol_sub}");
    assert_eq!(sol_sub["rounds_opened"], 2, "{sol_sub}");

    // Text output renders cleanly and prints the honesty note.
    let text = stdout(repo.arc(&repo.root).args(["stats", "--reviews"]));
    assert!(
        text.contains("Dispositions record compliance and pushback, not finding truth"),
        "{text}"
    );
}

/// Claim: `--since` and `--until` slice `arc stats`, `arc stats --by-model`,
/// and `arc stats --reviews`, echo `window` in JSON, and refuse inverted bounds.
#[test]
fn stats_since_until_windows_filter_changes_by_model_and_reviews() {
    let repo = Repo::new();
    let neon = "antigravity:gemini-4-neon#xhigh";
    let opus = "claude:claude-opus-5-5#high";

    let rewrite_timestamps = |change_id: &str, ts: &str| {
        let dir = repo
            .root
            .join(".git/arc/changes")
            .join(change_id)
            .join("events");
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|e| e == "json") {
                let mut val: serde_json::Value =
                    serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
                val["created_at"] = serde_json::json!(ts);
                fs::write(&path, serde_json::to_string_pretty(&val).unwrap()).unwrap();
            }
        }
    };

    let (c_jan, wt_jan) = begin_with_worktree(&repo, "win-jan", |cmd| {
        cmd.args(["--actor", "lead", "--on-behalf-of", neon]);
    });
    commit_file(&repo, &wt_jan, "jan.txt", "jan\n", "feat: jan");
    repo.arc(&wt_jan)
        .args(["--actor", "lead", "--on-behalf-of", neon, "snapshot"])
        .assert()
        .success();
    repo.arc(&wt_jan)
        .args([
            "--actor",
            "lead",
            "--on-behalf-of",
            opus,
            "review",
            "--verdict",
            "approved",
        ])
        .assert()
        .success();
    rewrite_timestamps(&c_jan, "2026-01-05T12:00:00Z");

    let (c_feb, wt_feb) = begin_with_worktree(&repo, "win-feb", |cmd| {
        cmd.args(["--actor", "lead", "--on-behalf-of", neon]);
    });
    commit_file(&repo, &wt_feb, "feb.txt", "feb\n", "feat: feb");
    repo.arc(&wt_feb)
        .args(["--actor", "lead", "--on-behalf-of", neon, "snapshot"])
        .assert()
        .success();
    repo.arc(&wt_feb)
        .args([
            "--actor",
            "lead",
            "--on-behalf-of",
            opus,
            "review",
            "--verdict",
            "changes-requested",
            "--cause",
            "executor",
        ])
        .assert()
        .success();
    rewrite_timestamps(&c_feb, "2026-02-10T12:00:00Z");

    let s_changes = json_stdout(repo.arc(&repo.root).args([
        "stats",
        "--since",
        "2026-02-01",
        "--until",
        "2026-02-28",
        "--json",
    ]));
    assert_eq!(
        s_changes["changes"].as_array().unwrap().len(),
        1,
        "{s_changes}"
    );
    assert_eq!(s_changes["changes"][0]["change_id"], c_feb, "{s_changes}");
    assert!(s_changes["window"]["since"].is_string(), "{s_changes}");

    let s_model = json_stdout(repo.arc(&repo.root).args([
        "stats",
        "--by-model",
        "--since",
        "2026-02-01",
        "--until",
        "2026-02-28",
        "--json",
    ]));
    assert_eq!(find_row(&s_model, opus)["verdicts"], 1, "{s_model}");
    assert!(s_model["window"]["until"].is_string(), "{s_model}");

    let s_rev = json_stdout(repo.arc(&repo.root).args([
        "stats",
        "--reviews",
        "--since",
        "2026-02-01",
        "--until",
        "2026-02-28",
        "--json",
    ]));
    assert_eq!(s_rev["reviewers"][0]["verdicts"]["total"], 1, "{s_rev}");
    assert_eq!(
        s_rev["reviewers"][0]["verdicts"]["changes_requested"], 1,
        "{s_rev}"
    );
    assert_eq!(s_rev["reviewers"][0]["rounds_opened"], 1, "{s_rev}");
    assert_eq!(
        s_rev["window"]["change_time_basis"], "first-eligible-cr-timestamp",
        "{s_rev}"
    );

    // Inverted window refuses cleanly.
    repo.arc(&repo.root)
        .args([
            "stats",
            "--reviews",
            "--since",
            "2026-03-01",
            "--until",
            "2026-02-01",
        ])
        .assert()
        .failure();
}

#[test]
fn stats_by_model_marks_historical_placeholder_labels_in_text_and_preserves_json() {
    let repo = Repo::new();
    let real_long = "codex:very-long-model-name-0123456789#high";
    let bad_long = "codex:very-long-model-name-0123456789#unknown";
    let long_session_placeholder = "codex:019f0000-0000-7000-8000-000000000002:unknown";
    let recorder_coord = "claude:claude-opus-5-5#high";

    // Change 1: real long coordinate + real contributing recorder.
    let (c1, wt1) = begin_with_worktree(&repo, "real-long-coord", |cmd| {
        cmd.args(["--actor", "lead", "--on-behalf-of", real_long]);
    });
    commit_file(&repo, &wt1, "a.txt", "v1\n", "feat: a");
    repo.arc(&wt1)
        .args(["--actor", "lead", "--on-behalf-of", real_long, "snapshot"])
        .assert()
        .success();
    repo.arc(&wt1)
        .args([
            "--actor",
            "rev",
            "--harness",
            "claude",
            "--model",
            "claude-opus-5-5#high",
            "review",
            "--verdict",
            "approved",
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "--actor",
            "lead",
            "--on-behalf-of",
            real_long,
            "integrate",
            &c1,
        ])
        .assert()
        .success();

    // Change 2: created normally, then rewritten in the ledger to simulate
    // historical delegated placeholder subjects (`codex:unknown`, `bad_long`,
    // `long_session_placeholder`) while the recorder carried its own real model.
    let (c2, wt2) = begin_with_worktree(&repo, "hist-placeholder", |cmd| {
        cmd.args([
            "--actor",
            "lead",
            "--harness",
            "claude",
            "--model",
            "claude-opus-5-5#high",
        ]);
    });
    commit_file(&repo, &wt2, "b.txt", "v1\n", "feat: b");
    repo.arc(&wt2)
        .args([
            "--actor",
            "lead",
            "--harness",
            "claude",
            "--model",
            "claude-opus-5-5#high",
            "snapshot",
        ])
        .assert()
        .success();
    repo.arc(&wt2)
        .args([
            "--actor",
            "lead",
            "--on-behalf-of",
            "placeholder-rev-1",
            "review",
            "--verdict",
            "comment-only",
        ])
        .assert()
        .success();
    repo.arc(&wt2)
        .args([
            "--actor",
            "lead",
            "--on-behalf-of",
            "placeholder-rev-2",
            "review",
            "--verdict",
            "approved",
        ])
        .assert()
        .success();

    let events_dir = repo.root.join(".git/arc/changes").join(&c2).join("events");
    for entry in fs::read_dir(&events_dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let mut ev: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        match ev["event_type"].as_str() {
            Some("change-opened") => {
                ev["on_behalf_of"] = serde_json::json!("codex:unknown");
                ev["model_source"] = serde_json::json!("resolved");
            }
            Some("patchset-added") => {
                ev["on_behalf_of"] = serde_json::json!("codex:unknown");
                ev["model_source"] = serde_json::json!("resolved");
                ev["recorder_model"] = serde_json::json!("claude-opus-5-5#high");
                ev["contributors"] = serde_json::json!(["codex:unknown", "lead"]);
            }
            Some("verdict-recorded") => {
                if ev["on_behalf_of"] == "placeholder-rev-1" {
                    ev["on_behalf_of"] = serde_json::json!(bad_long);
                } else if ev["on_behalf_of"] == "placeholder-rev-2" {
                    ev["on_behalf_of"] = serde_json::json!(long_session_placeholder);
                }
            }
            _ => {}
        }
        fs::write(&path, serde_json::to_vec_pretty(&ev).unwrap()).unwrap();
    }

    // JSON preserves raw `identity`, `identity_kind`, schema, and exact counts.
    let stats = json_stdout(repo.arc(&repo.root).args(["stats", "--by-model", "--json"]));
    assert_eq!(stats["schema"], "arc-stats-by-model/2", "{stats}");

    let hist_row = find_row(&stats, "codex:unknown");
    assert_eq!(hist_row["identity"], "codex:unknown");
    assert_eq!(hist_row["identity_kind"], "label");
    assert_eq!(hist_row["changes"], 1);
    assert_eq!(hist_row["patchsets"], 1);

    let bad_long_row = find_row(&stats, bad_long);
    assert_eq!(bad_long_row["identity_kind"], "label");
    assert_eq!(bad_long_row["verdicts"], 1);

    let long_sess_row = find_row(&stats, long_session_placeholder);
    assert_eq!(long_sess_row["identity_kind"], "label");
    assert_eq!(long_sess_row["verdicts"], 1);

    let real_row = find_row(&stats, real_long);
    assert_eq!(real_row["identity_kind"], "coordinate");
    assert_eq!(real_row["changes"], 1);

    // Recorder row stays cleanly separated with its own coordinate and counts.
    let rec_row = find_row(&stats, recorder_coord);
    assert_eq!(rec_row["identity_kind"], "coordinate");
    assert_eq!(rec_row["patchsets"], 1);
    assert_eq!(rec_row["verdicts"], 1);

    // Text output clearly marks historical placeholders (including truncated ones)
    // while leaving real coordinates unmarked.
    let text = stdout(repo.arc(&repo.root).args(["stats", "--by-model"]));
    assert!(text.contains("codex:unknown (historical label)"), "{text}");
    let mut saw_real_long = false;
    let mut saw_truncated_bad_long = false;
    let mut saw_truncated_session_placeholder = false;
    for line in text.lines() {
        if line.starts_with("codex:very-long-model-name-01234567…") {
            assert!(!line.contains("(historical label)"), "{line}");
            saw_real_long = true;
        }
        if line.starts_with("codex:very-long-… (historical label)") {
            saw_truncated_bad_long = true;
        }
        if line.starts_with("codex:019f0000-0… (historical label)") {
            saw_truncated_session_placeholder = true;
        }
        if line.starts_with(recorder_coord) {
            assert!(!line.contains("(historical label)"), "{line}");
        }
    }
    assert!(
        saw_real_long,
        "missing unmarked real long coordinate row:\n{text}"
    );
    assert!(
        saw_truncated_bad_long,
        "missing marked truncated same-prefix placeholder:\n{text}"
    );
    assert!(
        saw_truncated_session_placeholder,
        "missing marked truncated session placeholder:\n{text}"
    );
}
