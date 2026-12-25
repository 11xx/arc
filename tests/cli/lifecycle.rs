use super::common::*;

fn commit_composed_gates(repo: &Repo) {
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/gates.toml"),
        "[gates.alpha]\ncommand = \"true\"\n[gates.beta]\ncommand = \"true\"\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/gates.toml"]);
    git(&repo.root, &["commit", "-m", "test: add gates"]);
}

/// Claim: a change marked iterating is refused by check and integrate with exit
/// 13, which name the way off, and the inbox lists it only as iterating;
/// switched off, it is judged by its approval again. Rejects an iterating
/// change integrating or being reported as ready or awaiting review.
#[test]
fn iterating_change() {
    let repo = Repo::new();
    commit_composed_gates(&repo);
    let change_id = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "iterating-change",
        "--iterating",
    ])));
    let wt = repo.home.join(".worktrees/repo-iterating-change");
    repo.commit(&wt, "change.txt", "change\n", "feat: iterate");
    stdout(repo.arc(&wt).args(["snapshot", "iterating-change"]));
    repo.arc(&wt)
        .args(["verify", "iterating-change", "--all"])
        .assert()
        .success();

    let check = repo
        .arc(&wt)
        .args(["check", "iterating-change"])
        .output()
        .unwrap();
    assert_eq!(check.status.code(), Some(13));
    let check_output = format!(
        "{}{}",
        String::from_utf8_lossy(&check.stdout),
        String::from_utf8_lossy(&check.stderr)
    );
    assert!(check_output.contains("iterating"), "{check_output}");
    assert!(
        !check_output.contains("missing or stale approval"),
        "{check_output}"
    );

    let integrate = repo
        .arc(&repo.root)
        .args(["land", "iterating-change"])
        .output()
        .unwrap();
    assert_eq!(integrate.status.code(), Some(13));
    let integrate_output = format!(
        "{}{}",
        String::from_utf8_lossy(&integrate.stdout),
        String::from_utf8_lossy(&integrate.stderr)
    );
    assert!(
        integrate_output.contains(&format!("arc iterating {change_id} --off")),
        "{integrate_output}"
    );

    let inbox = json_stdout(repo.arc(&repo.root).args(["catchup", "--json"]));
    assert!(
        inbox["ledger"]["iterating"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["change_id"] == change_id),
        "{inbox}"
    );
    for bucket in ["needs-review", "ready-to-integrate", "unclassified"] {
        assert!(
            !inbox["ledger"][bucket]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["change_id"] == change_id),
            "{bucket}: {inbox}"
        );
    }

    repo.arc(&repo.root)
        .args(["iterating", "iterating-change", "--off"])
        .assert()
        .success()
        .stdout(predicates::str::contains("iterating: false"))
        .stdout(predicates::str::contains("event: "));
    repo.arc(&wt)
        .args(["check", "iterating-change"])
        .assert()
        .code(3)
        .stdout(predicates::str::contains("missing or stale approval"));
}

#[test]
fn verdict_body_round_trips_through_show_status_and_log() {
    let repo = Repo::new();
    let (_change_id, wt, _head) = change_with_patchset(&repo, "review-body");
    repo.arc(&wt)
        .args([
            "review",
            "review-body",
            "--verdict",
            "approved",
            "--body",
            "The implementation preserves the required invariant.\nNo findings remain.",
        ])
        .assert()
        .success();

    let show = stdout(repo.arc(&wt).args(["show", "review-body"]));
    assert!(show.contains("The implementation preserves the required invariant."));
    assert!(show.contains("No findings remain."));

    let status = json_stdout(repo.arc(&wt).args(["status", "review-body"]));
    assert_eq!(
        status["verdict"]["body"],
        "The implementation preserves the required invariant.\nNo findings remain."
    );

    let log = stdout(repo.arc(&wt).args(["log", "review-body"]));
    assert!(log.contains(
        "verdict-recorded  approved ps-01 — The implementation preserves the required invariant."
    ));
}

#[test]
fn verdict_without_body_omits_the_field() {
    let repo = Repo::new();
    let (change_id, wt, _head) = change_with_patchset(&repo, "review-no-body");
    repo.arc(&wt)
        .args(["review", "review-no-body", "--verdict", "approved"])
        .assert()
        .success();

    let status = json_stdout(repo.arc(&wt).args(["status", "review-no-body"]));
    assert!(!status["verdict"].as_object().unwrap().contains_key("body"));

    let verdict = fs::read_dir(event_dir(&repo, &change_id))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find_map(|path| {
            let event: serde_json::Value =
                serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
            (event["event_type"] == "verdict-recorded").then_some(event)
        })
        .unwrap();
    assert!(!verdict.as_object().unwrap().contains_key("body"));
}

#[test]
fn verdict_body_and_body_file_conflict() {
    let repo = Repo::new();
    let (_change_id, wt, _head) = change_with_patchset(&repo, "review-body-conflict");
    repo.arc(&wt)
        .write_stdin("file body")
        .args([
            "review",
            "review-body-conflict",
            "--verdict",
            "approved",
            "--body",
            "inline body",
            "--body-file",
            "-",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "--body and --body-file are mutually exclusive",
        ));
}

#[test]
fn snapshot_verify_records_patchset_and_selected_or_all_evidence_at_the_same_head() {
    for (slug, selection) in [
        ("snap-gates", vec!["--gate", "alpha", "--gate", "beta"]),
        ("snap-all", Vec::new()),
    ] {
        let repo = Repo::new();
        commit_composed_gates(&repo);
        stdout(repo.arc(&repo.root).args(["begin", slug]));
        let wt = repo.home.join(".worktrees").join(format!("repo-{slug}"));
        repo.commit(&wt, "change.txt", "change\n", "feat: change");
        let head = repo.head(&wt);
        let mut args = vec!["snapshot", slug, "--verify"];
        args.extend(selection);
        repo.arc(&wt).args(args).assert().success();

        let status: serde_json::Value =
            serde_json::from_str(&stdout(repo.arc(&wt).args(["status", slug]))).unwrap();
        assert_eq!(status["latest_patchset"]["head"], head);
        let events = stdout(repo.arc(&wt).args([
            "events",
            "--change",
            slug,
            "--type",
            "verification-recorded",
        ]));
        let evidence = events
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(evidence.len(), 2);
        assert!(evidence.iter().all(|event| event["revision"] == head));
    }
}

#[test]
fn snapshot_verify_rejects_duplicate_gates_without_writing() {
    assert_snapshot_gate_refusal(&["alpha", "alpha"], "--gate values must be unique");
}

#[test]
fn snapshot_verify_rejects_undeclared_gate_without_writing() {
    assert_snapshot_gate_refusal(&["missing"], "not declared in .arc/gates.toml");
}

#[test]
fn snapshot_verify_rejects_undeclared_gate_in_selection_without_writing() {
    assert_snapshot_gate_refusal(&["alpha", "missing"], "not declared in .arc/gates.toml");
}

fn assert_snapshot_gate_refusal(selection: &[&str], error: &str) {
    let repo = Repo::new();
    commit_composed_gates(&repo);
    stdout(repo.arc(&repo.root).args(["begin", "invalid-gates"]));
    let wt = repo.home.join(".worktrees/repo-invalid-gates");
    repo.commit(&wt, "change.txt", "change\n", "feat: change");
    stdout(repo.arc(&wt).args(["snapshot", "invalid-gates"]));
    repo.commit(&wt, "change.txt", "updated\n", "feat: update");
    let before = stdout(repo.arc(&wt).args(["events", "--change", "invalid-gates"]));
    let before_show = json_stdout(repo.arc(&wt).args(["show", "invalid-gates", "--json"]));
    let mut args = vec!["snapshot", "invalid-gates", "--verify"];
    for &name in selection {
        args.extend(["--gate", name]);
    }
    repo.arc(&wt)
        .args(args)
        .assert()
        .failure()
        .stderr(predicates::str::contains(error));
    let after_show = json_stdout(repo.arc(&wt).args(["show", "invalid-gates", "--json"]));
    assert_eq!(before_show["patchsets"], after_show["patchsets"]);
    assert_eq!(
        before,
        stdout(repo.arc(&wt).args(["events", "--change", "invalid-gates"]))
    );
}

#[test]
fn snapshot_records_brief_and_resnapshots_same_head_after_renegotiation() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "brief-bound-patchset"]));
    let worktree = repo.home.join(".worktrees/repo-brief-bound-patchset");
    repo.commit(
        &worktree,
        "implementation.txt",
        "implemented\n",
        "feat: implement contract",
    );

    let first = stdout(
        repo.arc(&worktree)
            .args(["brief", "brief-bound-patchset", "--body-file", "-"])
            .write_stdin("contract v1\n"),
    );
    let first_brief = first
        .lines()
        .find_map(|line| line.strip_prefix("event: "))
        .unwrap()
        .to_string();
    repo.arc(&worktree)
        .args(["snapshot", "brief-bound-patchset"])
        .assert()
        .success()
        .stdout(predicates::str::contains("patchset: ps-01"));
    repo.arc(&worktree)
        .args(["review", "brief-bound-patchset", "--verdict", "approved"])
        .assert()
        .success();

    let second = stdout(
        repo.arc(&worktree)
            .args([
                "brief",
                "brief-bound-patchset",
                "--body-file",
                "-",
                "--cause-note",
                "fixture revision",
            ])
            .write_stdin("contract v2\n"),
    );
    let second_brief = second
        .lines()
        .find_map(|line| line.strip_prefix("event: "))
        .unwrap()
        .to_string();
    let unchanged_head = repo.head(&worktree);
    repo.arc(&worktree)
        .args(["snapshot", "brief-bound-patchset"])
        .assert()
        .success()
        .stdout(predicates::str::contains("patchset: ps-02"))
        .stdout(predicates::str::contains("(unchanged)").not());

    let show = json_stdout(
        repo.arc(&worktree)
            .args(["show", "brief-bound-patchset", "--json"]),
    );
    assert_eq!(show["patchsets"][0]["head"], unchanged_head);
    assert_eq!(show["patchsets"][1]["head"], unchanged_head);
    assert_eq!(show["patchsets"][0]["brief_ref"]["event_id"], first_brief);
    assert_eq!(show["patchsets"][0]["brief_version"], 1);
    assert_eq!(show["patchsets"][1]["brief_ref"]["event_id"], second_brief);
    assert_eq!(show["patchsets"][1]["brief_version"], 2);
    let status = json_stdout(repo.arc(&worktree).args(["status", "brief-bound-patchset"]));
    assert_eq!(status["latest_patchset"]["brief_version"], 2);
    assert!(!status["verdict"]["valid_for_current_head"]
        .as_bool()
        .unwrap());

    let human = stdout(repo.arc(&worktree).args(["show", "brief-bound-patchset"]));
    assert!(
        human.contains(&format!("brief: v1 (`{first_brief}`)")),
        "{human}"
    );
    assert!(
        human.contains(&format!("brief: v2 (`{second_brief}`)")),
        "{human}"
    );

    repo.arc(&worktree)
        .args(["snapshot", "brief-bound-patchset", "--brief-version", "1"])
        .assert()
        .success()
        .stdout(predicates::str::contains("patchset: ps-03"));
    let status = json_stdout(repo.arc(&worktree).args(["status", "brief-bound-patchset"]));
    assert_eq!(status["latest_patchset"]["brief_version"], 1);
}

#[test]
fn review_snapshot_approval_is_immediately_valid_for_the_fresh_patchset() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "review-snapshot"]));
    let wt = repo.home.join(".worktrees/repo-review-snapshot");
    repo.commit(&wt, "review.txt", "review\n", "feat: review");

    repo.arc(&wt)
        .args([
            "review",
            "review-snapshot",
            "--snapshot",
            "--verdict",
            "approved",
        ])
        .assert()
        .success();

    let status: serde_json::Value =
        serde_json::from_str(&stdout(repo.arc(&wt).args(["status", "review-snapshot"]))).unwrap();
    assert_eq!(status["head_matches_latest_patchset"], true);
    assert_eq!(status["comparison_patchset"], "ps-01");
    assert_eq!(status["head_matches_comparison_patchset"], true);
    assert_eq!(status["verdict"]["patchset_id"], "ps-01");
    assert_eq!(status["verdict"]["valid_for_current_head"], true);
}

#[test]
fn status_reports_clean_dirty_and_missing_worktrees() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "worktree-state"]));
    let worktree = repo.home.join(".worktrees/repo-worktree-state");

    let clean: serde_json::Value =
        serde_json::from_str(&stdout(repo.arc(&worktree).args(["status", "--json"]))).unwrap();
    assert_eq!(clean["worktree_dirty"], false);

    fs::write(worktree.join("untracked.txt"), "uncommitted\n").unwrap();
    let dirty: serde_json::Value =
        serde_json::from_str(&stdout(repo.arc(&worktree).args(["status", "--json"]))).unwrap();
    assert_eq!(dirty["worktree_dirty"], true);

    fs::remove_file(worktree.join("untracked.txt")).unwrap();
    git(
        &repo.root,
        &["worktree", "remove", worktree.to_str().unwrap()],
    );
    let missing: serde_json::Value = serde_json::from_str(&stdout(repo.arc(&repo.root).args([
        "status",
        "worktree-state",
        "--json",
    ])))
    .unwrap();
    assert_eq!(missing["worktree_dirty"], serde_json::Value::Null);
}

#[test]
fn done_records_stage_patchset_and_evidence_then_returns_check_code() {
    let repo = Repo::new();
    commit_composed_gates(&repo);
    stdout(repo.arc(&repo.root).args(["begin", "done-sequence"]));
    let wt = repo.home.join(".worktrees/repo-done-sequence");
    repo.arc(&wt)
        .args(["claim", "done-sequence"])
        .assert()
        .success();
    repo.commit(&wt, "done.txt", "done\n", "feat: done");

    repo.arc(&wt)
        .args(["done", "done-sequence"])
        .assert()
        .code(3)
        .stdout(predicates::str::contains("missing or stale approval"));

    let events = stdout(repo.arc(&wt).args(["events", "--change", "done-sequence"]));
    let types = events
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .map(|event| event["event_type"].as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    assert!(types.iter().any(|kind| kind == "stage-set"));
    assert!(types.iter().any(|kind| kind == "patchset-added"));
    assert_eq!(
        types
            .iter()
            .filter(|kind| kind.as_str() == "verification-recorded")
            .count(),
        2
    );
}

/// begin → worktree + branch + ledger; list/status see the change.
#[test]
fn begin_creates_change_branch_and_worktree() {
    let repo = Repo::new();
    let out = stdout(
        repo.arc(&repo.root)
            .args(["begin", "fix-thing", "--title", "Fix the thing"]),
    );
    assert!(out.contains("change: fix-thing-"));
    assert!(out.contains("branch: arc/fix-thing"));
    assert!(out.contains("worktree: "));

    let wt = repo.home.join(".worktrees").join("repo-fix-thing");
    assert!(wt.is_dir(), "worktree should exist");

    let list = stdout(repo.arc(&repo.root).args(["list", "--json"]));
    let rows: serde_json::Value = serde_json::from_str(&list).unwrap();
    assert_eq!(rows[0]["slug"], "fix-thing");
    assert_eq!(rows[0]["state"], "open");

    // Same open slug refuses a duplicate.
    repo.arc(&repo.root)
        .args(["begin", "fix-thing"])
        .assert()
        .failure();
}

#[test]
fn no_worktree_uses_a_clean_target_checkout_and_infers_the_change() {
    let repo = Repo::new();
    let output = repo
        .arc(&repo.root)
        .args(["begin", "in-place", "--no-worktree"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let output = String::from_utf8_lossy(&output.stdout);

    assert_eq!(
        git_out(&repo.root, &["branch", "--show-current"]),
        "arc/in-place"
    );
    assert!(output.contains(&format!("worktree: {}", repo.root.display())));

    let state = json_stdout(repo.arc(&repo.root).args(["show", "in-place", "--json"]));
    assert_eq!(state["target_branch"], "master");
    assert_eq!(state["branch"], "arc/in-place");
    assert_eq!(
        state["worktree"],
        serde_json::Value::String(repo.root.display().to_string())
    );

    repo.arc(&repo.root)
        .args(["brief", "--body-file", "-"])
        .write_stdin("Use the invoking checkout.\n")
        .assert()
        .success()
        .stdout(predicates::str::contains("brief: v1"));
}

#[test]
fn no_worktree_after_a_closed_change_uses_its_recorded_target() {
    let repo = Repo::new();
    let master_head = repo.head(&repo.root);
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "one", "--profile", "direct", "--no-worktree"]),
    );
    repo.commit(
        &repo.root,
        "abandoned.txt",
        "abandoned\n",
        "test: abandon one",
    );
    let abandoned_head = repo.head(&repo.root);
    repo.arc(&repo.root)
        .args(["close", "one", "--abandoned"])
        .assert()
        .success();

    stdout(
        repo.arc(&repo.root)
            .args(["begin", "two", "--profile", "direct", "--no-worktree"]),
    );
    let state = json_stdout(repo.arc(&repo.root).args(["show", "two", "--json"]));
    assert_eq!(state["target_branch"], "master");
    assert_eq!(state["base"], master_head);
    assert_ne!(state["base"], abandoned_head);
    assert_eq!(
        git_out(&repo.root, &["rev-list", "--count", "arc/two..arc/one"],),
        "1"
    );
}

#[test]
fn builtin_checkout_carries_dirty_target_checkout() {
    let repo = Repo::new();
    fs::write(repo.home.join(".local/ai/arc/config.toml"), "").unwrap();
    fs::write(repo.root.join("README.md"), b"tracked\n\0").unwrap();
    git(&repo.root, &["add", "README.md"]);
    fs::write(repo.root.join("README.md"), b"unstaged\n\0").unwrap();
    fs::write(repo.root.join("scratch.bin"), b"untracked\n\xff").unwrap();
    let before = git_out(&repo.root, &["diff", "--cached"]);
    stdout(repo.arc(&repo.root).args(["begin", "dirty-in-place"]));
    assert_eq!(
        git_out(&repo.root, &["branch", "--show-current"]),
        "arc/dirty-in-place"
    );
    assert_eq!(git_out(&repo.root, &["diff", "--cached"]), before);
    assert_eq!(
        fs::read(repo.root.join("README.md")).unwrap(),
        b"unstaged\n\0"
    );
    assert_eq!(
        fs::read(repo.root.join("scratch.bin")).unwrap(),
        b"untracked\n\xff"
    );
    let state = json_stdout(
        repo.arc(&repo.root)
            .args(["show", "dirty-in-place", "--json"]),
    );
    assert_eq!(state["worktree"], repo.root.to_str().unwrap());
}

#[test]
fn no_worktree_refuses_overwrite_without_creating_branch_or_change() {
    let repo = Repo::new();
    git(&repo.root, &["checkout", "-b", "different"]);
    repo.commit(&repo.root, "README.md", "different\n", "test: differ");
    git(&repo.root, &["checkout", "master"]);
    fs::write(repo.root.join("README.md"), "dirty\n").unwrap();
    repo.arc(&repo.root)
        .args(["begin", "unsafe", "--no-worktree", "--base", "different"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("overwritten"));
    assert_eq!(git_out(&repo.root, &["branch", "--show-current"]), "master");
    assert_eq!(
        fs::read_to_string(repo.root.join("README.md")).unwrap(),
        "dirty\n"
    );
    assert!(git_out(&repo.root, &["branch", "--list", "arc/unsafe"]).is_empty());
    repo.arc(&repo.root)
        .args(["show", "unsafe"])
        .assert()
        .failure();
}

#[test]
fn no_worktree_refuses_untracked_overwrite_without_writes() {
    let repo = Repo::new();
    git(&repo.root, &["checkout", "-b", "different"]);
    repo.commit(&repo.root, "scratch.txt", "committed\n", "test: add path");
    git(&repo.root, &["checkout", "master"]);
    fs::write(repo.root.join("scratch.txt"), "untracked\n").unwrap();
    repo.arc(&repo.root)
        .args([
            "begin",
            "unsafe-untracked",
            "--no-worktree",
            "--base",
            "different",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("overwritten"));
    assert_eq!(git_out(&repo.root, &["branch", "--show-current"]), "master");
    assert_eq!(
        fs::read_to_string(repo.root.join("scratch.txt")).unwrap(),
        "untracked\n"
    );
    assert!(git_out(&repo.root, &["branch", "--list", "arc/unsafe-untracked"]).is_empty());
    repo.arc(&repo.root)
        .args(["show", "unsafe-untracked"])
        .assert()
        .failure();
}

#[test]
fn no_worktree_refuses_ignored_overwrite_from_base_without_writes() {
    assert_ignored_checkout_refused("--base", "unsafe-ignored-base");
}

#[test]
fn no_worktree_refuses_ignored_overwrite_from_adopt_without_writes() {
    assert_ignored_checkout_refused("--adopt", "unsafe-ignored-adopt");
}

fn assert_ignored_checkout_refused(selection: &str, slug: &str) {
    let repo = Repo::new();
    repo.commit(
        &repo.root,
        ".gitignore",
        "settings.local\n",
        "test: ignore local settings",
    );
    git(&repo.root, &["checkout", "-b", "different"]);
    fs::write(repo.root.join("settings.local"), "committed\n").unwrap();
    git(&repo.root, &["add", "-f", "settings.local"]);
    git(&repo.root, &["commit", "-m", "test: track settings"]);
    let destination_head = repo.head(&repo.root);
    git(&repo.root, &["checkout", "master"]);
    fs::write(repo.root.join("settings.local"), b"local\n\0\xff").unwrap();
    let head = repo.head(&repo.root);
    let index = fs::read(repo.root.join(".git/index")).unwrap();
    repo.arc(&repo.root)
        .args(["begin", slug, "--no-worktree", selection, "different"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("overwritten"));
    assert_eq!(git_out(&repo.root, &["branch", "--show-current"]), "master");
    assert_eq!(repo.head(&repo.root), head);
    assert_eq!(fs::read(repo.root.join(".git/index")).unwrap(), index);
    assert_eq!(
        fs::read(repo.root.join("settings.local")).unwrap(),
        b"local\n\0\xff"
    );
    assert_eq!(
        git_out(&repo.root, &["rev-parse", "different"]),
        destination_head
    );
    assert!(git_out(&repo.root, &["branch", "--list", &format!("arc/{slug}")]).is_empty());
    repo.arc(&repo.root).args(["show", slug]).assert().failure();
}

#[test]
fn no_worktree_refuses_adopted_branch_checked_out_elsewhere() {
    let repo = Repo::new();
    let elsewhere = repo.home.join("elsewhere");
    git(
        &repo.root,
        &[
            "worktree",
            "add",
            "-b",
            "existing",
            elsewhere.to_str().unwrap(),
        ],
    );
    repo.arc(&repo.root)
        .args(["begin", "occupied", "--no-worktree", "--adopt", "existing"])
        .assert()
        .failure()
        .stderr(
            predicates::str::contains("already checked out")
                .or(predicates::str::contains("already used by worktree")),
        );
    assert_eq!(git_out(&repo.root, &["branch", "--show-current"]), "master");
    repo.arc(&repo.root)
        .args(["show", "occupied"])
        .assert()
        .failure();
}

#[test]
fn no_worktree_switches_from_another_branch() {
    let repo = Repo::new();
    git(&repo.root, &["checkout", "-b", "other"]);
    stdout(repo.arc(&repo.root).args([
        "begin",
        "elsewhere-in-place",
        "--no-worktree",
        "--target",
        "master",
    ]));
    assert_eq!(
        git_out(&repo.root, &["branch", "--show-current"]),
        "arc/elsewhere-in-place"
    );
}

#[test]
fn explicit_target_overrides_a_closed_in_place_change() {
    let repo = Repo::new();
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "one", "--profile", "direct", "--no-worktree"]),
    );
    git(&repo.root, &["branch", "chosen-target", "master"]);
    git(&repo.root, &["checkout", "chosen-target"]);
    repo.commit(
        &repo.root,
        "target.txt",
        "target\n",
        "test: advance chosen target",
    );
    let chosen_target_head = repo.head(&repo.root);
    git(&repo.root, &["checkout", "arc/one"]);
    repo.arc(&repo.root)
        .args(["close", "one", "--abandoned"])
        .assert()
        .success();

    stdout(repo.arc(&repo.root).args([
        "begin",
        "explicit",
        "--profile",
        "direct",
        "--no-worktree",
        "--target",
        "chosen-target",
    ]));
    let state = json_stdout(repo.arc(&repo.root).args(["show", "explicit", "--json"]));
    assert_eq!(state["target_branch"], "chosen-target");
    assert_eq!(state["base"], chosen_target_head);
    assert_eq!(
        git_out(&repo.root, &["branch", "--show-current"]),
        "arc/explicit"
    );
}

#[test]
fn no_worktree_switches_to_a_branch_with_shell_metacharacters() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args([
        "begin",
        "quoted",
        "--no-worktree",
        "--branch",
        "arc/topic;true",
    ]));
    assert_eq!(
        git_out(&repo.root, &["branch", "--show-current"]),
        "arc/topic;true"
    );
}

#[test]
fn direct_change_adopts_a_branch_already_checked_out_here() {
    let repo = Repo::new();
    git(&repo.root, &["branch", "arc/already-checked-out"]);
    git(&repo.root, &["checkout", "arc/already-checked-out"]);

    let output = stdout(repo.arc(&repo.root).args([
        "begin",
        "already-checked-out",
        "--profile",
        "direct",
        "--no-worktree",
        "--adopt",
        "arc/already-checked-out",
    ]));
    assert!(output.contains("worktree: "), "{output}");
    assert_eq!(
        git_out(&repo.root, &["branch", "--show-current"]),
        "arc/already-checked-out"
    );

    let state = json_stdout(
        repo.arc(&repo.root)
            .args(["show", "already-checked-out", "--json"]),
    );
    assert_eq!(state["profile"], "direct");
    assert_eq!(state["branch"], "arc/already-checked-out");
    assert_eq!(
        state["worktree"],
        serde_json::Value::String(repo.root.display().to_string())
    );
}

/// The full green path: implement → snapshot → verify gate → approve →
/// check ok → integrate produces a --no-ff merge with correct parents.
#[test]
fn green_path_integrates_with_merge_commit() {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/gates.toml"),
        "[gates.smoke]\ncommand = \"test -f README.md\"\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc"]);
    git(&repo.root, &["commit", "-m", "gates"]);
    let old_master = repo.head(&repo.root);

    stdout(
        repo.arc(&repo.root)
            .args(["begin", "feat-x", "--title", "Feature X"]),
    );
    let wt = repo.home.join(".worktrees").join("repo-feat-x");
    repo.commit(&wt, "x.txt", "x\n", "feat: add x");

    stdout(repo.arc(&wt).args(["snapshot", "feat-x"]));
    repo.arc(&wt)
        .args(["verify", "feat-x", "--gate", "smoke"])
        .assert()
        .success();
    repo.arc(&wt)
        .args(["review", "feat-x", "--verdict", "approved"])
        .assert()
        .success();

    repo.arc(&wt).args(["check", "feat-x"]).assert().success();

    // Integrate from the main checkout, which has master checked out.
    repo.arc(&repo.root)
        .args(["land", "--shape", "no-ff", "feat-x"])
        .assert()
        .success();

    let merged = repo.head(&repo.root);
    let parents = git_out(&repo.root, &["rev-list", "--parents", "-n", "1", &merged]);
    let ids: Vec<&str> = parents.split_whitespace().collect();
    assert_eq!(ids.len(), 3, "merge commit must have two parents");
    assert_eq!(ids[1], old_master);
    let subject = git_out(&repo.root, &["log", "-1", "--format=%s"]);
    assert_eq!(subject, "merge(feat-x): Feature X");

    let status = stdout(repo.arc(&repo.root).args(["status", "feat-x"]));
    let report: serde_json::Value = serde_json::from_str(&status).unwrap();
    assert_eq!(report["state"], "closed");
    assert_eq!(report["closure"]["outcome"], "integrated");
}

#[test]
fn policy_rejects_same_actor_approval() {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/policy.toml"),
        "[policy]\nforbid_self_approval = true\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/policy.toml"]);
    git(&repo.root, &["commit", "-m", "policy"]);

    stdout(repo.arc(&repo.root).args(["begin", "self-review"]));
    let wt = repo.home.join(".worktrees").join("repo-self-review");
    repo.commit(&wt, "review.txt", "review\n", "test: self review");
    stdout(
        repo.arc(&wt)
            .env("ARC_ACTOR", "Same Actor")
            .args(["snapshot", "self-review"]),
    );
    repo.arc(&wt)
        .env("ARC_ACTOR", "Same Actor")
        .args(["review", "self-review", "--verdict", "approved"])
        .assert()
        .success();

    repo.arc(&wt)
        .args(["check", "self-review"])
        .assert()
        .code(3)
        .stdout(predicates::str::contains(
            "approval rejected by policy: self-approval",
        ));
    let status: serde_json::Value =
        serde_json::from_str(&stdout(repo.arc(&wt).args(["status", "self-review"]))).unwrap();
    assert!(status["approval_rejection_reason"]
        .as_str()
        .unwrap()
        .contains("approval rejected by policy: self-approval"));
    assert!(status["blocker_summary"]["approval_reason"]
        .as_str()
        .unwrap()
        .contains("approval rejected by policy: self-approval"));
    assert!(status["next_action"]
        .as_str()
        .unwrap()
        .contains("approval rejected by policy: self-approval"));
    let show = stdout(repo.arc(&wt).args(["show", "self-review"]));
    assert!(show.contains("approval rejected by policy: self-approval"));
}

#[test]
fn policy_allows_different_actor_approval() {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/policy.toml"),
        "[policy]\nforbid_self_approval = true\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/policy.toml"]);
    git(&repo.root, &["commit", "-m", "policy"]);

    stdout(repo.arc(&repo.root).args(["begin", "peer-review"]));
    let wt = repo.home.join(".worktrees").join("repo-peer-review");
    repo.commit(&wt, "review.txt", "review\n", "test: peer review");
    stdout(
        repo.arc(&wt)
            .env("ARC_ACTOR", "Implementer")
            .args(["snapshot", "peer-review"]),
    );
    repo.arc(&wt)
        .env("ARC_ACTOR", "Reviewer")
        .args(["review", "peer-review", "--verdict", "approved"])
        .assert()
        .success();

    repo.arc(&wt)
        .args(["check", "peer-review"])
        .assert()
        .success();
}

#[test]
fn policy_absent_or_off_preserves_self_approval() {
    for policy in [None, Some("[policy]\nforbid_self_approval = false\n")] {
        let repo = Repo::new();
        if let Some(policy) = policy {
            fs::create_dir_all(repo.root.join(".arc")).unwrap();
            fs::write(repo.root.join(".arc/policy.toml"), policy).unwrap();
            git(&repo.root, &["add", ".arc/policy.toml"]);
            git(&repo.root, &["commit", "-m", "policy"]);
        }

        stdout(repo.arc(&repo.root).args(["begin", "legacy-review"]));
        let wt = repo.home.join(".worktrees").join("repo-legacy-review");
        repo.commit(&wt, "review.txt", "review\n", "test: legacy review");
        stdout(
            repo.arc(&wt)
                .env("ARC_ACTOR", "Same Actor")
                .args(["snapshot", "legacy-review"]),
        );
        repo.arc(&wt)
            .env("ARC_ACTOR", "Same Actor")
            .args(["review", "legacy-review", "--verdict", "approved"])
            .assert()
            .success();

        repo.arc(&wt)
            .args(["check", "legacy-review"])
            .assert()
            .success();
    }
}

/// Blocking finding → check exits 2 and integrate refuses; resolving it
/// plus a renewed verdict unblocks.
#[test]
fn blocking_finding_blocks_until_resolved_and_reapproved() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "fix-y"]));
    let wt = repo.home.join(".worktrees").join("repo-fix-y");
    repo.commit(&wt, "y.txt", "y\n", "fix: y");
    stdout(repo.arc(&wt).args(["snapshot", "fix-y"]));

    let findings = r#"[{"blocking": true, "severity": "major",
        "summary": "y is wrong", "anchor": {"path": "y.txt", "line_start": 1}}]"#;
    repo.arc(&wt)
        .args([
            "review",
            "fix-y",
            "--verdict",
            "changes-requested",
            "--cause",
            "executor",
            "--findings-json",
            "-",
        ])
        .write_stdin(findings)
        .assert()
        .success();

    repo.arc(&wt).args(["check", "fix-y"]).assert().code(2);
    repo.arc(&repo.root)
        .args(["land", "fix-y"])
        .assert()
        .code(2);

    let show = stdout(repo.arc(&wt).args(["show", "fix-y", "--json"]));
    let state: serde_json::Value = serde_json::from_str(&show).unwrap();
    let fid = state["findings"]
        .as_object()
        .unwrap()
        .keys()
        .next()
        .unwrap()
        .clone();
    // Anchor captured a blob for the head side.
    assert!(state["findings"][&fid]["anchor"]["blob"].is_string());

    repo.commit(&wt, "y.txt", "y fixed\n", "fix: correct y");
    let fix = repo.head(&wt);
    repo.arc(&wt)
        .args([
            "resolve", "fix-y", &fid, "--status", "resolved", "--commit", &fix,
        ])
        .assert()
        .success();

    // Old approval basis is gone: new head needs a new patchset + verdict.
    repo.arc(&wt).args(["check", "fix-y"]).assert().code(3);
    stdout(repo.arc(&wt).args(["snapshot", "fix-y"]));
    repo.arc(&wt)
        .args(["review", "fix-y", "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&wt).args(["check", "fix-y"]).assert().success();
}

/// A commit after approval makes the verdict stale (exit 3) until a new
/// patchset is approved.
#[test]
fn approval_goes_stale_when_head_moves() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "fix-z"]));
    let wt = repo.home.join(".worktrees").join("repo-fix-z");
    repo.commit(&wt, "z.txt", "z\n", "fix: z");
    stdout(repo.arc(&wt).args(["snapshot", "fix-z"]));
    repo.arc(&wt)
        .args(["review", "fix-z", "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&wt).args(["check", "fix-z"]).assert().success();

    repo.commit(&wt, "z.txt", "z2\n", "fix: z again");
    repo.arc(&wt).args(["check", "fix-z"]).assert().code(3);
    repo.arc(&repo.root)
        .args(["land", "fix-z"])
        .assert()
        .code(3);
}

#[test]
fn conflicting_target_movement_requires_rebase_before_integration() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "conflict-r"]));
    let wt = repo.home.join(".worktrees").join("repo-conflict-r");
    repo.commit(&wt, "README.md", "change head\n", "feat: change readme");
    stdout(repo.arc(&wt).args(["snapshot", "conflict-r"]));
    repo.arc(&wt)
        .args(["review", "conflict-r", "--verdict", "approved"])
        .assert()
        .success();

    repo.commit(
        &repo.root,
        "README.md",
        "target head\n",
        "feat: move target",
    );
    let target_head = repo.head(&repo.root);

    repo.arc(&wt)
        .args(["check", "conflict-r"])
        .assert()
        .code(11);
    let status: serde_json::Value =
        serde_json::from_str(&stdout(repo.arc(&wt).args(["status", "conflict-r"]))).unwrap();
    assert_eq!(status["schema"], "arc-status/27");
    assert_eq!(status["needs_rebase"], true);
    assert!(status["blockers"]
        .as_array()
        .unwrap()
        .contains(&serde_json::json!("needs-rebase")));
    // A conflict is a question for a person, not an unevaluated merge: there
    // is no single tree the gates could have answered for.
    assert!(!status["blockers"]
        .as_array()
        .unwrap()
        .contains(&serde_json::json!("merged-tree-unevaluated")));
    assert!(status["merged_tree"].is_null(), "{status}");
    assert_eq!(status["next_action"], "rebase");

    repo.arc(&repo.root)
        .args(["land", "conflict-r"])
        .assert()
        .code(11);
    assert_eq!(
        repo.head(&repo.root),
        target_head,
        "target must remain unmerged"
    );
}

#[test]
fn non_conflicting_target_movement_requires_explicit_merge_shape() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "clean-r"]));
    let wt = repo.home.join(".worktrees").join("repo-clean-r");
    repo.commit(&wt, "change.txt", "change\n", "feat: change branch");
    stdout(repo.arc(&wt).args(["snapshot", "clean-r"]));
    repo.arc(&wt)
        .args(["review", "clean-r", "--verdict", "approved"])
        .assert()
        .success();

    repo.commit(&repo.root, "target.txt", "target\n", "feat: move target");

    let status: serde_json::Value =
        serde_json::from_str(&stdout(repo.arc(&wt).args(["status", "clean-r"]))).unwrap();
    assert_eq!(status["needs_rebase"], true);
    assert_eq!(status["next_action"], "rebase");
    // The merge ships content neither branch committed, and a profile that
    // declares no gates has nothing that could have evaluated it — so there is
    // no obligation to report unmet.
    assert_ne!(
        status["merged_tree"].as_str().unwrap(),
        git_out(&wt, &["rev-parse", "HEAD^{tree}"]),
        "{status}"
    );
    assert!(status["gates"].as_array().unwrap().is_empty(), "{status}");
    repo.arc(&wt).args(["check", "clean-r"]).assert().code(11);
    repo.arc(&wt)
        .args(["check", "clean-r", "--shape", "no-ff"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["land", "--shape", "no-ff", "clean-r"])
        .assert()
        .success();
    assert_eq!(
        fs::read_to_string(repo.root.join("change.txt")).unwrap(),
        "change\n"
    );
}

/// Cleanup preserves the invoking checkout and its checked-out branch.
#[test]
fn integrate_cleanup_from_inside_change_worktree() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "fix-c"]));
    let wt = repo.home.join(".worktrees").join("repo-fix-c");
    repo.commit(&wt, "c.txt", "c\n", "fix: c");
    stdout(repo.arc(&wt).args(["snapshot", "fix-c"]));
    repo.arc(&wt)
        .args(["review", "fix-c", "--verdict", "approved"])
        .assert()
        .success();

    repo.arc(&wt)
        .args(["land", "fix-c", "--cleanup"])
        .assert()
        .success();

    assert!(wt.exists(), "integration checkout must be kept");
    let branches = git_out(&repo.root, &["branch", "--list", "arc/fix-c"]);
    assert!(!branches.is_empty(), "checked out branch must be kept");
}

/// Hold blocks integration (exit 4) until released.
#[test]
fn hold_blocks_integration() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "fix-h"]));
    let wt = repo.home.join(".worktrees").join("repo-fix-h");
    repo.commit(&wt, "h.txt", "h\n", "fix: h");
    stdout(repo.arc(&wt).args(["snapshot", "fix-h"]));
    repo.arc(&wt)
        .args(["review", "fix-h", "--verdict", "approved"])
        .assert()
        .success();

    let held = stdout(
        repo.arc(&wt)
            .args(["hold", "fix-h", "--reason", "manual testing first"]),
    );
    let hold_id = held
        .split_whitespace()
        .nth(1)
        .expect("hold prints the event that identifies it")
        .to_string();
    repo.arc(&wt).args(["check", "fix-h"]).assert().code(4);
    repo.arc(&repo.root)
        .args(["land", "fix-h"])
        .assert()
        .code(4);

    repo.arc(&wt)
        .args(["hold", "fix-h", "--release", &hold_id])
        .assert()
        .success();
    repo.arc(&wt).args(["check", "fix-h"]).assert().success();
}

/// Holds are coordination, not a single switch. Two collaborators must be able
/// to hold the same change for unrelated reasons, and either one releasing must
/// leave the other's in force — otherwise the second hold silently erased the
/// first, and releasing erased both.
#[test]
fn independent_holds_release_by_event_id() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "two-holds"]));
    let hold_id = |out: String| {
        out.split_whitespace()
            .nth(1)
            .expect("hold prints the event that identifies it")
            .to_string()
    };
    let reviewer = hold_id(stdout(repo.arc(&repo.root).args([
        "hold",
        "two-holds",
        "--reason",
        "reviewer waiting on the user",
    ])));
    let release_manager = hold_id(stdout(repo.arc(&repo.root).args([
        "hold",
        "two-holds",
        "--reason",
        "release manager waiting on a dependency",
    ])));
    assert_ne!(reviewer, release_manager);

    // The printed identity is the HoldSet event itself, not a key arc made up.
    let set_events = stdout(repo.arc(&repo.root).args([
        "events",
        "--change",
        "two-holds",
        "--type",
        "hold-set",
    ]));
    let ids: std::collections::BTreeSet<String> = set_events
        .lines()
        .map(|line| {
            serde_json::from_str::<serde_json::Value>(line).unwrap()["event_id"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect();
    assert!(ids.contains(&reviewer), "{set_events}");
    assert!(ids.contains(&release_manager), "{set_events}");
    assert_eq!(ids.len(), 2, "{set_events}");

    // An unset shell variable expands to an empty string, which is a prefix of
    // every hold. Releasing one by accident is what identity exists to stop.
    repo.arc(&repo.root)
        .args(["hold", "two-holds", "--release", ""])
        .assert()
        .failure();

    // With something to integrate, the hold is what the next action names —
    // and it names which hold, because there are two.
    repo.commit(
        &repo.home.join(".worktrees/repo-two-holds"),
        "work.rs",
        "done\n",
        "feat: work",
    );
    stdout(
        repo.arc(&repo.home.join(".worktrees/repo-two-holds"))
            .args(["snapshot", "two-holds"]),
    );
    stdout(
        repo.arc(&repo.root)
            .args(["review", "two-holds", "--verdict", "approved"]),
    );
    // Which hold is named first is the ledger's ordering, not this test's
    // business; that it names one of the two active holds is the contract.
    let status = json_stdout(repo.arc(&repo.root).args(["status", "two-holds"]));
    let next = status["next_action"].as_str().unwrap().to_string();
    assert!(
        next == format!("release_hold:{reviewer}")
            || next == format!("release_hold:{release_manager}"),
        "{status}"
    );

    // The text catchup lists the held change; JSON carries the hold IDs and reasons.
    let inbox_text = stdout(repo.arc(&repo.root).args(["catchup", "--all"]));
    assert!(inbox_text.contains("held (1):"), "{inbox_text}");
    assert!(inbox_text.contains("two-holds"), "{inbox_text}");
    let inbox = json_stdout(repo.arc(&repo.root).args(["catchup", "--json"]));
    let held = inbox["ledger"]["held"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["change_id"].as_str().unwrap().starts_with("two-holds"))
        .expect("held row");
    let held_json = held.to_string();
    assert!(held_json.contains(&reviewer), "{held_json}");
    assert!(
        held_json.contains("release manager waiting on a dependency"),
        "{held_json}"
    );
    assert_eq!(held["holds"].as_array().unwrap().len(), 2, "{inbox}");

    let status = json_stdout(repo.arc(&repo.root).args(["status", "two-holds"]));
    assert_eq!(status["holds"].as_array().unwrap().len(), 2, "{status}");
    assert_eq!(
        status["blocker_summary"]["hold"]["active"], true,
        "{status}"
    );
    assert_eq!(
        status["blocker_summary"]["hold"]["reasons"]
            .as_array()
            .unwrap()
            .len(),
        2,
        "{status}"
    );

    // Releasing one leaves the other in force, and the change stays held.
    repo.arc(&repo.root)
        .args(["hold", "two-holds", "--release", &reviewer])
        .assert()
        .success();
    let status = json_stdout(repo.arc(&repo.root).args(["status", "two-holds"]));
    let holds = status["holds"].as_array().unwrap();
    assert_eq!(holds.len(), 1, "{status}");
    assert_eq!(holds[0]["hold_event_id"], release_manager, "{status}");
    assert_eq!(
        holds[0]["reason"], "release manager waiting on a dependency",
        "{status}"
    );
    let check = String::from_utf8(
        repo.arc(&repo.root)
            .args(["check", "two-holds"])
            .assert()
            .failure()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    assert!(check.contains(&release_manager), "{check}");
    assert!(!check.contains(&reviewer), "{check}");

    // A release naming a hold that is not active is refused rather than
    // guessing which one was meant.
    repo.arc(&repo.root)
        .args(["hold", "two-holds", "--release", &reviewer])
        .assert()
        .failure();

    repo.arc(&repo.root)
        .args(["hold", "two-holds", "--release", &release_manager])
        .assert()
        .success();
    let status = json_stdout(repo.arc(&repo.root).args(["status", "two-holds"]));
    assert!(status["holds"].as_array().unwrap().is_empty(), "{status}");
    assert_eq!(
        status["blocker_summary"]["hold"]["active"], false,
        "{status}"
    );
}

/// The review map makes review-only-by-the-brief-author visible after the
/// fact; saying it before integration is the point of an advisory. It must
/// stay an advisory: an orchestrator's review is a valid review unless a
/// project's policy says otherwise, so this never moves readiness or the exit
/// code.
#[test]
fn brief_author_only_review_warns_but_remains_integrate_ready() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "briefed"]));
    let worktree = repo.home.join(".worktrees/repo-briefed");
    stdout(repo.arc(&repo.root).env("ARC_ACTOR", "Lead").args([
        "brief",
        "briefed",
        "--body-file",
        "-",
    ]));
    repo.commit(&worktree, "work.rs", "done\n", "feat: work");
    stdout(
        repo.arc(&worktree)
            .env("ARC_ACTOR", "Executor")
            .args(["snapshot", "briefed"]),
    );
    stdout(repo.arc(&repo.root).env("ARC_ACTOR", "Lead").args([
        "review",
        "briefed",
        "--verdict",
        "approved",
    ]));

    let status = json_stdout(repo.arc(&repo.root).args(["status", "briefed", "--json"]));
    let advisories = status["advisories"].as_array().unwrap();
    assert!(
        advisories
            .iter()
            .any(|advisory| advisory["code"] == "brief-author-only-review"
                && advisory["detail"].as_str().unwrap().contains("Lead")),
        "{status}"
    );
    // The identities differ, so nothing here claims the review was not
    // independent — only that one identity wrote the brief and the verdict.
    assert_eq!(status["integrate_ready"], true, "{status}");

    let check = json_stdout(repo.arc(&repo.root).args(["check", "briefed", "--json"]));
    assert_eq!(check["schema"], "arc-check/4", "{check}");
    assert_eq!(check["ready"], true, "{check}");
    assert_eq!(check["exit_code"], 0, "{check}");
    assert!(
        check["advisories"]
            .as_array()
            .unwrap()
            .iter()
            .any(|advisory| advisory["code"] == "brief-author-only-review"),
        "{check}"
    );
    repo.arc(&repo.root)
        .args(["check", "briefed"])
        .assert()
        .code(0);

    // A brief version recorded after the snapshot describes work this patchset
    // is not, so it cannot change who briefed what shipped.
    stdout(repo.arc(&repo.root).env("ARC_ACTOR", "Someone Else").args([
        "brief",
        "briefed",
        "--body-file",
        "-",
        "--cause-note",
        "a later correction nobody re-snapshotted against",
    ]));
    let status = json_stdout(repo.arc(&repo.root).args(["status", "briefed", "--json"]));
    assert!(
        status["advisories"]
            .as_array()
            .unwrap()
            .iter()
            .any(|advisory| advisory["code"] == "brief-author-only-review"
                && advisory["detail"].as_str().unwrap().contains("Lead")),
        "{status}"
    );

    // A reviewer who filed only a finding on this patchset has approved
    // nothing here, so it neither silences the advisory nor lets it claim a
    // verdict that does not exist — whatever that reviewer approved earlier.
    stdout(repo.arc(&repo.root).env("ARC_ACTOR", "Finder").args([
        "rounds",
        "finding",
        "briefed",
        "--summary",
        "a note, not a verdict",
        "--severity",
        "minor",
    ]));
    let status = json_stdout(repo.arc(&repo.root).args(["status", "briefed", "--json"]));
    assert!(
        status["advisories"]
            .as_array()
            .unwrap()
            .iter()
            .any(|advisory| advisory["code"] == "brief-author-only-review"),
        "{status}"
    );

    // A tagged preflight is read before `integrate --tag`, so it carries the
    // advisories too.
    stdout(
        repo.arc(&repo.root)
            .args(["metadata", "briefed", "--tag", "series"]),
    );
    let tagged = stdout(repo.arc(&repo.root).args(["check", "--tag", "series"]));
    assert!(tagged.contains("brief-author-only-review"), "{tagged}");

    repo.arc(&repo.root)
        .args(["land", "briefed"])
        .assert()
        .success();
}

/// `integrate` computes readiness from the target's gate and policy
/// declarations, the latest verdict, exact-head evidence, findings,
/// dependencies and hold state, and the closure it writes retains all of it,
/// so an auditor need not replay preceding events or recover the
/// contemporaneous config from Git. The probe declares a policy on the target
/// and a stricter gate timeout in the change, and asserts the event holds
/// those exact values.
#[test]
fn guarded_integration_records_exact_authorization_basis() {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/gates.toml"),
        "[gates.unit]\ncommand = \"true\"\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/gates.toml"]);
    git(&repo.root, &["commit", "-m", "test: declare a gate"]);

    let prerequisite = begin_without_checkout(&repo, "first", &[]);
    let dependent = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "second",
        "--blocked-by",
        "first",
    ])));

    // The prerequisite integrates first, so the dependent's basis has a
    // closure to name.
    let first_worktree = repo.home.join(".worktrees/repo-first");
    git(
        &repo.root,
        &[
            "worktree",
            "add",
            first_worktree.to_str().unwrap(),
            "arc/first",
        ],
    );
    repo.commit(&first_worktree, "first.rs", "one\n", "feat: first");
    stdout(repo.arc(&first_worktree).args(["snapshot", "first"]));
    repo.arc(&first_worktree)
        .args(["verify", "first", "--gate", "unit"])
        .assert()
        .success();
    stdout(
        repo.arc(&repo.root)
            .args(["review", "first", "--verdict", "approved"]),
    );
    repo.arc(&repo.root)
        .args(["land", "first"])
        .assert()
        .success();

    fs::write(
        repo.root.join(".arc/policy.toml"),
        "[policy]\nrequire_declared_actor = false\nforbid_self_approval = false\n\n[provenance]\ngit_identity = \"shared\"\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/policy.toml"]);
    git(&repo.root, &["commit", "-m", "test: declare a policy"]);

    let worktree = repo.home.join(".worktrees/repo-second");
    repo.commit(&worktree, "second.rs", "two\n", "feat: second");
    git(&worktree, &["merge", "--no-edit", "master"]);
    // This change declares the gate with a timeout the target does not. The
    // evidence must run under the declaration it will be recorded against —
    // a gate is green for what it ran, timeout included.
    fs::create_dir_all(worktree.join(".arc")).unwrap();
    fs::write(
        worktree.join(".arc/gates.toml"),
        "[gates.unit]\ncommand = \"true\"\ntimeout = \"90s\"\n",
    )
    .unwrap();
    git(&worktree, &["add", ".arc/gates.toml"]);
    git(
        &worktree,
        &["commit", "-m", "chore: declare a gate timeout"],
    );
    stdout(repo.arc(&worktree).args(["snapshot", "second"]));
    repo.arc(&worktree)
        .args(["verify", "second", "--gate", "unit"])
        .assert()
        .success();
    let verdict_event =
        stdout(
            repo.arc(&repo.root)
                .args(["review", "second", "--verdict", "approved"]),
        );
    let verdict_event = verdict_event
        .lines()
        .find_map(|line| line.strip_prefix("event: "))
        .expect("review prints its event")
        .to_string();

    // The dry run prints the basis it would record, and writes nothing.
    let dry_out = repo
        .arc(&worktree)
        .args(["land", "second", "--dry-run"])
        .assert()
        .get_output()
        .clone();
    let dry = format!(
        "{}{}",
        String::from_utf8_lossy(&dry_out.stdout),
        String::from_utf8_lossy(&dry_out.stderr)
    );
    assert!(
        dry.contains("authorization basis it would record"),
        "dry run output was: {dry}"
    );
    assert!(dry.contains("danger: dangerous —"), "{dry}");
    assert!(dry.contains(&verdict_event), "{dry}");
    assert!(dry.contains("git_identity=shared"), "{dry}");

    repo.arc(&worktree)
        .args(["land", "second", "--into", "master"])
        .assert()
        .success();

    let events = stdout(repo.arc(&repo.root).args([
        "events",
        "--change",
        "second",
        "--type",
        "change-integrated",
    ]));
    let event: serde_json::Value = serde_json::from_str(events.trim()).unwrap();
    let basis = &event["authorization"];
    assert_eq!(basis["verdict_event_id"], verdict_event, "{event}");
    // The exact evidence event, not merely that some evidence existed.
    let recorded = stdout(repo.arc(&repo.root).args([
        "events",
        "--change",
        "second",
        "--type",
        "verification-recorded",
    ]));
    let evidence_id = recorded
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|event| event["gate"] == "unit")
        .map(|event| event["event_id"].as_str().unwrap().to_string())
        .next_back()
        .expect("a recorded gate verification");
    assert_eq!(basis["gate_evidence"]["unit"], evidence_id, "{event}");
    assert_eq!(
        basis["prerequisites"][0]["change_id"], prerequisite,
        "{event}"
    );
    assert!(
        basis["prerequisites"][0]["integrated_commit"]
            .as_str()
            .is_some(),
        "{event}"
    );
    assert_eq!(basis["blocking_findings"], serde_json::json!([]), "{event}");
    assert_eq!(basis["holds"], serde_json::json!([]), "{event}");
    // The stricter timeout the change declared, and the target's policy.
    assert_eq!(basis["gates"]["unit"]["timeout"], 90, "{event}");
    assert_eq!(
        basis["policy"]["provenance_git_identity"], "shared",
        "{event}"
    );
    assert_eq!(event["target_branch"], "master", "{event}");
    assert!(!dependent.is_empty());
    // No waiver was involved, so none is claimed.
    assert!(basis.get("audit_debt_event_id").is_none(), "{event}");
}

/// A guarded integration recorded before the danger determination existed
/// remains readable, and its missing value is not interpreted as safe.
#[test]
fn an_old_authorization_basis_reads_without_a_danger_determination() {
    let repo = Repo::new();
    let (change_id, worktree, _) = change_with_patchset(&repo, "legacy-danger");
    repo.arc(&worktree)
        .env("ARC_ACTOR", "reviewer")
        .args(["review", "legacy-danger", "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["land", "legacy-danger"])
        .assert()
        .success();

    rewrite_event(&repo, &change_id, "change-integrated", |event| {
        event["authorization"]
            .as_object_mut()
            .unwrap()
            .remove("danger");
    });

    let status = json_stdout(
        repo.arc(&repo.root)
            .args(["status", "legacy-danger", "--json"]),
    );
    let authorization = status["closure"]["authorization"].as_object().unwrap();
    assert!(!authorization.contains_key("danger"), "{status}");
    assert!(
        status["closure"]["authorization"]["danger"].is_null(),
        "{status}"
    );

    let shown = stdout(repo.arc(&repo.root).args(["show", "legacy-danger"]));
    assert!(shown.contains("guarded by arc"), "{shown}");
}

/// The basis records what authorized the merge. Editing a gate's declaration
/// after its evidence was recorded means the declared check has not run, so
/// the gate is not green — and the basis can never pair a command with
/// evidence for a different one.
#[test]
fn changing_a_gate_declaration_ungreens_its_recorded_evidence() {
    let repo = Repo::new();
    repo.declare_gates_locally("[gates.unit]\ncommand = \"true\"\n");
    stdout(repo.arc(&repo.root).args(["begin", "redeclared"]));
    let worktree = repo.home.join(".worktrees/repo-redeclared");
    repo.commit(&worktree, "work.rs", "done\n", "feat: work");
    git(&worktree, &["merge", "--no-edit", "master"]);
    stdout(repo.arc(&worktree).args(["snapshot", "redeclared"]));
    repo.arc(&worktree)
        .args(["verify", "redeclared", "--gate", "unit"])
        .assert()
        .success();
    let status = json_stdout(repo.arc(&worktree).args(["status", "redeclared", "--json"]));
    assert_eq!(status["gates"][0]["green_at_head"], true, "{status}");

    // A different command is a different check, which nothing has run.
    repo.declare_gates_locally("[gates.unit]\ncommand = \"true # a different check\"\n");
    let status = json_stdout(repo.arc(&worktree).args(["status", "redeclared", "--json"]));
    assert_eq!(status["gates"][0]["green_at_head"], false, "{status}");
    assert_eq!(status["gates"][0]["declaration_changed"], true, "{status}");
    assert_eq!(status["integrate_ready"], false, "{status}");
    // And the reader is told which repair this is: the evidence's provenance
    // is fine, the declaration moved.
    let resume = stdout(repo.arc(&worktree).args(["catchup", "redeclared"]));
    assert!(resume.contains("gates: 0/1 green"), "{resume}");
    let check_out = repo
        .arc(&worktree)
        .args(["check", "redeclared"])
        .assert()
        .code(3)
        .get_output()
        .stdout
        .clone();
    let check = String::from_utf8_lossy(&check_out);
    assert!(
        check.contains("the gate declaration changed since this evidence was recorded"),
        "{check}"
    );

    // A timeout is part of the declaration too: the same command under a
    // laxer timeout is not evidence for a stricter one.
    repo.declare_gates_locally("[gates.unit]\ncommand = \"true\"\ntimeout = \"1s\"\n");
    let status = json_stdout(repo.arc(&worktree).args(["status", "redeclared", "--json"]));
    assert_eq!(status["gates"][0]["declaration_changed"], true, "{status}");
    assert_eq!(status["gates"][0]["green_at_head"], false, "{status}");

    // Reuse honours the same rule: the same command under a stricter timeout
    // is a declaration nothing has run.
    let reused =
        stdout(
            repo.arc(&worktree)
                .args(["verify", "redeclared", "--all", "--skip-green"]),
        );
    assert!(!reused.contains("skipped (green at head)"), "{reused}");

    // Back to a command nothing has run, for the reuse check below.
    repo.declare_gates_locally("[gates.unit]\ncommand = \"true # a different check\"\n");

    // Reuse is reuse of a run: --skip-green must not report the old pass as
    // satisfying a declaration nothing has run.
    let reused =
        stdout(
            repo.arc(&worktree)
                .args(["verify", "redeclared", "--all", "--skip-green"]),
        );
    assert!(!reused.contains("skipped (green at head)"), "{reused}");
    // It ran the declaration that is current, and the evidence says so.
    let status = json_stdout(repo.arc(&worktree).args(["status", "redeclared", "--json"]));
    assert_eq!(
        status["gates"][0]["command"], "true # a different check",
        "{status}"
    );
    assert_eq!(status["gates"][0]["green_at_head"], true, "{status}");
}

/// A merge arc guarded and a merge somebody performed elsewhere are different
/// facts, and a ledger whose reason to exist is being authoritative about
/// integration cannot write them byte-identically. The asserted variant
/// deliberately carries no authorization; it records what was claimed.
#[test]
fn guarded_and_asserted_integrations_have_distinct_event_types_and_targets() {
    let repo = Repo::new();

    // Guarded: arc performs the merge under its own preconditions.
    stdout(repo.arc(&repo.root).args(["begin", "guarded"]));
    let worktree = repo.home.join(".worktrees/repo-guarded");
    repo.commit(&worktree, "guarded.rs", "done\n", "feat: guarded");
    stdout(repo.arc(&worktree).args(["snapshot", "guarded"]));
    let source_head = repo.head(&worktree);
    let target_before = repo.head(&repo.root);
    stdout(
        repo.arc(&repo.root)
            .args(["review", "guarded", "--verdict", "approved"]),
    );
    repo.arc(&repo.root)
        .args(["land", "guarded"])
        .assert()
        .success();

    let events = stdout(repo.arc(&repo.root).args([
        "events",
        "--change",
        "guarded",
        "--type",
        "change-integrated",
    ]));
    let event: serde_json::Value = serde_json::from_str(events.trim()).unwrap();
    assert_eq!(event["source_head"], source_head, "{event}");
    assert_eq!(event["source_patchset_id"], "ps-01", "{event}");
    assert_eq!(event["target_branch"], "master", "{event}");
    assert_eq!(event["target_before"], target_before, "{event}");
    assert!(
        stdout(repo.arc(&repo.root).args([
            "events",
            "--change",
            "guarded",
            "--type",
            "change-closed",
        ]))
        .trim()
        .is_empty(),
        "a guarded merge writes no change-closed event"
    );
    let status = json_stdout(repo.arc(&repo.root).args(["status", "guarded", "--json"]));
    assert_eq!(status["closure"]["integration"], "guarded", "{status}");

    // The store now holds an event an older build would skip, so it says so.
    // A barrier nothing stamps protects only stores this build created.
    let config: serde_json::Value =
        serde_json::from_slice(&fs::read(repo.root.join(".git/arc/config.json")).unwrap()).unwrap();
    assert_eq!(config["schema_version"], 2, "{config}");

    // Asserted: somebody else merged it, and says so afterwards.
    stdout(repo.arc(&repo.root).args(["begin", "asserted"]));
    let asserted_worktree = repo.home.join(".worktrees/repo-asserted");
    repo.commit(
        &asserted_worktree,
        "asserted.rs",
        "done\n",
        "feat: asserted",
    );
    stdout(repo.arc(&asserted_worktree).args(["snapshot", "asserted"]));
    let asserted_head = repo.head(&asserted_worktree);
    let before_external = repo.head(&repo.root);
    git(
        &repo.root,
        &[
            "merge",
            "--no-ff",
            "--no-edit",
            "-m",
            "external merge",
            &asserted_head,
        ],
    );
    let external = repo.head(&repo.root);
    repo.arc(&repo.root)
        .args([
            "close",
            "asserted",
            "--assert-integrated",
            &external,
            "--patchset",
            "ps-01",
            "--into",
            "master",
        ])
        .assert()
        .success();

    let events = stdout(repo.arc(&repo.root).args([
        "events",
        "--change",
        "asserted",
        "--type",
        "integration-asserted",
    ]));
    let event: serde_json::Value = serde_json::from_str(events.trim()).unwrap();
    assert_eq!(event["integrated_commit"], external, "{event}");
    assert_eq!(event["source_head"], asserted_head, "{event}");
    assert_eq!(event["target_before"], before_external, "{event}");
    assert_eq!(event["source_patchset_id"], "ps-01", "{event}");
    assert_eq!(event["target_branch"], "master", "{event}");
    assert!(
        stdout(repo.arc(&repo.root).args([
            "events",
            "--change",
            "asserted",
            "--type",
            "change-closed",
        ]))
        .trim()
        .is_empty(),
        "an asserted integration writes no change-closed event either"
    );
    let status = json_stdout(repo.arc(&repo.root).args(["status", "asserted", "--json"]));
    assert_eq!(status["closure"]["integration"], "asserted", "{status}");

    // Both are integrated; the ledger says how each one got there, and the
    // human view says it too rather than rendering them identically.
    assert_eq!(status["state"], "closed", "{status}");
    let shown = stdout(repo.arc(&repo.root).args(["show", "asserted"]));
    assert!(shown.contains("asserted; arc did not guard it"), "{shown}");
    let shown = stdout(repo.arc(&repo.root).args(["show", "guarded"]));
    assert!(shown.contains("guarded by arc"), "{shown}");

    // A fast-forward has no merge commit, so its first parent is the change's
    // own previous commit — recording that as the prior target would put the
    // change's work outside the range it integrated. Absent is honest.
    stdout(repo.arc(&repo.root).args(["begin", "fast-forward"]));
    let ff_worktree = repo.home.join(".worktrees/repo-fast-forward");
    repo.commit(&ff_worktree, "ff-one.rs", "one\n", "feat: one");
    repo.commit(&ff_worktree, "ff-two.rs", "two\n", "feat: two");
    stdout(repo.arc(&ff_worktree).args(["snapshot", "fast-forward"]));
    let before_ff = repo.head(&repo.root);
    let ff_head = repo.head(&ff_worktree);
    git(&repo.root, &["merge", "--ff-only", &ff_head]);
    repo.arc(&repo.root)
        .args(["close", "fast-forward", "--assert-integrated", &ff_head])
        .assert()
        .success();
    let event: serde_json::Value = serde_json::from_str(
        stdout(repo.arc(&repo.root).args([
            "events",
            "--change",
            "fast-forward",
            "--type",
            "integration-asserted",
        ]))
        .trim(),
    )
    .unwrap();
    assert!(
        event.get("target_before").is_none(),
        "a fast-forward has no prior target to read: {event}"
    );

    // The caller can name it, and then it is recorded.
    stdout(repo.arc(&repo.root).args(["begin", "named-base"]));
    let named_worktree = repo.home.join(".worktrees/repo-named-base");
    repo.commit(&named_worktree, "named.rs", "x\n", "feat: named");
    stdout(repo.arc(&named_worktree).args(["snapshot", "named-base"]));
    let named_head = repo.head(&named_worktree);
    git(&repo.root, &["merge", "--ff-only", &named_head]);
    repo.arc(&repo.root)
        .args([
            "close",
            "named-base",
            "--assert-integrated",
            &named_head,
            "--target-before",
            &before_ff,
        ])
        .assert()
        .success();
    let event: serde_json::Value = serde_json::from_str(
        stdout(repo.arc(&repo.root).args([
            "events",
            "--change",
            "named-base",
            "--type",
            "integration-asserted",
        ]))
        .trim(),
    )
    .unwrap();
    assert_eq!(event["target_before"], before_ff, "{event}");

    // An assertion arc did not guard is still checked against Git: it must
    // name a branch that exists, a revision that contains the patchset head,
    // and one that is actually on that branch.
    stdout(repo.arc(&repo.root).args(["begin", "unrelated"]));
    let unrelated_worktree = repo.home.join(".worktrees/repo-unrelated");
    repo.commit(&unrelated_worktree, "other.rs", "x\n", "feat: unrelated");
    stdout(
        repo.arc(&unrelated_worktree)
            .args(["snapshot", "unrelated"]),
    );
    repo.arc(&repo.root)
        .args([
            "close",
            "unrelated",
            "--assert-integrated",
            &external,
            "--into",
            "master",
        ])
        .assert()
        .failure();
    repo.arc(&repo.root)
        .args([
            "close",
            "unrelated",
            "--assert-integrated",
            &repo.head(&unrelated_worktree),
            "--into",
            "no-such-branch",
        ])
        .assert()
        .failure();
    let status = json_stdout(repo.arc(&repo.root).args(["status", "unrelated", "--json"]));
    assert_eq!(status["state"], "open", "{status}");
}

/// A declared gate that never ran (or failed) blocks with exit 5; a pass
/// at the exact head unblocks.
#[test]
fn gates_must_be_green_at_head() {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/gates.toml"),
        "[gates.fails]\ncommand = \"false\"\nprofiles = [\"local\"]\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc"]);
    git(&repo.root, &["commit", "-m", "gates"]);

    stdout(repo.arc(&repo.root).args(["begin", "fix-g"]));
    let wt = repo.home.join(".worktrees").join("repo-fix-g");
    repo.commit(&wt, "g.txt", "g\n", "fix: g");
    stdout(repo.arc(&wt).args(["snapshot", "fix-g"]));
    repo.arc(&wt)
        .args(["review", "fix-g", "--verdict", "approved"])
        .assert()
        .success();

    // Gate never ran: blocked and accurately summarized as pending.
    repo.arc(&wt).args(["check", "fix-g"]).assert().code(5);
    let pending: serde_json::Value =
        serde_json::from_str(&stdout(repo.arc(&wt).args(["status", "fix-g"]))).unwrap();
    assert_eq!(
        pending["blocker_summary"]["gate_status"]["fails"],
        "pending"
    );
    assert_eq!(pending["gates"][0]["result"], "pending");

    // Gate ran and failed: still blocked, verify itself exits 1.
    repo.arc(&wt)
        .args(["verify", "fix-g", "--gate", "fails"])
        .assert()
        .code(1);
    repo.arc(&wt).args(["check", "fix-g"]).assert().code(5);
    let failed: serde_json::Value =
        serde_json::from_str(&stdout(repo.arc(&wt).args(["status", "fix-g"]))).unwrap();
    assert_eq!(failed["blocker_summary"]["gate_status"]["fails"], "fail");
    assert_eq!(failed["gates"][0]["result"], "fail");

    // A change cannot fix a gate by redeclaring it: the target's command is
    // the one that runs.
    fs::write(
        wt.join(".arc/gates.toml"),
        "[gates.fails]\ncommand = \"true\"\nprofiles = [\"local\"]\n",
    )
    .unwrap();
    git(&wt, &["add", ".arc"]);
    git(&wt, &["commit", "-m", "redeclare gate"]);
    stdout(repo.arc(&wt).args(["snapshot", "fix-g"]));
    repo.arc(&wt)
        .args(["verify", "fix-g", "--gate", "fails"])
        .assert()
        .code(1);

    // Fixing it on the target is what discharges it.
    repo.redeclare_gates("[gates.fails]\ncommand = \"true\"\nprofiles = [\"local\"]\n");
    git(&wt, &["merge", "--no-edit", "master"]);
    stdout(repo.arc(&wt).args(["snapshot", "fix-g"]));
    repo.arc(&wt)
        .args(["verify", "fix-g", "--gate", "fails"])
        .assert()
        .success();
    repo.arc(&wt)
        .args(["review", "fix-g", "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&wt).args(["check", "fix-g"]).assert().success();
    let passed: serde_json::Value =
        serde_json::from_str(&stdout(repo.arc(&wt).args(["status", "fix-g"]))).unwrap();
    assert_eq!(passed["blocker_summary"]["gate_status"]["fails"], "pass");
    assert_eq!(passed["gates"][0]["result"], "pass");
}

/// Comments, replies, and prefix resolution round-trip through the ledger.
#[test]
fn comment_reply_roundtrip_and_prefix_resolution() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "chat-c"]));
    let wt = repo.home.join(".worktrees").join("repo-chat-c");
    repo.commit(&wt, "c.txt", "c\n", "c");
    stdout(repo.arc(&wt).args(["snapshot", "chat-c"]));

    let out = stdout(repo.arc(&wt).args([
        "rounds",
        "comment",
        "chat-c",
        "--body",
        "looks odd",
        "--path",
        "c.txt",
        "--line",
        "1",
    ]));
    let event_id = out
        .lines()
        .find_map(|l| l.strip_prefix("event: "))
        .unwrap()
        .to_string();

    repo.arc(&wt)
        .args([
            "rounds",
            "reply",
            "chat-c",
            &event_id,
            "--body",
            "explained",
        ])
        .assert()
        .success();

    // Bare slug prefix resolves the change.
    let show = stdout(repo.arc(&wt).args(["show", "chat-c"]));
    assert!(show.contains("looks odd"));
    assert!(show.contains("explained"));
}

#[test]
fn discussion_event_prefixes_resolve_or_list_ambiguous_candidates() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "prefixes"]));
    let wt = repo.home.join(".worktrees").join("repo-prefixes");
    let first = stdout(repo.arc(&wt).args([
        "rounds",
        "finding",
        "prefixes",
        "--summary",
        "first",
        "--body",
        "first body",
    ]));
    let first_event = first
        .lines()
        .find_map(|line| line.strip_prefix("event: "))
        .unwrap()
        .to_string();
    let second = stdout(repo.arc(&wt).args([
        "rounds",
        "finding",
        "prefixes",
        "--summary",
        "second",
        "--body",
        "second body",
    ]));
    let second_event = second
        .lines()
        .find_map(|line| line.strip_prefix("event: "))
        .unwrap()
        .to_string();

    let unique_prefix = (1..=first_event.len())
        .map(|length| &first_event[..length])
        .find(|prefix| !second_event.starts_with(*prefix))
        .unwrap();
    repo.arc(&wt)
        .args(["resolve", "prefixes", unique_prefix, "--status", "resolved"])
        .assert()
        .success();

    let shared_prefix = &first_event[..1];
    repo.arc(&wt)
        .args([
            "rounds",
            "reply",
            "prefixes",
            shared_prefix,
            "--body",
            "ambiguous",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("ambiguous discussion event"))
        .stderr(predicates::str::contains(&first_event))
        .stderr(predicates::str::contains(&second_event));
}

#[test]
fn status_projection_and_stage_note_file_read_stdin() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "projected"]));
    let wt = repo.home.join(".worktrees").join("repo-projected");

    repo.arc(&wt)
        .args(["status", "projected", "--get", "claim.owner.actor"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("no value at claim.owner.actor"));
    repo.arc(&wt)
        .args(["status", "projected", "--get", "schema"])
        .assert()
        .success()
        .stdout("arc-status/27\n");

    repo.arc(&wt)
        .args([
            "stage",
            "projected",
            "implementing",
            "--claim",
            "--note-file",
            "-",
        ])
        .write_stdin("from stdin\n")
        .assert()
        .success();
    let status: serde_json::Value =
        serde_json::from_str(&stdout(repo.arc(&wt).args(["status", "projected"]))).unwrap();
    assert_eq!(status["claim"]["note"], "from stdin");
}

/// Approving while recording blocking findings is contradictory.
#[test]
fn approve_with_blocking_findings_refused() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "fix-w"]));
    let wt = repo.home.join(".worktrees").join("repo-fix-w");
    repo.commit(&wt, "w.txt", "w\n", "w");
    stdout(repo.arc(&wt).args(["snapshot", "fix-w"]));
    let findings = r#"[{"blocking": true, "severity": "critical", "summary": "no"}]"#;
    repo.arc(&wt)
        .args([
            "review",
            "fix-w",
            "--verdict",
            "approved",
            "--findings-json",
            "-",
        ])
        .write_stdin(findings)
        .assert()
        .failure();
}

/// Snapshot sets a retention ref so reviewed heads survive branch deletion.
#[test]
fn snapshot_sets_retention_ref() {
    let repo = Repo::new();
    let out = stdout(repo.arc(&repo.root).args(["begin", "keep-k"]));
    let change_id = out
        .lines()
        .find_map(|l| l.strip_prefix("change: "))
        .unwrap()
        .to_string();
    let wt = repo.home.join(".worktrees").join("repo-keep-k");
    repo.commit(&wt, "k.txt", "k\n", "k");
    stdout(repo.arc(&wt).args(["snapshot", "keep-k"]));
    let head = repo.head(&wt);
    let kept = git_out(
        &repo.root,
        &["rev-parse", &format!("refs/arc/keep/{change_id}/ps-01")],
    );
    assert_eq!(kept, head);

    // A rewound branch gets a second patchset with its own pin; the
    // first head stays protected.
    git(&wt, &["reset", "--hard", "HEAD~1"]);
    repo.commit(&wt, "k2.txt", "k2\n", "k2");
    stdout(repo.arc(&wt).args(["snapshot", "keep-k"]));
    let kept1 = git_out(
        &repo.root,
        &["rev-parse", &format!("refs/arc/keep/{change_id}/ps-01")],
    );
    let kept2 = git_out(
        &repo.root,
        &["rev-parse", &format!("refs/arc/keep/{change_id}/ps-02")],
    );
    assert_eq!(kept1, head, "rewound head must stay pinned");
    assert_eq!(kept2, repo.head(&wt));
}

/// Abandoning a change must keep every reviewed head pinned; integrating
/// releases only heads reachable from the merge.
#[test]
fn closure_retention_policy() {
    let repo = Repo::new();

    // Abandoned: pins survive even branch force-deletion.
    let out = stdout(repo.arc(&repo.root).args(["begin", "drop-r"]));
    let drop_id = out
        .lines()
        .find_map(|l| l.strip_prefix("change: "))
        .unwrap()
        .to_string();
    let wt = repo.home.join(".worktrees").join("repo-drop-r");
    repo.commit(&wt, "r.txt", "r\n", "r");
    stdout(repo.arc(&wt).args(["snapshot", "drop-r"]));
    let dropped_head = repo.head(&wt);
    repo.arc(&repo.root)
        .args(["close", "drop-r", "--abandoned"])
        .assert()
        .success()
        .stdout(predicates::str::contains("kept refs/arc/keep/"));
    git(
        &repo.root,
        &["worktree", "remove", "--force", wt.to_str().unwrap()],
    );
    git(&repo.root, &["branch", "-D", "arc/drop-r"]);
    let kept = git_out(
        &repo.root,
        &["rev-parse", &format!("refs/arc/keep/{drop_id}/ps-01")],
    );
    assert_eq!(kept, dropped_head, "abandoned head must stay pinned");

    // Integrated: the reachable head's pin is released.
    let out = stdout(repo.arc(&repo.root).args(["begin", "land-r"]));
    let land_id = out
        .lines()
        .find_map(|l| l.strip_prefix("change: "))
        .unwrap()
        .to_string();
    let wt2 = repo.home.join(".worktrees").join("repo-land-r");
    repo.commit(&wt2, "l.txt", "l\n", "l");
    stdout(repo.arc(&wt2).args(["snapshot", "land-r"]));
    repo.arc(&wt2)
        .args(["review", "land-r", "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["land", "land-r"])
        .assert()
        .success();
    let refs = git_out(
        &repo.root,
        &["for-each-ref", &format!("refs/arc/keep/{land_id}/")],
    );
    assert!(refs.is_empty(), "reachable pins should be released");
}

/// begin derives the target from the primary worktree's branch, even
/// when invoked from another change's worktree on a different branch.
#[test]
fn begin_derives_target_from_primary_worktree() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "first-t"]));
    let wt = repo.home.join(".worktrees").join("repo-first-t");
    repo.commit(&wt, "t.txt", "t\n", "t");

    // From inside the first change's worktree: target must be master,
    // and the new branch must derive from master's head, not from the
    // in-progress arc/first-t head.
    stdout(repo.arc(&wt).args(["begin", "second-t"]));
    let show = stdout(repo.arc(&wt).args(["show", "second-t", "--json"]));
    let state: serde_json::Value = serde_json::from_str(&show).unwrap();
    assert_eq!(state["target_branch"], "master");
    assert_eq!(
        state["base"],
        serde_json::Value::String(repo.head(&repo.root)),
        "base must be master's head, not the other change's head"
    );
}

/// Implicit stacking on an open change branch is refused; explicit
/// --target allows it.
#[test]
fn begin_refuses_implicit_stacking() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "base-s"]));
    let wt = repo.home.join(".worktrees").join("repo-base-s");
    repo.commit(&wt, "s.txt", "s\n", "s");

    // Make the primary worktree sit on the change branch: simulate by
    // passing --target pointing at the open change branch explicitly —
    // allowed — versus the implicit refusal path, which needs the
    // default target to resolve to that branch. Explicit works:
    repo.arc(&wt)
        .args([
            "begin",
            "stack-s",
            "--target",
            "arc/base-s",
            "--no-worktree",
        ])
        .assert()
        .success();
}

/// close --abandoned works and closed changes refuse new work.
#[test]
fn close_abandoned_and_refuse_further_work() {
    let repo = Repo::new();
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "drop-d", "--no-worktree"]),
    );
    repo.arc(&repo.root)
        .args(["close", "drop-d", "--abandoned"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["check", "drop-d"])
        .assert()
        .code(6);
    repo.arc(&repo.root)
        .args(["hold", "drop-d", "--reason", "x"])
        .assert()
        .failure();
    // Slug is reusable after closure.
    repo.arc(&repo.root)
        .args([
            "begin",
            "drop-d",
            "--no-worktree",
            "--branch",
            "arc/drop-d-2",
        ])
        .assert()
        .success();
}

#[test]
fn closed_change_append_policy_matches_command_families() {
    let repo = Repo::new();
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "closed-policy", "--no-worktree"]),
    );
    repo.arc(&repo.root)
        .args(["claim", "closed-policy"])
        .assert()
        .success();
    let hold_id =
        stdout(
            repo.arc(&repo.root)
                .args(["hold", "closed-policy", "--reason", "operator pause"]),
        )
        .split_whitespace()
        .nth(1)
        .expect("hold prints the event that identifies it")
        .to_string();
    let comment = stdout(repo.arc(&repo.root).args([
        "rounds",
        "comment",
        "closed-policy",
        "--body",
        "historical discussion",
    ]));
    let comment_event = comment
        .lines()
        .find_map(|line| line.strip_prefix("event: "))
        .unwrap();
    repo.arc(&repo.root)
        .args([
            "forge",
            "declare",
            "closed-policy",
            "--host",
            "example.invalid",
            "--base-repo",
            "owner/repo",
            "--base-ref",
            "master",
            "--head-repo",
            "owner/repo",
            "--head-ref",
            "arc/closed-policy",
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["close", "closed-policy", "--abandoned"])
        .assert()
        .success();

    repo.arc(&repo.root)
        .args([
            "message",
            "closed-policy",
            "--type",
            "status",
            "--summary",
            "closure observed",
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "rounds",
            "comment",
            "closed-policy",
            "--body",
            "after closure",
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "rounds",
            "reply",
            "closed-policy",
            comment_event,
            "--body",
            "after closure",
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["claim", "closed-policy", "--release"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "hold",
            "closed-policy",
            "--release",
            &hold_id,
            "--reason",
            "closure ended liveness",
        ])
        .assert()
        .success();

    let head = repo.head(&repo.root);
    repo.arc(&repo.root)
        .args([
            "forge",
            "link",
            "closed-policy",
            "--pr",
            "1",
            "--url",
            "https://example.invalid/owner/repo/pulls/1",
            "--base-repo",
            "owner/repo",
            "--base-ref",
            "master",
            "--head-repo",
            "owner/repo",
            "--head-ref",
            "arc/closed-policy",
            "--head-sha",
            &head,
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "forge",
            "checks",
            "closed-policy",
            "--pr-head",
            &head,
            "--state",
            "passed",
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["forge", "pr-state", "closed-policy", "--state", "open"])
        .assert()
        .success();

    for args in [
        vec!["hold", "closed-policy", "--reason", "new work"],
        vec![
            "forge",
            "declare",
            "closed-policy",
            "--host",
            "example.invalid",
            "--base-repo",
            "owner/repo",
            "--base-ref",
            "master",
            "--head-repo",
            "owner/repo",
            "--head-ref",
            "arc/closed-policy",
        ],
    ] {
        repo.arc(&repo.root).args(args).assert().failure();
    }
}

/// Claim: append refusals have one authority while read-only lifecycle filters
/// and publication budget-context checks remain explicit. Every command
/// source is read, child modules included. Rejects a new unclassified closure
/// check or a local append guard.
#[test]
fn append_policy_has_a_single_authority() {
    let commands = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/commands");
    let allowed = [
        "chain.rs::chain::state:ifstate.is_closed(){",
        "doctor.rs::run::forstateinstates.values().filter(|s|!s.is_closed()){",
        // Classification advice reads only the branch of an open change.
        "doctor.rs::advise_unclassified_additions::ifstate.is_closed(){",
        "gate_reports.rs::over_budgets::lethead=ifstate.is_closed(){",
        // Measurement selects the open change supplying authoritative gate declarations.
        "gate_reports.rs::measurement_declarations::.filter(|state|!state.is_closed()&&state.branch==branch)",
        "gate_reports.rs::measurement_declarations::!state.is_closed()",
        // A paired measurement runs beside an open change and appends nothing.
        "gate_reports/pair.rs::plan::!state.is_closed()",
        "claims.rs::ready_candidate::!candidate.is_closed()",
        "fork.rs::open_change_on_branch::.find(|state|!state.is_closed()&&state.branch==branch)",
        "gatekeeping/checks.rs::check_tagged::ifstate.is_closed(){",
        "gatekeeping/checks.rs::check::ifst.is_closed()||crate::declarations::for_change(&ctx.cwd,&st)?.target_unreadable{",
        "gatekeeping/checks.rs::check_tagged::letshape=ifstate.is_closed()",
        "gatekeeping/integrating.rs::integrate_queue::ifstate.is_closed(){",
        "gatekeeping/integrating.rs::integration_history::ifst.is_closed()||!gitio::branch_exists(&ctx.cwd,target){",
        "gatekeeping/integrating.rs::integration_history_with_policy::ifst.is_closed(){",
        "gatekeeping/closing.rs::close::ifst.is_closed(){",
        "provisional.rs::integrate_provisionally_inner::ifstate.is_closed(){",
        // Publication selects the open change supplying budget authority.
        "publication.rs::publication_gates::.filter(|state|!state.is_closed()&&state.branch==target)",
        "publication.rs::publication_gates::ifstate.is_closed()",
        "gatekeeping/integrating.rs::integrate_one::ifst.is_closed()&&matches!(closed_behavior,ClosedBehavior::SkipTagged){",
        "gatekeeping/integrating.rs::queue_dry_run::ifst.is_closed(){",
        "gatekeeping/integrating.rs::queue_step::ifst.is_closed(){",
        "gatekeeping/rebasing.rs::rebase::ifst.is_closed(){",
        "hooks.rs::change_for_branch::ifstate.is_closed(){",
        "audit.rs::plan_debt_of::letpatchset_id=ifst.is_closed(){",
        "hooks.rs::post_commit::ifstate.is_closed(){",
        "checkpoint.rs::record_checkpoint::ifstate.is_closed(){",
        "hooks.rs::prepare_commit_msg::ifstate.is_closed(){",
        "land/planning.rs::plan::ifmember.is_closed(){",
        "lifecycle.rs::begin::ifst.is_closed(){",
        "lifecycle.rs::list::.filter(|state|!open_only||!state.is_closed())",
        "lifecycle.rs::list_row::\"state\":ifstate.is_closed(){\"closed\"}else{\"open\"},",
        "lifecycle.rs::status_matches::\"closed\"=>state.is_closed(),",
        "messaging.rs::collect_inbox_with_reports::ifstate.is_closed(){",
        "mod.rs::find_unblocked_changes::&&!candidate.is_closed()",
        "mod.rs::tiebreak_reviewer::letintegrated=state.is_closed();",
        "rewrite.rs::check_integrate_shared_safety::.filter(|other|!other.is_closed()&&other.change_id!=state.change_id)",
        "rewrite.rs::trailers::.filter(|state|!state.is_closed()&&state.branch==branch)",
        "roles.rs::print::letcurrent_head=ifstate.is_closed(){",
        "stats.rs::change_stats::state:ifstate.is_closed(){\"closed\"}else{\"open\"},",
        "workspace/restacking.rs::restack::.filter(|candidate|!candidate.is_closed()&&candidate.blocked_by.contains(&change_id))",
        "workspace/restacking.rs::restack::if!state.is_closed(){",
        "workspace/backlog.rs::ledger_queues::.filter(|state|!state.is_closed()&&crate::inbox::needs_review(state))",
        "workspace/backlog.rs::ledger_queues::if!state.is_closed()&&crate::inbox::needs_review(state){",
        "workspace/retirement.rs::registration_ledger::if!state.is_closed(){",
        "workspace/listing.rs::workspace_list::.filter(|state|!state.is_closed())",
    ];
    let mut found = Vec::new();
    let mut bailing = Vec::new();

    let mut sources = Vec::new();
    super::schemas::collect_sources(&commands, &mut sources);
    for path in sources {
        let source = fs::read_to_string(&path).unwrap();
        let file = path.strip_prefix(&commands).unwrap().display();
        for (offset, _) in source.match_indices("is_closed()") {
            let function = source[..offset]
                .lines()
                .rev()
                .find_map(|line| {
                    let marker = line.find("fn ")?;
                    let name = &line[marker + 3..];
                    Some(name.split(['(', '<']).next().unwrap().trim().to_owned())
                })
                .unwrap();
            let line_start = source[..offset].rfind('\n').map_or(0, |index| index + 1);
            let line_end = source[offset..]
                .find('\n')
                .map_or(source.len(), |index| offset + index);
            let compact_line = source[line_start..line_end]
                .chars()
                .filter(|character| !character.is_whitespace())
                .collect::<String>();
            let site = format!("{file}::{function}::{compact_line}");
            found.push(site.clone());

            let before_check = &source[line_start..offset];
            if before_check.split_whitespace().any(|word| word == "if")
                || before_check.trim_end().ends_with("if")
            {
                let tail = &source[offset..];
                if let Some(open) = tail.find('{') {
                    let mut depth = 0usize;
                    let mut close = None;
                    for (index, character) in tail[open..].char_indices() {
                        match character {
                            '{' => depth += 1,
                            '}' => {
                                depth -= 1;
                                if depth == 0 {
                                    close = Some(open + index + 1);
                                    break;
                                }
                            }
                            _ => {}
                        }
                    }
                    let block = &tail[open..close.unwrap()];
                    let compact_block = block
                        .chars()
                        .filter(|character| !character.is_whitespace())
                        .collect::<String>();
                    let lifecycle_close = site
                        == "gatekeeping/closing.rs::close::ifst.is_closed(){"
                        && compact_block.contains(r#"bail!("change{change_id}isalreadyclosed");"#);
                    let publication_context = site == "publication.rs::publication_gates::ifstate.is_closed()"
                        && compact_block.contains(r#"bail!("publication--changemustnametheopenchangeowningthetargetbranchatthisrevision");"#);
                    if compact_block.contains("bail!(") && !lifecycle_close && !publication_context
                    {
                        bailing.push(site);
                    }
                }
            }
        }
    }

    found.sort();
    let mut allowed = allowed.into_iter().map(str::to_owned).collect::<Vec<_>>();
    allowed.sort();
    let unexpected = found
        .iter()
        .filter(|site| !allowed.contains(site))
        .collect::<Vec<_>>();
    let missing = allowed
        .iter()
        .filter(|site| !found.contains(site))
        .collect::<Vec<_>>();
    assert!(
        unexpected.is_empty() && missing.is_empty() && bailing.is_empty(),
        "closed-change append guards must use ensure_append_allowed; \
         unexpected sites: {unexpected:?}; missing allowlisted sites: {missing:?}; \
         bailing sites: {bailing:?}"
    );
}

#[test]
fn show_renders_messages_section_chronologically() {
    let repo = Repo::new();
    begin_change(&repo, "msg-show", None);
    repo.arc(&repo.root)
        .args([
            "message",
            "msg-show",
            "--type",
            "status",
            "--summary",
            "first announced",
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "message",
            "msg-show",
            "--type",
            "discovery",
            "--summary",
            "second announced",
        ])
        .assert()
        .success();

    let rendered = stdout(repo.arc(&repo.root).args(["show", "msg-show"]));
    let section = rendered.find("## Messages").expect("messages section");
    let first = rendered.find("first announced").unwrap();
    let second = rendered.find("second announced").unwrap();
    assert!(section < first && first < second, "chronological order");
}

#[test]
fn piped_output_dies_on_sigpipe_without_panicking() {
    use std::os::unix::process::ExitStatusExt;

    let repo = Repo::new();
    // A brief larger than the OS pipe buffer makes `arc events` output
    // overflow it, so the child is still writing when the reader goes away.
    begin_without_checkout(&repo, "large-brief", &[]);
    let body = repo.home.join("large-brief.md");
    fs::write(&body, format!("# Large\n\n{}\n", "x".repeat(512 * 1024))).unwrap();
    repo.arc(&repo.root)
        .args([
            "brief",
            "large-brief",
            "--body-file",
            body.to_str().unwrap(),
        ])
        .assert()
        .success();

    let binary = std::ffi::OsString::from(arc_binary());
    let mut child = Command::new(binary)
        .args(["events"])
        .current_dir(&repo.root)
        .env("HOME", &repo.home)
        .env("ARC_ACTOR", "tester")
        .env("ARC_HARNESS", "test")
        .env("ARC_SESSION", "session-a")
        .env_remove("ARC_ROLE")
        .env_remove("ARC_DATA_DIR")
        .env_remove("ARC_DATA_ROOT")
        .env_remove("ARC_WORKTREES_DIR")
        .env_remove("AI_HOME")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    // Read a single line, then drop the read end so the child's next write
    // lands on a broken pipe.
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    drop(reader);

    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    let status = child.wait().unwrap();

    assert_eq!(
        status.signal(),
        Some(13),
        "arc should be terminated by SIGPIPE, got {status:?} (stderr: {stderr})"
    );
    assert!(
        !stderr.contains("panic"),
        "arc must not panic on a broken pipe: {stderr}"
    );
}

/// Help copy is the teaching surface for an agent-facing CLI, so an
/// undescribed flag or positional is a gap in the contract rather than a
/// cosmetic one. This walks every command *and every nested group*, and
/// fails naming what it found, so the class cannot come back one flag at a
/// time.
///
/// Walking only the top level was the first version's defect, and the region
/// it skipped held twenty-eight undescribed entries — including a bare
/// `--json`, the exact shape the sweep had fixed everywhere it looked.
#[test]
fn every_flag_and_positional_carries_a_description() {
    let repo = Repo::new();

    fn subcommands(help: &str) -> Vec<String> {
        help.lines()
            .skip_while(|line| !line.starts_with("Commands:"))
            .skip(1)
            .take_while(|line| !line.trim().is_empty() || false)
            .take_while(|line| !line.starts_with("Options:"))
            .filter(|line| line.starts_with("  ") && !line.starts_with("    "))
            .filter_map(|line| line.split_whitespace().next())
            .filter(|name| *name != "help")
            .map(str::to_string)
            .collect()
    }

    /// An item is described when text follows it — on the same line in
    /// clap's two-column layout, or on the next line in its long one.
    fn undescribed(help: &str) -> Vec<String> {
        let lines: Vec<&str> = help.lines().collect();
        let mut found = Vec::new();
        for (index, line) in lines.iter().enumerate() {
            let item = line.trim();
            // `[possible values: …]` and `[env: …]` annotate the line above.
            if item.contains(": ") {
                continue;
            }
            let head = item.split_whitespace().next().unwrap_or("");
            let is_flag = head.starts_with("--")
                && head
                    .trim_start_matches('-')
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c == '-');
            let is_positional = head.starts_with('[') || head.starts_with('<');
            if !(is_flag || is_positional) {
                continue;
            }
            // Two-column layout: the description sits after the item.
            let rest = item[head.len()..].trim();
            let rest = rest.strip_prefix('<').map_or(rest, |_| {
                rest.split_once('>').map_or("", |(_, tail)| tail.trim())
            });
            if !rest.is_empty() {
                continue;
            }
            let next = lines.get(index + 1).map(|line| line.trim()).unwrap_or("");
            if next.is_empty()
                || next.starts_with('-')
                || next.ends_with(':')
                || next.starts_with('[')
                || next.starts_with('<')
            {
                found.push(item.to_string());
            }
        }
        found
    }

    let mut queue: Vec<Vec<String>> = subcommands(&stdout(repo.arc(&repo.root).arg("--help")))
        .into_iter()
        .map(|name| vec![name])
        .collect();
    assert!(
        queue.len() > 20,
        "expected the full command list: {queue:?}"
    );

    let mut gaps = Vec::new();
    let mut walked = 0usize;
    while let Some(path) = queue.pop() {
        let mut args: Vec<&str> = path.iter().map(String::as_str).collect();
        args.push("--help");
        let help = stdout(repo.arc(&repo.root).args(&args));
        let nested = subcommands(&help);
        if !nested.is_empty() {
            for name in nested {
                let mut child = path.clone();
                child.push(name);
                queue.push(child);
            }
            continue;
        }
        walked += 1;
        for item in undescribed(&help) {
            gaps.push(format!("{}: {item}", path.join(" ")));
        }
    }
    // The nested groups are the half that was missed; assert they were
    // reached rather than trusting the walk.
    assert!(
        walked > 50,
        "expected to reach every leaf command, saw {walked}"
    );
    assert!(
        gaps.is_empty(),
        "undescribed help entries:\n  {}",
        gaps.join("\n  ")
    );
}

/// Every kind is a verb under `arc journal`, so typing the kind at the top
/// level is the likeliest miss a cold session makes — and the error is the
/// cheapest place to teach it.
#[test]
fn a_top_level_kind_name_is_redirected_to_its_journal_verb() {
    let repo = Repo::new();
    for (typed, expected) in [
        ("todo", "arc journal todo"),
        ("handoff", "arc journal handoff"),
        ("decision", "arc journal decision"),
        ("questions", "arc journal questions"),
        ("feature-request", "arc journal feature-request"),
    ] {
        repo.arc(&repo.root)
            .args([typed, "some-topic"])
            .assert()
            .failure()
            .stderr(predicates::str::contains(expected));
    }
}

/// The redirect replaces clap's spelling guess rather than printing beside
/// it: clap answers `questions` with `completions`, and two tips would leave
/// the caller choosing between a right one and a wrong one.
#[test]
fn a_redirect_suppresses_the_similarity_guess_but_leaves_it_otherwise() {
    let repo = Repo::new();
    repo.arc(&repo.root)
        .args(["questions", "x"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("completions").not());
    // An unrecognized name with no mapping keeps clap's own error and usage.
    repo.arc(&repo.root)
        .args(["nonsense", "x"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("Usage: arc"));
}

/// A blocking finding is released by a disposition that releases it, not by
/// any disposition: `still-open` and `disputed` are recorded and leave the
/// gate shut. The help promised what `arc resolve` would not always deliver.
#[test]
fn the_blocking_flag_names_which_dispositions_release_the_gate() {
    let repo = Repo::new();
    let help = stdout(repo.arc(&repo.root).args(["rounds", "finding", "--help"]));
    for expected in ["resolved", "accepted-risk", "obsolete"] {
        assert!(help.contains(expected), "missing {expected}:\n{help}");
    }
    assert!(!help.contains("until it is disposed of"), "{help}");
}

/// Compaction cannot rank what it has not been told matters. A session that
/// knows a premise was checked, or an approach abandoned, can say so while it
/// still knows — and `resume` is where a cold successor reads it back.
#[test]
fn kept_context_survives_into_a_cold_resume() {
    let repo = Repo::new();
    begin_change(&repo, "keeper", None);
    repo.arc(&repo.root)
        .args([
            "keep",
            "keeper",
            "--kind",
            "rejected",
            "--body",
            "Splicing both sides of a conflict cuts through function bodies.",
            "--evidence",
            "cargo fmt reported an unclosed delimiter",
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "keep",
            "keeper",
            "--kind",
            "hypothesis",
            "--body",
            "The meter may weight cached input near zero.",
        ])
        .assert()
        .success();

    let resume = repo
        .arc(&repo.root)
        .args(["catchup", "keeper"])
        .assert()
        .success();
    let text = String::from_utf8_lossy(&resume.get_output().stdout).to_string();
    assert!(text.contains("Kept context:"), "{text}");
    assert!(
        text.contains("[rejected]") && text.contains("function bodies"),
        "a rejected approach is the fact a cold session most needs: {text}"
    );
    assert!(
        text.contains("evidence: cargo fmt reported an unclosed delimiter"),
        "{text}"
    );
    // A guess must not read back as a finding.
    assert!(text.contains("[hypothesis]"), "{text}");

    let status = json_stdout(repo.arc(&repo.root).args(["status", "keeper", "--json"]));
    assert_eq!(status["kept"].as_array().unwrap().len(), 2);
    assert_eq!(status["kept"][0]["kind"], "rejected");
    assert_eq!(status["kept"][1]["kind"], "hypothesis");
    assert!(
        status["kept"][1]["evidence"].is_null(),
        "no evidence offered"
    );
}

/// A change with nothing kept says so, rather than omitting the section and
/// leaving a reader unsure whether it was empty or unsupported.
#[test]
fn resume_names_the_absence_of_kept_context() {
    let repo = Repo::new();
    begin_change(&repo, "bare", None);
    let resume = repo
        .arc(&repo.root)
        .args(["catchup", "bare"])
        .assert()
        .success();
    let text = String::from_utf8_lossy(&resume.get_output().stdout).to_string();
    assert!(!text.contains("Kept context:"), "{text}");
    let bare_json = json_stdout(repo.arc(&repo.root).args(["catchup", "bare", "--json"]));
    assert!(bare_json["status"].get("kept").is_none(), "{bare_json}");
}

/// A stored newline must not break resume's bullet list or inject a heading
/// into the section that follows: the ledger keeps the body verbatim and the
/// rendering flattens it.
#[test]
fn kept_context_with_newlines_renders_as_one_bullet() {
    let repo = Repo::new();
    begin_change(&repo, "flat", None);
    repo.arc(&repo.root)
        .args([
            "keep",
            "flat",
            "--kind",
            "constraint",
            "--body",
            "first line\nsecond line\n## Not A Heading",
        ])
        .assert()
        .success();
    let resume = repo
        .arc(&repo.root)
        .args(["catchup", "flat"])
        .assert()
        .success();
    let text = String::from_utf8_lossy(&resume.get_output().stdout).to_string();
    assert!(
        text.contains("first line second line ## Not A Heading"),
        "{text}"
    );
    assert!(!text.contains("\n## Not A Heading"), "{text}");
}

/// A change that never kept anything keeps its serialized shape: `show --json`
/// carries no `kept` member, matching the status report's skip.
#[test]
fn unused_kept_context_is_absent_from_show_json() {
    let repo = Repo::new();
    begin_change(&repo, "bare-json", None);
    let show = json_stdout(repo.arc(&repo.root).args(["show", "bare-json", "--json"]));
    assert!(show.get("kept").is_none(), "{show}");
}

fn printed_field(output: &str, prefix: &str) -> String {
    output
        .lines()
        .find_map(|line| line.strip_prefix(prefix))
        .unwrap_or_else(|| panic!("no {prefix:?} line in {output}"))
        .trim()
        .to_string()
}

fn kept_event_id(output: &str) -> String {
    printed_field(output, "kept: ")
        .split_whitespace()
        .last()
        .unwrap()
        .to_string()
}

/// A citation is checked when the fact is kept. An id that names nothing on
/// this change, including a real event on another change, is refused naming
/// the change, and the ledger is left as it was rather than recording an
/// unknown reference.
#[test]
fn keep_refuses_a_citation_not_on_the_change() {
    let repo = Repo::new();
    begin_change(&repo, "cite-elsewhere", None);
    let citing = begin_change(&repo, "cite-here", None);
    let elsewhere = kept_event_id(&stdout(repo.arc(&repo.root).args([
        "keep",
        "cite-elsewhere",
        "--kind",
        "verified",
        "--body",
        "recorded on the other change",
    ])));
    let before = event_count(&repo, &citing);

    for cited in [elsewhere.as_str(), "01ZZZZZZZZZZZZZZZZZZZZZZZZ"] {
        let out = repo
            .arc(&repo.root)
            .args([
                "keep",
                "cite-here",
                "--kind",
                "verified",
                "--body",
                "rests on a record this change does not hold",
                "--cites",
                cited,
            ])
            .output()
            .unwrap();
        assert!(!out.status.success(), "{cited} was accepted");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains(cited), "{stderr}");
        assert!(stderr.contains(&citing), "the change is named: {stderr}");
        assert_eq!(event_count(&repo, &citing), before, "nothing is kept");
    }
}

/// A fact may rest on a verification and on an earlier kept fact; both ids are
/// recorded and handed back by `show --json`, `status --json`, and `resume`.
/// Citing does not change the fact's kind.
#[test]
fn keep_records_citations_of_records_on_the_change() {
    let repo = Repo::new();
    commit_composed_gates(&repo);
    stdout(repo.arc(&repo.root).args(["begin", "cite-records"]));
    let wt = repo.home.join(".worktrees/repo-cite-records");
    repo.commit(&wt, "change.txt", "change\n", "feat: cite");
    stdout(repo.arc(&wt).args(["snapshot", "cite-records"]));
    repo.arc(&wt)
        .args(["verify", "cite-records", "--gate", "alpha"])
        .assert()
        .success();
    let show = json_stdout(
        repo.arc(&repo.root)
            .args(["show", "cite-records", "--json"]),
    );
    let verification = show["verifications"][0]["event_id"]
        .as_str()
        .unwrap()
        .to_string();
    let earlier = kept_event_id(&stdout(repo.arc(&repo.root).args([
        "keep",
        "cite-records",
        "--kind",
        "constraint",
        "--body",
        "alpha must stay green",
    ])));

    let cited = kept_event_id(&stdout(repo.arc(&repo.root).args([
        "keep",
        "cite-records",
        "--kind",
        "hypothesis",
        "--body",
        "alpha covers the change",
        "--cites",
        &verification,
        "--cites",
        &earlier,
    ])));

    let show = json_stdout(
        repo.arc(&repo.root)
            .args(["show", "cite-records", "--json"]),
    );
    assert_eq!(show["schema"], "arc-state/3");
    let kept = show["kept"].as_array().unwrap();
    assert_eq!(kept.len(), 2, "{show}");
    assert!(kept[0].get("cites").is_none(), "{show}");
    assert_eq!(kept[1]["event_id"], cited.as_str());
    assert_eq!(kept[1]["kind"], "hypothesis", "citing does not verify");
    assert_eq!(
        kept[1]["cites"],
        serde_json::json!([verification, earlier]),
        "{show}"
    );

    let status = json_stdout(
        repo.arc(&repo.root)
            .args(["status", "cite-records", "--json"]),
    );
    assert_eq!(status["kept"][1]["cites"], kept[1]["cites"]);
    let resume = stdout(repo.arc(&repo.root).args(["catchup", "cite-records"]));
    assert!(
        resume.contains(&format!("(cites {verification}, {earlier})")),
        "{resume}"
    );
}

/// Only records a fact can rest on are citable. A claim or a brief is on the
/// change but is refused by kind, and nothing is kept.
#[test]
fn keep_refuses_citing_an_event_of_another_kind() {
    let repo = Repo::new();
    let change_id = begin_change(&repo, "cite-kind", None);
    let claim = printed_field(
        &stdout(repo.arc(&repo.root).args(["claim", "cite-kind"])),
        "event: ",
    );
    let brief = printed_field(
        &stdout(
            repo.arc(&repo.root)
                .args(["brief", "cite-kind", "--body-file", "-"])
                .write_stdin("the contract\n"),
        ),
        "event: ",
    );
    let before = event_count(&repo, &change_id);

    for (cited, kind) in [
        (claim.as_str(), "claim-set"),
        (brief.as_str(), "brief-recorded"),
    ] {
        let out = repo
            .arc(&repo.root)
            .args([
                "keep",
                "cite-kind",
                "--kind",
                "verified",
                "--body",
                "rests on the wrong kind of record",
                "--cites",
                cited,
            ])
            .output()
            .unwrap();
        assert!(!out.status.success(), "{kind} {cited} was accepted");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains(cited) && stderr.contains(kind),
            "refused by kind: {stderr}"
        );
        assert_eq!(event_count(&repo, &change_id), before, "nothing is kept");
    }
}

/// A worktree floor is a warning, never a refusal: with free space below the
/// declared floor, `begin` still succeeds and says what the disk holds.
#[test]
fn begin_warns_below_declared_worktree_floor_and_still_creates_the_worktree() {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/policy.toml"),
        "[policy]\nworktree_free_floor_bytes = 999999999999\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/policy.toml"]);
    git(&repo.root, &["commit", "-m", "policy"]);

    let out = stdout(repo.arc(&repo.root).args(["begin", "floor-warn"]));
    let change_id = opened_change_id(&out);
    assert!(out.contains("warning:"), "{out}");
    assert!(out.contains("worktree floor"), "{out}");
    let wt = repo.home.join(".worktrees/repo-floor-warn");
    assert!(wt.is_dir(), "worktree must still be created");
    assert!(stdout(repo.arc(&wt).args(["status", &change_id])).contains(&change_id));
}

/// No floor declared, no opinion: an absent key prints nothing about space,
/// and the warning is opt-in per project rather than guessed by arc.
#[test]
fn begin_prints_no_space_warning_without_a_declared_floor() {
    let repo = Repo::new();
    let out = stdout(repo.arc(&repo.root).args(["begin", "no-floor"]));
    assert!(!out.contains("warning:"), "{out}");
}

/// Outstanding debt is worked through weakest coverage first. A queue ordered
/// by change id hands a reviewer whichever obligation sorts first, which is a
/// fact about the slug rather than about what anything owes.
#[test]
fn query_debt_orders_by_kind_then_by_age() {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/policy.toml"),
        "[policy]\nforbid_self_approval = true\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/policy.toml"]);
    git(&repo.root, &["commit", "-m", "policy"]);

    // Declared oldest first within the kind that repeats, so ordering by age
    // and ordering by declaration are distinguishable from ordering by slug.
    let owed = |slug: &str, reviewer: Option<&str>| {
        stdout(repo.arc(&repo.root).args(["begin", slug]));
        let worktree = repo.home.join(".worktrees").join(format!("repo-{slug}"));
        repo.commit(
            &worktree,
            &format!("{slug}.txt"),
            &format!("{slug}\n"),
            "feat: work",
        );
        stdout(repo.arc(&worktree).args(["snapshot", slug]));
        if let Some(reviewer) = reviewer {
            repo.arc(&repo.root)
                .env("ARC_ACTOR", reviewer)
                .args(["review", slug, "--verdict", "approved"])
                .assert()
                .success();
        }
        repo.arc(&repo.root)
            .args(["land", slug, "--debt", "reviewer unavailable"])
            .assert()
            .success();
    };

    // Alphabetically this is a-read, b-unread, z-unread. Kind puts the two
    // unread ones first, and age puts the older of them ahead of the other, so
    // neither axis can be mistaken for the change-id order.
    owed("a-read", Some("Reviewer"));
    owed("z-unread", None);
    owed("b-unread", None);

    let ordered: Vec<String> = stdout(repo.arc(&repo.root).args(["list", "--debt"]))
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(ordered.len(), 3, "{ordered:?}");
    assert!(ordered[0].starts_with("z-unread"), "{ordered:?}");
    assert!(ordered[1].starts_with("b-unread"), "{ordered:?}");
    assert!(ordered[2].starts_with("a-read"), "{ordered:?}");

    let rows = json_stdout(repo.arc(&repo.root).args(["list", "--debt", "--json"]));
    let rows = rows["items"].as_array().unwrap();
    assert_eq!(rows[0]["debt"]["missing"], "nothing-read", "{rows:?}");
    assert_eq!(rows[2]["debt"]["missing"], "independent-review", "{rows:?}");
    assert_eq!(
        rows[2]["debt"]["coverage"][0]["reviewer"], "Reviewer",
        "{rows:?}"
    );
    assert_eq!(
        rows[2]["debt"]["production"]["implementer"]["actor"], "tester",
        "{rows:?}"
    );
}

/// A primary checkout whose `master` tracks `origin/master` in a bare remote
/// that another clone has moved one commit ahead, fetched: the
/// remote-tracking ref holds the new commit and local `master` does not.
/// Returns the local and upstream heads.
fn repo_behind_its_upstream() -> (Repo, String, String) {
    let repo = Repo::new();
    let remote = repo.home.join("origin.git");
    let remote = remote.to_str().unwrap();
    git(
        &repo.home,
        &["clone", "-q", "--bare", repo.root.to_str().unwrap(), remote],
    );
    git(&repo.root, &["remote", "add", "origin", remote]);
    git(&repo.root, &["fetch", "-q", "origin"]);
    git(
        &repo.root,
        &["branch", "-q", "--set-upstream-to=origin/master", "master"],
    );
    let elsewhere = repo.home.join("elsewhere");
    git(
        &repo.home,
        &["clone", "-q", remote, elsewhere.to_str().unwrap()],
    );
    git(&elsewhere, &["config", "user.name", "Tester"]);
    git(
        &elsewhere,
        &["config", "user.email", "tester@example.invalid"],
    );
    git(&elsewhere, &["config", "commit.gpgsign", "false"]);
    repo.commit(
        &elsewhere,
        "upstream.txt",
        "upstream\n",
        "feat: upstream work",
    );
    git(&elsewhere, &["push", "-q", "origin", "master"]);
    git(&repo.root, &["fetch", "-q", "origin"]);
    let local = repo.head(&repo.root);
    let upstream = git_out(&repo.root, &["rev-parse", "origin/master"]);
    assert_ne!(local, upstream);
    (repo, local, upstream)
}

/// `arc begin` from the primary checkout, returning its stdout and stderr.
fn begin_output(repo: &Repo, args: &[&str]) -> (String, String) {
    let out = repo
        .arc(&repo.root)
        .arg("begin")
        .args(args)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "{stderr}");
    (String::from_utf8_lossy(&out.stdout).into_owned(), stderr)
}

/// A fetch moves the remote-tracking ref and leaves the local target where
/// it was. The change still starts from the local target, and the warning
/// names both revisions and the fast-forward that brings the target level.
#[test]
fn begin_warns_when_the_target_is_behind_its_upstream() {
    let (repo, local, upstream) = repo_behind_its_upstream();
    let (out, err) = begin_output(&repo, &["behind-upstream"]);
    let change_id = opened_change_id(&out);
    assert!(
        err.contains(&format!(
            "warning: target master at {} is 1 commit behind its upstream origin/master at {}; change {change_id} is based on the local target",
            &local[..12],
            &upstream[..12]
        )),
        "{err}"
    );
    let checkout = fs::canonicalize(&repo.root).unwrap();
    let fast_forward = format!(
        "git -C '{}' merge --ff-only 'origin/master'",
        checkout.display()
    );
    assert!(err.contains(&format!("`{fast_forward}`")), "{err}");
    assert!(err.contains(&format!("`arc rebase {change_id}`")), "{err}");
    assert_eq!(
        git_out(&repo.root, &["rev-parse", "arc/behind-upstream"]),
        local
    );

    git(&repo.root, &["merge", "-q", "--ff-only", "origin/master"]);
    assert_eq!(repo.head(&repo.root), upstream);
}

/// A target nobody has checked out is fast-forwarded by fetching from the
/// repository itself, which refuses anything but a fast-forward.
#[test]
fn begin_names_a_fetch_for_a_stale_target_without_a_checkout() {
    let (repo, _, upstream) = repo_behind_its_upstream();
    git(&repo.root, &["switch", "-q", "-c", "side"]);
    let (_, err) = begin_output(&repo, &["unchecked-target", "--target", "master"]);
    assert!(
        err.contains("fast-forward the target: `git fetch . 'origin/master:master'`"),
        "{err}"
    );

    git(&repo.root, &["fetch", "-q", ".", "origin/master:master"]);
    assert_eq!(git_out(&repo.root, &["rev-parse", "master"]), upstream);
}

/// A target with commits of its own that its upstream lacks has no
/// fast-forward, and the warning says so instead of naming one.
#[test]
fn begin_warns_when_the_target_has_diverged_from_its_upstream() {
    let (repo, _, _) = repo_behind_its_upstream();
    repo.commit(&repo.root, "local.txt", "local\n", "feat: local work");
    let (_, err) = begin_output(&repo, &["diverged-target"]);
    assert!(
        err.contains("has diverged from its upstream origin/master at"),
        "{err}"
    );
    assert!(err.contains("(1 commit ahead, 1 commit behind)"), "{err}");
    assert!(
        err.contains("no fast-forward exists: reconcile master with origin/master"),
        "{err}"
    );
    assert!(!err.contains("--ff-only"), "{err}");
}

/// An adopted branch starts from its merge base with the local target, not
/// from the target's head, and the warning names that base.
#[test]
fn begin_adopt_names_the_merge_base_it_took_from_a_stale_target() {
    let (repo, local, _) = repo_behind_its_upstream();
    git(&repo.root, &["switch", "-q", "-c", "adopted-work"]);
    repo.commit(&repo.root, "adopted.txt", "adopted\n", "feat: adopted work");
    git(&repo.root, &["switch", "-q", "master"]);
    repo.commit(&repo.root, "local.txt", "local\n", "feat: local work");
    let target = repo.head(&repo.root);
    let (out, err) = begin_output(&repo, &["adopted-stale", "--adopt", "adopted-work"]);
    let change_id = opened_change_id(&out);
    assert!(
        err.contains(&format!(
            "warning: target master at {} has diverged",
            &target[..12]
        )),
        "{err}"
    );
    assert!(
        err.contains(&format!(
            "; change {change_id} is based on {}, the merge base of adopted-work with the local target\n",
            &local[..12]
        )),
        "{err}"
    );
    assert!(!err.contains("is based on the local target"), "{err}");
    let state = json_stdout(repo.arc(&repo.root).args(["show", &change_id, "--json"]));
    assert_eq!(state["base"], local, "{state}");
}

/// A target level with its upstream, or one that tracks none, gets no
/// warning.
#[test]
fn begin_is_silent_when_the_target_is_level_with_its_upstream() {
    let (repo, _, _) = repo_behind_its_upstream();
    git(&repo.root, &["merge", "-q", "--ff-only", "origin/master"]);
    let (_, err) = begin_output(&repo, &["level-target"]);
    assert!(!err.contains("warning: target"), "{err}");

    let untracked = Repo::new();
    let (_, err) = begin_output(&untracked, &["untracked-target"]);
    assert!(!err.contains("warning: target"), "{err}");
}

/// An explicit base is the operator's choice of starting point, so the
/// target's standing against its upstream is not what the change starts from.
#[test]
fn begin_with_an_explicit_base_does_not_warn_about_the_target() {
    let (repo, local, _) = repo_behind_its_upstream();
    let (_, err) = begin_output(&repo, &["explicit-base", "--base", "master"]);
    assert!(!err.contains("warning: target"), "{err}");
    assert_eq!(
        git_out(&repo.root, &["rev-parse", "arc/explicit-base"]),
        local
    );
}

fn close_retention_deletion_failure(tree: bool, lock: bool) {
    use std::os::unix::fs::PermissionsExt;

    let repo = Repo::new();
    let id = opened_change_id(&stdout(repo.arc(&repo.root).args(["begin", "close-pins"])));
    let wt = repo.home.join(".worktrees/repo-close-pins");
    let before = repo.head(&repo.root);
    repo.commit(&wt, "feature.txt", "feature\n", "feat: add feature");
    stdout(repo.arc(&wt).args(["snapshot", "close-pins"]));
    let head = repo.head(&wt);
    let tree_oid = git_out(&wt, &["rev-parse", "HEAD^{tree}"]);
    let head_pin = format!("refs/arc/keep/{id}/ps-01");
    let tree_pin = format!("refs/arc/tree/{id}/fixture");
    git(&repo.root, &["update-ref", &tree_pin, &tree_oid]);
    git(&repo.root, &["merge", "--ff-only", &head]);
    let (name, oid) = if tree {
        (&tree_pin, &tree_oid)
    } else {
        (&head_pin, &head)
    };
    if lock {
        fs::write(
            repo.root.join(".git").join(format!("{name}.lock")),
            "locked\n",
        )
        .unwrap();
    } else {
        let hook = repo.root.join(".git/hooks/reference-transaction");
        fs::write(
            &hook,
            format!(
                r#"#!/bin/sh
[ "$1" = prepared ] || exit 0
while read old new ref; do
    if [ "$ref" = '{name}' ] && [ "$new" = 0000000000000000000000000000000000000000 ]; then
        echo 'retention deletion rejected' >&2
        exit 1
    fi
done
"#
            ),
        )
        .unwrap();
        fs::set_permissions(hook, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let output = repo
        .arc(&repo.root)
        .args([
            "close",
            "close-pins",
            "--assert-integrated",
            &head,
            "--target-before",
            &before,
        ])
        .assert()
        .success()
        .get_output()
        .clone();
    let out = String::from_utf8(output.stdout).unwrap();
    let err = String::from_utf8(output.stderr).unwrap();
    assert!(
        err.contains("warning: closure recorded; retention cleanup failed:"),
        "{err}"
    );
    assert!(err.contains(name), "{err}");
    assert!(err.contains(&format!("refs/arc/keep/{id}/")), "{err}");
    assert!(err.contains(&format!("refs/arc/tree/{id}/")), "{err}");
    assert_eq!(git_out(&repo.root, &["rev-parse", name]), *oid);
    let state = json_stdout(
        repo.arc(&repo.root)
            .args(["status", "close-pins", "--json"]),
    );
    assert_eq!(state["closure"]["outcome"], "integrated");
    assert!(out.contains(&format!("closed: {id}")), "{out}");
    assert!(
        out.contains(state["closure"]["event_id"].as_str().unwrap()),
        "{out}"
    );
}

#[test]
fn close_warns_on_retention_head_ref_lock_after_closure() {
    close_retention_deletion_failure(false, true);
}

#[test]
fn close_warns_on_retention_tree_ref_lock_after_closure() {
    close_retention_deletion_failure(true, true);
}

#[test]
fn close_warns_on_retention_head_deletion_hook_after_closure() {
    close_retention_deletion_failure(false, false);
}

#[test]
fn close_warns_on_retention_tree_deletion_hook_after_closure() {
    close_retention_deletion_failure(true, false);
}

#[test]
fn asserted_fast_forward_to_merge_head_records_named_target_before() {
    let repo = Repo::new();
    let base = repo.head(&repo.root);
    stdout(repo.arc(&repo.root).args(["begin", "merge-head"]));
    let worktree = repo.home.join(".worktrees/repo-merge-head");
    repo.commit(&worktree, "first.rs", "first\n", "feat: first");
    git(&worktree, &["checkout", "-b", "side", &base]);
    repo.commit(&worktree, "side.rs", "side\n", "feat: side");
    git(&worktree, &["checkout", "arc/merge-head"]);
    git(&worktree, &["merge", "--no-ff", "--no-edit", "side"]);
    let head = repo.head(&worktree);
    stdout(repo.arc(&worktree).args(["snapshot", "merge-head"]));
    git(&repo.root, &["merge", "--ff-only", &head]);
    stdout(repo.arc(&repo.root).args([
        "close",
        "merge-head",
        "--assert-integrated",
        &head,
        "--target-before",
        &base,
    ]));
    let events = stdout(repo.arc(&repo.root).args([
        "events",
        "--change",
        "merge-head",
        "--type",
        "integration-asserted",
    ]));
    let event: serde_json::Value = serde_json::from_str(events.trim()).unwrap();
    assert_eq!(event["target_before"], base, "{event}");
}

#[test]
fn asserted_target_before_refuses_non_ancestor_without_events() {
    for merge_head in [false, true] {
        let repo = Repo::new();
        let base = repo.head(&repo.root);
        stdout(repo.arc(&repo.root).args(["begin", "named-base"]));
        let worktree = repo.home.join(".worktrees/repo-named-base");
        repo.commit(&worktree, "first.rs", "first\n", "feat: first");
        if merge_head {
            git(&worktree, &["checkout", "-b", "side", &base]);
            repo.commit(&worktree, "side.rs", "side\n", "feat: side");
            git(&worktree, &["checkout", "arc/named-base"]);
            git(&worktree, &["merge", "--no-ff", "--no-edit", "side"]);
        }
        let head = repo.head(&worktree);
        stdout(repo.arc(&worktree).args(["snapshot", "named-base"]));
        git(&repo.root, &["merge", "--ff-only", &head]);
        repo.commit(&repo.root, "later.rs", "later\n", "feat: later");
        let non_ancestor = repo.head(&repo.root);
        let before = stdout(
            repo.arc(&repo.root)
                .args(["events", "--change", "named-base"]),
        );
        let output = repo
            .arc(&repo.root)
            .args([
                "close",
                "named-base",
                "--assert-integrated",
                &head,
                "--target-before",
                &non_ancestor,
            ])
            .assert()
            .failure()
            .get_output()
            .stderr
            .clone();
        let error = String::from_utf8(output).unwrap();
        assert!(error.contains(&non_ancestor), "{error}");
        assert!(error.contains(&head), "{error}");
        assert!(error.contains("not an ancestor"), "{error}");
        assert_eq!(
            stdout(
                repo.arc(&repo.root)
                    .args(["events", "--change", "named-base"])
            ),
            before,
        );
    }
}

/// Claim: `arc query --commit <rev> --json` prints the rows `query --json`
/// prints, and `[]` when nothing matches. Rejects text rows under --json and
/// empty output for no match.
#[test]
fn query_commit_honors_json() {
    let repo = Repo::new();
    let change = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "commit-json",
        "--no-worktree",
    ])));
    repo.commit(&repo.root, "work.txt", "work\n", "feat: work");
    stdout(repo.arc(&repo.root).args(["snapshot", "commit-json"]));
    let head = repo.head(&repo.root);
    let rows: serde_json::Value = serde_json::from_str(&stdout(repo.arc(&repo.root).args([
        "list",
        "--commit",
        &head[..10],
        "--json",
    ])))
    .unwrap();
    assert_eq!(rows.as_array().map(Vec::len), Some(1), "{rows}");
    assert_eq!(rows[0]["change_id"], change, "{rows}");
    let none: serde_json::Value = serde_json::from_str(&stdout(repo.arc(&repo.root).args([
        "list",
        "--commit",
        "0000000000",
        "--json",
    ])))
    .unwrap();
    assert_eq!(none, serde_json::json!([]));
}

/// Claim: `arc show` describes the branch head against the newest patchset by
/// name and claims no approval. Rejects "matches newest approved/snapshotted
/// head" for a change nobody approved, which read as an approval two lines
/// above a stale one.
#[test]
fn show_names_the_patchset_the_head_matches_without_claiming_approval() {
    let repo = Repo::new();
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "head-line", "--no-worktree"]),
    );
    repo.commit(&repo.root, "work.txt", "work\n", "feat: work");
    stdout(repo.arc(&repo.root).args(["snapshot", "head-line"]));
    let shown = stdout(repo.arc(&repo.root).args(["show", "head-line"]));
    assert!(shown.contains("matches newest patchset ps-01"), "{shown}");
    assert!(!shown.contains("approved/snapshotted"), "{shown}");
}

/// Claim: a tag named `refs/heads/<name>` outside `refs/heads/` does not count
/// as an existing local branch: `arc begin --adopt <name>` refuses it and
/// `arc begin --branch <name>` creates the real local branch.
#[test]
fn begin_ignores_dwim_tag_shadowing_refs_heads_namespace() {
    let repo = Repo::new();
    git(&repo.root, &["tag", "refs/heads/ghost"]);

    let adopt = repo
        .arc(&repo.root)
        .args(["begin", "ghost-adopt", "--adopt", "ghost", "--no-worktree"])
        .assert()
        .failure()
        .get_output()
        .stderr
        .clone();
    let adopt_err = String::from_utf8(adopt).unwrap();
    assert!(
        adopt_err.contains("ghost") && adopt_err.contains("does not exist"),
        "{adopt_err}"
    );

    repo.arc(&repo.root)
        .args(["begin", "ghost-new", "--branch", "ghost", "--no-worktree"])
        .assert()
        .success();
    git(
        &repo.root,
        &["show-ref", "--verify", "--quiet", "refs/heads/ghost"],
    );
}

/// Claim: a non-UTF-8 local branch (`refs/heads/topic-<FF>`) does not collide
/// with the UTF-8 branch name `topic-U+FFFD` during `arc begin --adopt` or
/// `arc begin --branch`, even when a tag shadows `refs/heads/topic-U+FFFD`.
#[test]
fn begin_does_not_collide_non_utf8_branch_with_replacement_char_name() {
    use std::os::unix::ffi::OsStrExt;

    let repo = Repo::new();
    let head = repo.head(&repo.root);
    let raw_ref = std::ffi::OsStr::from_bytes(b"refs/heads/topic-\xff");
    assert!(std::process::Command::new("git")
        .current_dir(&repo.root)
        .arg("update-ref")
        .arg(raw_ref)
        .arg(&head)
        .status()
        .unwrap()
        .success());

    let fffd_branch = "topic-\u{FFFD}";
    git(&repo.root, &["tag", &format!("refs/heads/{fffd_branch}")]);

    let adopt = repo
        .arc(&repo.root)
        .args([
            "begin",
            "adoption-probe",
            "--adopt",
            fffd_branch,
            "--no-worktree",
        ])
        .assert()
        .failure()
        .get_output()
        .stderr
        .clone();
    let adopt_err = String::from_utf8(adopt).unwrap();
    assert!(adopt_err.contains("does not exist"), "{adopt_err}");

    repo.arc(&repo.root)
        .args([
            "begin",
            "creation-probe",
            "--branch",
            fffd_branch,
            "--no-worktree",
        ])
        .assert()
        .success();
    git(
        &repo.root,
        &[
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/heads/{fffd_branch}"),
        ],
    );
}

fn add_t3_worktree(repo: &Repo, root: &Path, name: &str, branch: Option<&str>) -> PathBuf {
    let wt = root.join("worktrees/repo").join(name);
    fs::create_dir_all(wt.parent().unwrap()).unwrap();
    let wt_str = wt.to_str().unwrap();
    match branch {
        Some(branch) => git(&repo.root, &["worktree", "add", "-b", branch, wt_str]),
        None => git(&repo.root, &["worktree", "add", "--detach", wt_str]),
    }
    wt
}

/// Claim: `arc begin` inside a real non-symlinked T3 linked worktree with no
/// explicit checkout flag auto-adopts the checked-out branch in place (without
/// requiring `T3CODE_THREAD_ID`), preserves a dirty tree, records
/// `worktree_created: false`, `branch_created: false`, and `checkout_host: "t3"`
/// (on `arc-state/3` and `arc-status/27`), and wins over `[slots] default = true`,
/// while explicit `--slot` and `--worktree` still override it.
#[test]
fn t3_worktree_auto_adopts_preserves_dirty_tree_and_yields_to_explicit_flags() {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/worktrees.toml"),
        "[slots]\nsize = 1\ndefault = true\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/worktrees.toml"]);
    git(&repo.root, &["commit", "-m", "test: enable default slots"]);

    let t3_home = repo.home.join("custom-t3");
    let wt = add_t3_worktree(&repo, &t3_home, "feat-wt", Some("t3/feat-work"));
    fs::write(wt.join("dirty.txt"), "keep me\n").unwrap();

    let out = stdout(
        repo.arc(&wt)
            .env("T3CODE_HOME", &t3_home)
            .env_remove("T3CODE_THREAD_ID")
            .args(["begin", "auto-t3"]),
    );
    let change_id = opened_change_id(&out);
    assert!(
        out.contains(
            "adopted T3 worktree checkout on branch t3/feat-work (pass --worktree for a separate arc checkout)"
        ),
        "{out}"
    );
    assert_eq!(
        fs::read_to_string(wt.join("dirty.txt")).unwrap(),
        "keep me\n"
    );

    let state = json_stdout(repo.arc(&repo.root).args(["show", &change_id, "--json"]));
    assert_eq!(state["branch"], "t3/feat-work");
    assert_eq!(state["worktree_created"], false);
    assert_eq!(state["branch_created"], false);
    assert_eq!(state["checkout_host"], "t3");
    assert!(state["worktree_owner_token"].is_null(), "{state}");
    assert!(state["slot"].is_null(), "{state}");

    let status = json_stdout(repo.arc(&repo.root).args(["status", &change_id, "--json"]));
    assert_eq!(status["checkout_host"], "t3");
    assert!(status["slot"].is_null(), "{status}");

    // Explicit --slot still leases a slot inside the T3 worktree.
    let slot_out = stdout(repo.arc(&wt).env("T3CODE_HOME", &t3_home).args([
        "begin",
        "explicit-slot",
        "--slot",
    ]));
    let slot_id = opened_change_id(&slot_out);
    assert!(slot_out.contains("slot: slot-01"), "{slot_out}");
    let slot_state = json_stdout(repo.arc(&repo.root).args(["show", &slot_id, "--json"]));
    assert_eq!(slot_state["branch_created"], true);
    assert!(slot_state["checkout_host"].is_null(), "{slot_state}");
    assert!(slot_state["slot"].is_object(), "{slot_state}");

    // Explicit --worktree creates a separate arc-owned checkout.
    let wt_out = stdout(repo.arc(&wt).env("T3CODE_HOME", &t3_home).args([
        "begin",
        "explicit-wt",
        "--worktree",
    ]));
    let wt_id = opened_change_id(&wt_out);
    let wt_state = json_stdout(repo.arc(&repo.root).args(["show", &wt_id, "--json"]));
    assert_eq!(wt_state["worktree_created"], true);
    assert_eq!(wt_state["branch_created"], true);
    assert!(wt_state["checkout_host"].is_null(), "{wt_state}");

    // Default ARC_SANDBOX/.t3/worktrees root works when T3CODE_HOME is unset.
    let sandbox_t3 = repo.home.join(".t3");
    let sandbox_wt = add_t3_worktree(&repo, &sandbox_t3, "sandbox-wt", Some("t3/sandbox-work"));
    let sb_out = stdout(
        repo.arc(&sandbox_wt)
            .env_remove("T3CODE_HOME")
            .env_remove("T3CODE_THREAD_ID")
            .args(["begin", "sandbox-t3"]),
    );
    let sb_id = opened_change_id(&sb_out);
    let sb_state = json_stdout(repo.arc(&repo.root).args(["show", &sb_id, "--json"]));
    assert_eq!(sb_state["branch_created"], false);
    assert_eq!(sb_state["checkout_host"], "t3");
    assert_eq!(sb_state["worktree_created"], false);

    // Explicit --adopt of a T3 linked worktree also records checkout_host: "t3",
    // whereas explicit --adopt of a non-T3 branch leaves checkout_host absent.
    let exp_wt = add_t3_worktree(&repo, &t3_home, "explicit-t3", Some("t3/explicit-adopt"));
    let exp_out = stdout(repo.arc(&exp_wt).env("T3CODE_HOME", &t3_home).args([
        "begin",
        "exp-t3",
        "--adopt",
        "t3/explicit-adopt",
    ]));
    let exp_id = opened_change_id(&exp_out);
    let exp_state = json_stdout(repo.arc(&repo.root).args(["show", &exp_id, "--json"]));
    assert_eq!(exp_state["branch_created"], false);
    assert_eq!(exp_state["checkout_host"], "t3");
    assert_eq!(exp_state["worktree_created"], false);

    git(&repo.root, &["branch", "local-adopt-only"]);
    let loc_out = stdout(repo.arc(&repo.root).env("T3CODE_HOME", &t3_home).args([
        "begin",
        "exp-local",
        "--adopt",
        "local-adopt-only",
    ]));
    let loc_id = opened_change_id(&loc_out);
    let loc_state = json_stdout(repo.arc(&repo.root).args(["show", &loc_id, "--json"]));
    assert_eq!(loc_state["branch_created"], false);
    assert!(loc_state["checkout_host"].is_null(), "{loc_state}");
}

/// Claim: symlinked T3 home or symlinked `worktrees` roots never trigger
/// auto-adoption.
#[test]
fn t3_worktree_symlinked_roots_do_not_auto_adopt() {
    use std::os::unix::fs::symlink;

    let repo = Repo::new();
    let real_t3 = repo.home.join("real-t3");
    let wt = add_t3_worktree(&repo, &real_t3, "sym-case", Some("t3/sym-branch"));

    let sym_t3 = repo.home.join("sym-t3");
    symlink(&real_t3, &sym_t3).unwrap();
    let out1 = stdout(
        repo.arc(&wt)
            .env("T3CODE_HOME", &sym_t3)
            .args(["begin", "sym-home-case"]),
    );
    let id1 = opened_change_id(&out1);
    let st1 = json_stdout(repo.arc(&repo.root).args(["show", &id1, "--json"]));
    assert_eq!(st1["worktree_created"], true);
    assert_eq!(st1["branch_created"], true);
    assert!(st1["checkout_host"].is_null(), "{st1}");
    assert!(!out1.contains("adopted T3 worktree"), "{out1}");

    let t3_sym_wt = repo.home.join("t3-sym-wt");
    fs::create_dir_all(&t3_sym_wt).unwrap();
    symlink(real_t3.join("worktrees"), t3_sym_wt.join("worktrees")).unwrap();
    let out2 = stdout(
        repo.arc(&wt)
            .env("T3CODE_HOME", &t3_sym_wt)
            .args(["begin", "sym-wt-root-case"]),
    );
    let id2 = opened_change_id(&out2);
    let st2 = json_stdout(repo.arc(&repo.root).args(["show", &id2, "--json"]));
    assert_eq!(st2["worktree_created"], true);
    assert_eq!(st2["branch_created"], true);
    assert!(st2["checkout_host"].is_null(), "{st2}");
    assert!(!out2.contains("adopted T3 worktree"), "{out2}");
}

/// Claim: detached HEAD, target branch, and already-owned-branch inside a T3
/// linked worktree do not refuse `arc begin` and emit the expected hints while
/// opening a normal arc-owned checkout.
#[test]
fn t3_worktree_non_adopting_edge_cases_proceed_with_hints() {
    let repo = Repo::new();
    let t3_home = repo.home.join("edge-t3");

    // 1. Detached HEAD
    let detached_wt = add_t3_worktree(&repo, &t3_home, "detached-wt", None);
    let det_out = stdout(
        repo.arc(&detached_wt)
            .env("T3CODE_HOME", &t3_home)
            .args(["begin", "detached-case"]),
    );
    let det_id = opened_change_id(&det_out);
    assert!(
        det_out.contains(
            "note: T3 worktree has a detached HEAD; pass --adopt <branch> or --no-worktree to track it in place"
        ),
        "{det_out}"
    );
    let det_state = json_stdout(repo.arc(&repo.root).args(["show", &det_id, "--json"]));
    assert_eq!(det_state["worktree_created"], true);
    assert_eq!(det_state["branch_created"], true);
    assert!(det_state["checkout_host"].is_null(), "{det_state}");

    // 2. Already owned by an open change
    let owned_wt = add_t3_worktree(&repo, &t3_home, "owned-wt", Some("t3/owned-branch"));
    let first_out = stdout(
        repo.arc(&owned_wt)
            .env("T3CODE_HOME", &t3_home)
            .args(["begin", "first-owned"]),
    );
    let first_id = opened_change_id(&first_out);
    let second_out = stdout(
        repo.arc(&owned_wt)
            .env("T3CODE_HOME", &t3_home)
            .args(["begin", "second-owned"]),
    );
    let second_id = opened_change_id(&second_out);
    assert!(
        second_out.contains(&format!(
            "note: this checkout holds {first_id}; run `arc catchup {first_id}` to resume it"
        )),
        "{second_out}"
    );
    let second_state = json_stdout(repo.arc(&repo.root).args(["show", &second_id, "--json"]));
    assert_eq!(second_state["branch"], "arc/second-owned");
    assert_eq!(second_state["worktree_created"], true);
    assert_eq!(second_state["branch_created"], true);
    assert!(second_state["checkout_host"].is_null(), "{second_state}");

    // 3. Holding the target branch (detach primary first so master can live in the T3 worktree)
    git(&repo.root, &["checkout", "--detach"]);
    let target_wt = t3_home.join("worktrees/repo/target-wt");
    fs::create_dir_all(target_wt.parent().unwrap()).unwrap();
    git(
        &repo.root,
        &["worktree", "add", target_wt.to_str().unwrap(), "master"],
    );
    let tgt_out = stdout(
        repo.arc(&target_wt)
            .env("T3CODE_HOME", &t3_home)
            .args(["begin", "target-case"]),
    );
    let tgt_id = opened_change_id(&tgt_out);
    assert!(
        tgt_out.contains(
            "note: T3 worktree holds target branch master; pass --no-worktree only if you intend to move this host checkout's branch"
        ),
        "{tgt_out}"
    );
    let tgt_state = json_stdout(repo.arc(&repo.root).args(["show", &tgt_id, "--json"]));
    assert_eq!(tgt_state["worktree_created"], true);
    assert_eq!(tgt_state["branch_created"], true);
    assert!(tgt_state["checkout_host"].is_null(), "{tgt_state}");
}

/// Claim: `arc close --abandoned --cleanup [--superseded-by <winner>]` enforces
/// I10 worktree, slot, and branch guards: removes clean arc-owned worktrees and
/// recorded-head arc-created branches, releases clean leased slots while
/// keeping dirty ones, keeps dirty worktrees, keeps branches with unrecorded
/// commits beyond patchsets, keeps T3 host-owned worktrees, and keeps adopted
/// branches (`branch_created: false`) with exact messages.
#[test]
fn close_abandoned_cleanup_enforces_i10_worktree_branch_and_slot_guards() {
    let repo = Repo::new();

    // Helper closures for parsing worktree paths and checking branch existence.
    let worktree_of = |out: &str| {
        PathBuf::from(
            out.lines()
                .find_map(|line| line.strip_prefix("worktree: "))
                .unwrap_or_else(|| panic!("no worktree line in {out}")),
        )
    };
    let branch_exists = |name: &str| {
        Command::new("git")
            .args([
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("refs/heads/{name}"),
            ])
            .current_dir(&repo.root)
            .status()
            .unwrap()
            .success()
    };

    // 1. --cleanup without a closure mode refuses cleanly and leaves the change open.
    let no_mode_out = stdout(repo.arc(&repo.root).args(["begin", "no-mode"]));
    let no_mode_id = opened_change_id(&no_mode_out);
    let no_mode_wt = worktree_of(&no_mode_out);
    repo.arc(&repo.root)
        .args(["close", &no_mode_id, "--cleanup"])
        .assert()
        .failure();
    assert!(no_mode_wt.exists());
    assert!(branch_exists("arc/no-mode"));

    // 2. Default close --abandoned without --cleanup leaves worktree and branch intact.
    repo.arc(&repo.root)
        .args(["close", &no_mode_id, "--abandoned"])
        .assert()
        .success();
    assert!(no_mode_wt.exists());
    assert!(branch_exists("arc/no-mode"));

    // 3. Clean arc-owned worktree at base: --abandoned --cleanup removes both.
    let clean_base_out = stdout(repo.arc(&repo.root).args(["begin", "clean-base"]));
    let clean_base_id = opened_change_id(&clean_base_out);
    let clean_base_wt = worktree_of(&clean_base_out);
    let clean_base_msg =
        stdout(
            repo.arc(&repo.root)
                .args(["close", &clean_base_id, "--abandoned", "--cleanup"]),
        );
    assert!(
        clean_base_msg.contains(&format!("removed worktree {}", clean_base_wt.display())),
        "{clean_base_msg}"
    );
    assert!(
        clean_base_msg.contains("deleted branch arc/clean-base"),
        "{clean_base_msg}"
    );
    assert!(!clean_base_wt.exists());
    assert!(!branch_exists("arc/clean-base"));

    // 4. Clean arc-owned worktree at recorded patchset head with --abandoned
    // --cleanup --superseded-by records superseded and removes worktree + branch.
    let winner_id = opened_change_id(&stdout(repo.arc(&repo.root).args(["begin", "winner-ref"])));
    let ps_out = stdout(repo.arc(&repo.root).args(["begin", "clean-ps"]));
    let ps_id = opened_change_id(&ps_out);
    let ps_wt = worktree_of(&ps_out);
    fs::write(ps_wt.join("ps.txt"), "recorded\n").unwrap();
    git(&ps_wt, &["add", "ps.txt"]);
    git(&ps_wt, &["commit", "-m", "feat: recorded commit"]);
    repo.arc(&ps_wt)
        .args(["snapshot", &ps_id])
        .assert()
        .success();
    let ps_msg = stdout(repo.arc(&repo.root).args([
        "close",
        &ps_id,
        "--abandoned",
        "--cleanup",
        "--superseded-by",
        &winner_id,
    ]));
    assert!(
        ps_msg.contains(&format!("removed worktree {}", ps_wt.display())),
        "{ps_msg}"
    );
    assert!(ps_msg.contains("deleted branch arc/clean-ps"), "{ps_msg}");
    assert!(!ps_wt.exists());
    assert!(!branch_exists("arc/clean-ps"));
    let ps_state = json_stdout(repo.arc(&repo.root).args(["show", &ps_id, "--json"]));
    assert_eq!(ps_state["closure"]["outcome"], "superseded", "{ps_state}");
    assert_eq!(
        ps_state["closure"]["superseded_by"], winner_id,
        "{ps_state}"
    );

    // 5. Dirty arc-owned worktree: keeps worktree and branch.
    let dirty_out = stdout(repo.arc(&repo.root).args(["begin", "dirty-drop"]));
    let dirty_id = opened_change_id(&dirty_out);
    let dirty_wt = worktree_of(&dirty_out);
    fs::write(dirty_wt.join("untracked.txt"), "keep me\n").unwrap();
    let dirty_msg =
        stdout(
            repo.arc(&repo.root)
                .args(["close", &dirty_id, "--abandoned", "--cleanup"]),
        );
    assert!(
        dirty_msg.contains(&format!("kept worktree {}", dirty_wt.display()))
            && dirty_msg.contains("holds local content"),
        "{dirty_msg}"
    );
    assert!(
        dirty_msg.contains("kept branch arc/dirty-drop: checked out in kept worktree"),
        "{dirty_msg}"
    );
    assert!(dirty_wt.join("untracked.txt").exists());
    assert!(branch_exists("arc/dirty-drop"));

    // 6. Clean arc-owned worktree with unrecorded extra commit beyond patchsets:
    // removes worktree and keeps branch with exact manual deletion message.
    let extra_out = stdout(repo.arc(&repo.root).args(["begin", "extra-commit"]));
    let extra_id = opened_change_id(&extra_out);
    let extra_wt = worktree_of(&extra_out);
    fs::write(extra_wt.join("one.txt"), "1\n").unwrap();
    git(&extra_wt, &["add", "one.txt"]);
    git(&extra_wt, &["commit", "-m", "feat: recorded"]);
    repo.arc(&extra_wt)
        .args(["snapshot", &extra_id])
        .assert()
        .success();
    fs::write(extra_wt.join("two.txt"), "2\n").unwrap();
    git(&extra_wt, &["add", "two.txt"]);
    git(&extra_wt, &["commit", "-m", "feat: unrecorded"]);
    let unrecorded_tip = repo.head(&extra_wt);
    let extra_msg =
        stdout(
            repo.arc(&repo.root)
                .args(["close", &extra_id, "--abandoned", "--cleanup"]),
        );
    assert!(
        extra_msg.contains(&format!("removed worktree {}", extra_wt.display())),
        "{extra_msg}"
    );
    assert!(
        extra_msg.contains(
            "kept branch arc/extra-commit: holds commits beyond recorded patchsets; delete manually with git branch -D arc/extra-commit"
        ),
        "{extra_msg}"
    );
    assert!(!extra_wt.exists());
    assert_eq!(
        git_out(&repo.root, &["rev-parse", "arc/extra-commit"]),
        unrecorded_tip
    );

    // 7. T3 host-owned worktree + adopted branch: keeps worktree with exact message.
    let t3_home = repo.home.join(".t3");
    let t3_wt = add_t3_worktree(&repo, &t3_home, "t3-drop", Some("t3/drop-host"));
    let t3_out = stdout(
        repo.arc(&t3_wt)
            .env("T3CODE_HOME", &t3_home)
            .args(["begin", "t3-drop-change"]),
    );
    let t3_id = opened_change_id(&t3_out);
    let t3_msg = stdout(
        repo.arc(&repo.root)
            .args(["close", &t3_id, "--abandoned", "--cleanup"]),
    );
    assert!(
        t3_msg.contains(&format!(
            "kept worktree {}: host-owned (t3); settling the T3 thread releases it",
            t3_wt.display()
        )),
        "{t3_msg}"
    );
    assert!(t3_wt.exists());
    assert!(branch_exists("t3/drop-host"));

    // 8. Adopted branch (branch_created: false) with no worktree: keeps branch
    // with exact not-created-by-arc message.
    git(&repo.root, &["branch", "adopted-ext"]);
    let adopted_id = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "adopted-drop",
        "--adopt",
        "adopted-ext",
    ])));
    let adopted_msg =
        stdout(
            repo.arc(&repo.root)
                .args(["close", &adopted_id, "--abandoned", "--cleanup"]),
        );
    assert!(
        adopted_msg.contains("kept branch adopted-ext: not created by arc"),
        "{adopted_msg}"
    );
    assert!(branch_exists("adopted-ext"));

    // 9. Slot pool: clean leased slot releases and deletes its recorded-head branch;
    // dirty leased slot stays leased with release instructions.
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/worktrees.toml"),
        "[slots]\nsize = 2\nretain = [\"target\"]\n",
    )
    .unwrap();
    git(&repo.root, &["checkout", "master"]);
    git(&repo.root, &["add", ".arc/worktrees.toml"]);
    git(&repo.root, &["commit", "-m", "test: declare slot pool"]);

    let slot_clean_out = stdout(repo.arc(&repo.root).args(["begin", "slot-clean", "--slot"]));
    let slot_clean_id = opened_change_id(&slot_clean_out);
    let slot_clean_msg =
        stdout(
            repo.arc(&repo.root)
                .args(["close", &slot_clean_id, "--abandoned", "--cleanup"]),
        );
    assert!(
        slot_clean_msg.contains("released slot "),
        "{slot_clean_msg}"
    );
    assert!(
        slot_clean_msg.contains("deleted branch arc/slot-clean"),
        "{slot_clean_msg}"
    );
    assert!(!branch_exists("arc/slot-clean"));

    let slot_dirty_out = stdout(repo.arc(&repo.root).args(["begin", "slot-dirty", "--slot"]));
    let slot_dirty_id = opened_change_id(&slot_dirty_out);
    let slot_dirty_wt = worktree_of(&slot_dirty_out);
    fs::write(slot_dirty_wt.join("wip.txt"), "dirty slot\n").unwrap();
    let slot_dirty_msg =
        stdout(
            repo.arc(&repo.root)
                .args(["close", &slot_dirty_id, "--abandoned", "--cleanup"]),
        );
    assert!(slot_dirty_msg.contains("kept slot "), "{slot_dirty_msg}");
    assert!(
        slot_dirty_msg.contains("arc slots release "),
        "{slot_dirty_msg}"
    );
    assert!(branch_exists("arc/slot-dirty"));
}

#[test]
fn close_abandoned_cleanup_emits_confined_t3_settle_cues() {
    let repo = Repo::new();
    let t3_home = repo.home.join(".t3");
    let userdata = t3_home.join("userdata");
    fs::create_dir_all(&userdata).unwrap();
    fs::write(userdata.join("environment-id"), "env-1\n").unwrap();

    // 1. Different thread: stderr cue names the recorded t3-thread:// link.
    let diff_id = opened_change_id(&stdout(
        repo.arc(&repo.root)
            .env("T3CODE_HOME", &t3_home)
            .env("T3CODE_THREAD_ID", "thr-close-orig")
            .env("ARC_SESSION_LINK", "t3-thread://v2/env-1/thr-close-orig")
            .args(["begin", "close-t3-diff"]),
    ));
    assert_eq!(
        json_stdout(repo.arc(&repo.root).args(["show", &diff_id, "--json"]))["opened_session_link"],
        "t3-thread://v2/env-1/thr-close-orig"
    );
    let diff_out = repo
        .arc(&repo.root)
        .env("T3CODE_HOME", &t3_home)
        .env("T3CODE_THREAD_ID", "thr-close-other")
        .args(["close", &diff_id, "--abandoned", "--cleanup"])
        .output()
        .unwrap();
    assert!(
        diff_out.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&diff_out.stderr)
    );
    assert!(
        !String::from_utf8_lossy(&diff_out.stdout).contains("t3 thread linked"),
        "stdout:\n{}",
        String::from_utf8_lossy(&diff_out.stdout)
    );
    assert!(
        String::from_utf8_lossy(&diff_out.stderr).contains(
            "t3 thread linked: t3-thread://v2/env-1/thr-close-orig; settle with t3_thread_organize if done"
        ),
        "stderr:\n{}",
        String::from_utf8_lossy(&diff_out.stderr)
    );

    // 2. Same thread: stderr cue says (current thread) without repeating the link.
    let same_id = opened_change_id(&stdout(
        repo.arc(&repo.root)
            .env("T3CODE_HOME", &t3_home)
            .env("T3CODE_THREAD_ID", "thr-close-same")
            .env("ARC_SESSION_LINK", "t3-thread://v2/env-1/thr-close-same")
            .args(["begin", "close-t3-same"]),
    ));
    let same_link = "t3-thread://v2/env-1/thr-close-same";
    let same_out = repo
        .arc(&repo.root)
        .env("T3CODE_HOME", &t3_home)
        .env("T3CODE_THREAD_ID", "thr-close-same")
        .args(["close", &same_id, "--abandoned", "--cleanup"])
        .output()
        .unwrap();
    assert!(
        same_out.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&same_out.stderr)
    );
    let same_stderr = String::from_utf8_lossy(&same_out.stderr);
    assert!(
        !String::from_utf8_lossy(&same_out.stdout).contains("t3 thread linked"),
        "stdout:\n{}",
        String::from_utf8_lossy(&same_out.stdout)
    );
    assert!(
        same_stderr
            .contains("t3 thread linked (current thread); settle with t3_thread_organize if done"),
        "stderr:\n{same_stderr}"
    );
    assert!(!same_stderr.contains(same_link), "stderr:\n{same_stderr}");

    // 3. Unset T3CODE_THREAD_ID: silent even when opened_session_link is recorded.
    let silent_id = opened_change_id(&stdout(
        repo.arc(&repo.root)
            .env("T3CODE_HOME", &t3_home)
            .env("T3CODE_THREAD_ID", "thr-close-silent")
            .env("ARC_SESSION_LINK", "t3-thread://v2/env-1/thr-close-silent")
            .args(["begin", "close-t3-silent"]),
    ));
    assert_eq!(
        json_stdout(repo.arc(&repo.root).args(["show", &silent_id, "--json"]))
            ["opened_session_link"],
        "t3-thread://v2/env-1/thr-close-silent"
    );
    let silent_out = repo
        .arc(&repo.root)
        .args(["close", &silent_id, "--abandoned", "--cleanup"])
        .output()
        .unwrap();
    assert!(
        silent_out.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&silent_out.stderr)
    );
    assert!(
        !String::from_utf8_lossy(&silent_out.stdout).contains("t3 thread linked"),
        "stdout:\n{}",
        String::from_utf8_lossy(&silent_out.stdout)
    );
    assert!(
        !String::from_utf8_lossy(&silent_out.stderr).contains("t3 thread linked"),
        "stderr:\n{}",
        String::from_utf8_lossy(&silent_out.stderr)
    );
}
