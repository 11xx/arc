use super::common::*;

fn write_two_gates(repo: &Repo, first: &str, second: &str) {
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/gates.toml"),
        format!("[gates.alpha]\ncommand = {first:?}\n[gates.beta]\ncommand = {second:?}\n"),
    )
    .unwrap();
}

/// Declare two gates on the target, which every change is judged by.
fn commit_two_gates(repo: &Repo, first: &str, second: &str) {
    write_two_gates(repo, first, second);
    git(&repo.root, &["add", ".arc/gates.toml"]);
    git(&repo.root, &["commit", "-m", "test: declare two gates"]);
}

#[test]
fn verify_all_records_every_passing_gate_and_summary() {
    let repo = Repo::new();
    commit_two_gates(&repo, "true", "true");
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "all-pass", "--no-worktree"]),
    );

    repo.arc(&repo.root)
        .args(["verify", "all-pass", "--all", "--note", "full suite"])
        .assert()
        .success()
        .stdout(predicates::str::contains("gates: 2/2 pass"));

    let events = stdout(repo.arc(&repo.root).args([
        "events",
        "--change",
        "all-pass",
        "--type",
        "verification-recorded",
    ]));
    let values = events
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(values.len(), 2);
    assert_eq!(values[0]["gate"], "alpha");
    assert_eq!(values[1]["gate"], "beta");
    assert_eq!(values[0]["note"], "full suite");
    assert_eq!(values[1]["note"], "full suite");
    assert!(values[0]["exit_code"].is_i64());
    assert!(values[0]["duration_ms"].is_u64());
}

#[test]
fn verify_all_continues_after_a_failure() {
    let repo = Repo::new();
    commit_two_gates(&repo, "false", "true");
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "all-fail", "--no-worktree"]),
    );

    repo.arc(&repo.root)
        .args(["verify", "all-fail", "--all"])
        .assert()
        .code(1)
        .stdout(predicates::str::contains("gates: 1/2 pass"));

    let events = stdout(repo.arc(&repo.root).args([
        "events",
        "--change",
        "all-fail",
        "--type",
        "verification-recorded",
    ]));
    assert_eq!(events.lines().count(), 2);
}

/// A gate that marks its start, waits a bounded while for `other` to mark
/// its own, and passes only once it has seen it, recording that it did. Two
/// of them both pass only when they run at the same time.
fn rendezvous_gate(markers: &Path, gate: &str, other: &str) -> String {
    let markers = markers.display();
    format!(
        "touch '{markers}/{gate}'; n=0; until [ -e '{markers}/{other}' ]; do \
         n=$((n+1)); [ $n -lt 1000 ] || exit 1; sleep 0.01; done; \
         touch '{markers}/{gate}-saw-{other}'"
    )
}

#[test]
fn verify_all_parallel_overlaps_gates_and_appends_evidence_in_name_order() {
    let repo = Repo::new();
    let markers = repo.home.join("gate-markers");
    fs::create_dir_all(&markers).unwrap();
    write_two_gates(
        &repo,
        &format!(
            "pwd > '{}/alpha.pwd'; {}",
            markers.display(),
            rendezvous_gate(&markers, "alpha", "beta")
        ),
        &format!(
            "pwd > '{}/beta.pwd'; {}",
            markers.display(),
            rendezvous_gate(&markers, "beta", "alpha")
        ),
    );
    git(&repo.root, &["add", ".arc/gates.toml"]);
    git(&repo.root, &["commit", "-m", "test: add parallel gates"]);
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "parallel-gates", "--no-worktree"]),
    );
    repo.commit(&repo.root, "feature.txt", "ready\n", "feat: parallel ready");
    stdout(repo.arc(&repo.root).args(["snapshot", "parallel-gates"]));
    let worktrees_before = git_out(&repo.root, &["worktree", "list", "--porcelain"]);

    repo.arc(&repo.root)
        .args(["verify", "parallel-gates", "--all", "--parallel"])
        .assert()
        .success()
        .stdout(predicates::str::contains("gates: 2/2 pass"));
    assert!(
        markers.join("alpha-saw-beta").exists(),
        "alpha never saw beta start"
    );
    assert!(
        markers.join("beta-saw-alpha").exists(),
        "beta never saw alpha start"
    );
    let alpha_pwd = fs::read_to_string(markers.join("alpha.pwd")).unwrap();
    let beta_pwd = fs::read_to_string(markers.join("beta.pwd")).unwrap();
    assert_ne!(
        alpha_pwd.trim(),
        beta_pwd.trim(),
        "parallel gates ran in the same directory"
    );
    assert_ne!(
        Path::new(alpha_pwd.trim()),
        repo.root.as_path(),
        "parallel gate ran directly in the change checkout"
    );
    assert!(
        !Path::new(alpha_pwd.trim()).exists() && !Path::new(beta_pwd.trim()).exists(),
        "temporary parallel worktrees were left behind"
    );
    assert_eq!(
        git_out(&repo.root, &["worktree", "list", "--porcelain"]),
        worktrees_before
    );

    let events = stdout(repo.arc(&repo.root).args([
        "events",
        "--change",
        "parallel-gates",
        "--type",
        "verification-recorded",
    ]));
    let values = events
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .collect::<Vec<_>>();
    let gates = values
        .iter()
        .map(|event| event["gate"].as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    assert_eq!(gates, ["alpha", "beta"]);
    for event in &values {
        assert!(
            event["tested_tree"]
                .as_str()
                .is_some_and(|tree| tree.len() == 40),
            "{event}"
        );
        assert_eq!(event["worktree_dirty"], false, "{event}");
        assert!(!event["tree_moved"].as_bool().unwrap_or(false), "{event}");
    }
    let status = json_stdout(
        repo.arc(&repo.root)
            .args(["status", "parallel-gates", "--json"]),
    );
    assert!(
        status["gates"]
            .as_array()
            .unwrap()
            .iter()
            .all(|gate| gate["green_at_head"] == true),
        "{status}"
    );
    // Clean isolated parallel passes genuinely satisfy GatesNotGreen so review
    // + check + integrate succeed without a sequential rerun.
    stdout(
        repo.arc(&repo.root)
            .args(["review", "parallel-gates", "--verdict", "approved"]),
    );
    repo.arc(&repo.root)
        .args(["check", "parallel-gates"])
        .assert()
        .success();

    // A second --parallel invocation reuses the already-green passes without
    // rerunning commands, while --rerun executes them again.
    let reused =
        stdout(
            repo.arc(&repo.root)
                .args(["verify", "parallel-gates", "--all", "--parallel"]),
        );
    assert!(reused.contains("gate alpha: skipped"), "{reused}");
    assert!(reused.contains("gate beta: skipped"), "{reused}");
    assert!(reused.contains("gates: 2/2 pass"), "{reused}");

    let rerun = stdout(repo.arc(&repo.root).args([
        "verify",
        "parallel-gates",
        "--all",
        "--parallel",
        "--rerun",
    ]));
    assert!(!rerun.contains("skipped"), "{rerun}");
    assert!(rerun.contains("gates: 2/2 pass"), "{rerun}");
    assert_eq!(
        git_out(&repo.root, &["worktree", "list", "--porcelain"]),
        worktrees_before
    );
    repo.arc(&repo.root)
        .args(["integrate", "parallel-gates"])
        .assert()
        .success();
}

#[test]
fn verify_all_parallel_isolates_mutating_gate_without_contaminating_siblings() {
    let repo = Repo::new();
    let markers = repo.home.join("isolation-markers");
    fs::create_dir_all(&markers).unwrap();
    write_two_gates(
        &repo,
        &format!(
            "touch parallel-side-effect; touch '{}/alpha-wrote'; n=0; \
             until [ -e '{}/beta-checked' ]; do n=$((n+1)); [ $n -lt 1000 ] || exit 1; sleep 0.01; done",
            markers.display(),
            markers.display(),
        ),
        &format!(
            "n=0; until [ -e '{}/alpha-wrote' ]; do n=$((n+1)); [ $n -lt 1000 ] || exit 1; sleep 0.01; done; \
             test ! -e parallel-side-effect; touch '{}/beta-checked'",
            markers.display(),
            markers.display(),
        ),
    );
    git(&repo.root, &["add", ".arc/gates.toml"]);
    git(
        &repo.root,
        &["commit", "-m", "test: add mutating parallel gates"],
    );
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "parallel-mutates", "--no-worktree"]),
    );
    let worktrees_before = git_out(&repo.root, &["worktree", "list", "--porcelain"]);

    repo.arc(&repo.root)
        .args(["verify", "parallel-mutates", "--all", "--parallel"])
        .assert()
        .success()
        .stdout(predicates::str::contains("gates: 2/2 pass"));
    assert!(
        !repo.root.join("parallel-side-effect").exists(),
        "mutating parallel gate polluted the change checkout"
    );
    assert_eq!(
        git_out(&repo.root, &["worktree", "list", "--porcelain"]),
        worktrees_before
    );

    let events = stdout(repo.arc(&repo.root).args([
        "events",
        "--change",
        "parallel-mutates",
        "--type",
        "verification-recorded",
    ]));
    let values = events
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(values.len(), 2);
    let alpha = values.iter().find(|e| e["gate"] == "alpha").unwrap();
    let beta = values.iter().find(|e| e["gate"] == "beta").unwrap();
    assert_eq!(alpha["worktree_dirty"], false, "{alpha}");
    assert_eq!(alpha["tree_moved"], true, "{alpha}");
    assert_eq!(beta["worktree_dirty"], false, "{beta}");
    assert!(!beta["tree_moved"].as_bool().unwrap_or(false), "{beta}");

    let status = json_stdout(
        repo.arc(&repo.root)
            .args(["status", "parallel-mutates", "--json"]),
    );
    let gates = status["gates"].as_array().unwrap();
    let alpha_status = gates.iter().find(|g| g["name"] == "alpha").unwrap();
    let beta_status = gates.iter().find(|g| g["name"] == "beta").unwrap();
    assert_eq!(alpha_status["green_at_head"], false, "{status}");
    assert_eq!(beta_status["green_at_head"], true, "{status}");

    // A passing result from a moved isolated tree is not reusable, while the
    // clean unmoved sibling is reused on the next run.
    let rerun = stdout(repo.arc(&repo.root).args([
        "verify",
        "parallel-mutates",
        "--all",
        "--parallel",
        "--skip-green",
    ]));
    assert!(!rerun.contains("gate alpha: skipped"), "{rerun}");
    assert!(rerun.contains("gate beta: skipped"), "{rerun}");
    let reuses = stdout(repo.arc(&repo.root).args([
        "events",
        "--change",
        "parallel-mutates",
        "--type",
        "verification-reused",
    ]));
    let reused_gates: Vec<_> = reuses
        .lines()
        .map(|line| {
            serde_json::from_str::<serde_json::Value>(line).unwrap()["gate"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect();
    assert_eq!(reused_gates, ["beta"]);
}

#[test]
fn verify_all_parallel_cleans_up_temporary_worktrees_after_failing_gates_and_reuses_warm_prep() {
    let repo = Repo::new();
    let markers = repo.home.join("fail-markers");
    fs::create_dir_all(&markers).unwrap();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/worktrees.toml"),
        format!(
            "[prepare]\nmode = \"path-stable\"\ncommand = \"printf prepared >> \\\"$ARC_WORKTREE_BUILD/count\\\" && printf '%s\\\\n' \\\"$ARC_WORKTREE_BUILD\\\" >> \\\"{}/builds\\\"\"\ntimeout = \"10s\"\n",
            markers.display()
        ),
    )
    .unwrap();
    write_two_gates(
        &repo,
        &format!(
            "pwd > '{}/alpha.pwd'; test -f \"$ARC_WORKTREE_BUILD/count\"; exit 1",
            markers.display()
        ),
        &format!(
            "pwd > '{}/beta.pwd'; test -f \"$ARC_WORKTREE_BUILD/count\"",
            markers.display()
        ),
    );
    git(
        &repo.root,
        &["add", ".arc/gates.toml", ".arc/worktrees.toml"],
    );
    git(
        &repo.root,
        &[
            "commit",
            "-m",
            "test: add failing parallel gates with path-stable prep",
        ],
    );
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "parallel-fails", "--no-worktree"]),
    );
    let worktrees_before = git_out(&repo.root, &["worktree", "list", "--porcelain"]);

    repo.arc(&repo.root)
        .args(["verify", "parallel-fails", "--all", "--parallel"])
        .assert()
        .code(1)
        .stdout(predicates::str::contains("gates: 1/2 pass"));

    let alpha_pwd = fs::read_to_string(markers.join("alpha.pwd")).unwrap();
    let beta_pwd = fs::read_to_string(markers.join("beta.pwd")).unwrap();
    assert!(
        !Path::new(alpha_pwd.trim()).exists() && !Path::new(beta_pwd.trim()).exists(),
        "temporary parallel worktrees remained after failing gate"
    );
    assert_eq!(
        git_out(&repo.root, &["worktree", "list", "--porcelain"]),
        worktrees_before
    );

    // A second --parallel run reuses the same per-gate path-stable build
    // directory for the gate that reruns.
    repo.arc(&repo.root)
        .args(["verify", "parallel-fails", "--all", "--parallel"])
        .assert()
        .code(1)
        .stdout(predicates::str::contains("gate beta: skipped"));
    let builds: Vec<String> = fs::read_to_string(markers.join("builds"))
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(
        builds.len(),
        3,
        "expected 2 initial preps + 1 rerun prep: {builds:?}"
    );
    assert!(
        builds[..2].contains(&builds[2]),
        "path-stable build storage was not reused: {builds:?}"
    );
    assert_ne!(
        builds[0], builds[1],
        "distinct parallel gates unexpectedly shared default path-stable build storage: {builds:?}"
    );
    assert_eq!(
        git_out(&repo.root, &["worktree", "list", "--porcelain"]),
        worktrees_before
    );
}

#[test]
fn verify_all_parallel_refuses_unowned_occupied_path_and_isolates_concurrent_invocations() {
    let repo = Repo::new();
    let markers = repo.home.join("concurrent-markers");
    fs::create_dir_all(&markers).unwrap();
    // Gate records its checkout path; when `hold` exists, waits until `release`
    // appears so two concurrent invocations overlap live checkouts.
    let gate_cmd = format!(
        "pwd >> '{m}/pwds'; \
         if [ -e '{m}/hold' ]; then \
           touch '{m}/entered-'$$; \
           n=0; until [ -e '{m}/release' ]; do n=$((n+1)); [ $n -lt 1000 ] || exit 1; sleep 0.01; done; \
         fi",
        m = markers.display()
    );
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/gates.toml"),
        format!("[gates.alpha]\ncommand = {gate_cmd:?}\n"),
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/gates.toml"]);
    git(&repo.root, &["commit", "-m", "test: add gate"]);
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "parallel-own", "--no-worktree"]),
    );
    let worktrees_before = git_out(&repo.root, &["worktree", "list", "--porcelain"]);

    // First run discovers slot-0 checkout path and leaves no worktree behind.
    repo.arc(&repo.root)
        .args(["verify", "parallel-own", "--all", "--parallel"])
        .assert()
        .success();
    let slot0_path = PathBuf::from(
        fs::read_to_string(markers.join("pwds"))
            .unwrap()
            .lines()
            .next()
            .unwrap()
            .trim(),
    );
    assert!(!slot0_path.exists());
    assert_eq!(
        git_out(&repo.root, &["worktree", "list", "--porcelain"]),
        worktrees_before
    );

    // Two concurrent invocations on the same change must take distinct locked
    // slots and both succeed without clobbering each other.
    fs::remove_file(markers.join("pwds")).unwrap();
    fs::write(markers.join("hold"), "").unwrap();
    let first_child = repo.spawn_arc_piped(
        &repo.root,
        &["verify", "parallel-own", "--all", "--parallel", "--rerun"],
    );
    let second_child = repo.spawn_arc_piped(
        &repo.root,
        &["verify", "parallel-own", "--all", "--parallel", "--rerun"],
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        let entered = fs::read_dir(&markers)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with("entered-"))
            .count();
        if entered >= 2 {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    fs::write(markers.join("release"), "").unwrap();
    let first_out = first_child.wait_with_output().unwrap();
    let second_out = second_child.wait_with_output().unwrap();
    assert!(
        first_out.status.success(),
        "first failed: {}",
        String::from_utf8_lossy(&first_out.stderr)
    );
    assert!(
        second_out.status.success(),
        "second failed: {}",
        String::from_utf8_lossy(&second_out.stderr)
    );
    let pwds: Vec<String> = fs::read_to_string(markers.join("pwds"))
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(pwds.len(), 2, "{pwds:?}");
    assert_ne!(
        pwds[0], pwds[1],
        "concurrent invocations collided on one checkout: {pwds:?}"
    );
    assert_eq!(
        git_out(&repo.root, &["worktree", "list", "--porcelain"]),
        worktrees_before
    );

    // An unrelated branch worktree placed inside `.arc-parallel` must be left
    // completely untouched while the next `verify --all --parallel` succeeds on
    // its own fresh unique checkout path.
    fs::remove_file(markers.join("hold")).unwrap();
    fs::create_dir_all(slot0_path.parent().unwrap()).unwrap();
    git(
        &repo.root,
        &[
            "worktree",
            "add",
            slot0_path.to_str().unwrap(),
            "-b",
            "unrelated-branch",
        ],
    );
    fs::write(slot0_path.join("keep.txt"), "precious\n").unwrap();
    repo.arc(&repo.root)
        .args(["verify", "parallel-own", "--all", "--parallel", "--rerun"])
        .assert()
        .success();
    assert_eq!(
        fs::read_to_string(slot0_path.join("keep.txt")).unwrap(),
        "precious\n",
        "unowned worktree content was modified or deleted"
    );
    assert!(
        git_out(&repo.root, &["worktree", "list", "--porcelain"])
            .contains(slot0_path.to_str().unwrap()),
        "unowned worktree registration was removed"
    );
    git(
        &repo.root,
        &[
            "worktree",
            "remove",
            "--force",
            slot0_path.to_str().unwrap(),
        ],
    );
}

#[test]
fn verify_all_parallel_probes_environment_inside_actual_detached_scratch() {
    use sha2::{Digest, Sha256};

    let repo = Repo::new();
    let probe =
        "if git symbolic-ref -q HEAD >/dev/null; then printf attached; else printf detached; fi";
    let command = "! git symbolic-ref -q HEAD >/dev/null";
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/gates.toml"),
        format!("[gates.envcheck]\ncommand = {command:?}\nenvironment = {probe:?}\n"),
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/gates.toml"]);
    git(&repo.root, &["commit", "-m", "test: add env probe gate"]);
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "parallel-env", "--no-worktree"]),
    );

    repo.arc(&repo.root)
        .args(["verify", "parallel-env", "--all", "--parallel", "--rerun"])
        .assert()
        .success();

    let expected_detached = format!("sha256:{}", hex::encode(Sha256::digest(b"detached")));
    let expected_attached = format!("sha256:{}", hex::encode(Sha256::digest(b"attached")));
    let events = stdout(repo.arc(&repo.root).args([
        "events",
        "--change",
        "parallel-env",
        "--type",
        "verification-recorded",
    ]));
    let event: serde_json::Value = serde_json::from_str(events.lines().next().unwrap()).unwrap();
    let recorded_identity = event["environment"]["identity"].as_str().unwrap();
    assert_eq!(
        recorded_identity, expected_detached,
        "receipt claimed wrong environment (attached={expected_attached}): {event}"
    );
    // Because the branch checkout probes as `attached`, status must see the
    // mismatch rather than falsely accepting detached evidence as attached.
    let status = json_stdout(
        repo.arc(&repo.root)
            .args(["status", "parallel-env", "--json"]),
    );
    assert_eq!(status["gates"][0]["green_at_head"], false, "{status}");
    assert_eq!(
        status["gates"][0]["environment"]["inapplicable"], true,
        "{status}"
    );
}

#[test]
fn verify_all_parallel_sigterm_during_preparation_and_source_mutation_clean_up_scratches() {
    let repo = Repo::new();
    let markers = repo.home.join("sigterm-markers");
    fs::create_dir_all(&markers).unwrap();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/worktrees.toml"),
        format!(
            "[prepare]\nmode = \"path-stable\"\ncommand = \"touch '{}/entered' && sleep 30\"\ntimeout = \"60s\"\n",
            markers.display()
        ),
    )
    .unwrap();
    write_two_gates(&repo, "true", "true");
    git(
        &repo.root,
        &["add", ".arc/gates.toml", ".arc/worktrees.toml"],
    );
    git(
        &repo.root,
        &["commit", "-m", "test: add slow path-stable prep"],
    );
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "parallel-sigterm", "--no-worktree"]),
    );
    let worktrees_before = git_out(&repo.root, &["worktree", "list", "--porcelain"]);

    let mut child = repo.spawn_arc_piped(
        &repo.root,
        &["verify", "parallel-sigterm", "--all", "--parallel"],
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while !markers.join("entered").exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    assert!(
        markers.join("entered").exists(),
        "preparation hook never started"
    );
    // SAFETY: `child.id()` is the live child process spawned above.
    assert_eq!(
        unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) },
        0
    );
    let status = child.wait().unwrap();
    assert!(!status.success());
    assert_eq!(
        git_out(&repo.root, &["worktree", "list", "--porcelain"]),
        worktrees_before,
        "SIGTERM during preparation left detached parallel scratch worktree registered"
    );
    let recorded = stdout(repo.arc(&repo.root).args([
        "events",
        "--change",
        "parallel-sigterm",
        "--type",
        "verification-recorded",
    ]));
    assert!(recorded.trim().is_empty(), "{recorded}");

    // SourceMutation during preparation must also clean up parallel scratches.
    repo.commit(
        &repo.root,
        ".arc/worktrees.toml",
        "[prepare]\nmode = \"path-stable\"\ncommand = \"printf dirty > \\\"$ARC_WORKTREE_PATH/README.md\\\"\"\ntimeout = \"10s\"\n",
        "test: mutate source in prep",
    );
    let worktrees_before_mutation = git_out(&repo.root, &["worktree", "list", "--porcelain"]);
    repo.arc(&repo.root)
        .args(["verify", "parallel-sigterm", "--all", "--parallel"])
        .assert()
        .failure();
    assert_eq!(
        git_out(&repo.root, &["worktree", "list", "--porcelain"]),
        worktrees_before_mutation,
        "SourceMutation during preparation left detached parallel scratch worktree registered"
    );
}

#[test]
fn verify_all_parallel_shared_path_stable_directory_keeps_prepare_and_gate_under_one_lease() {
    let repo = Repo::new();
    let markers = repo.home.join("shared-dir-markers");
    fs::create_dir_all(&markers).unwrap();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/worktrees.toml"),
        format!(
            "[prepare]\nmode = \"path-stable\"\ndirectory = \"../shared-build\"\ncommand = \"printf '%s' \\\"$ARC_WORKTREE_PATH\\\" > \\\"$ARC_WORKTREE_BUILD/owner\\\" && printf 'prep:%s\\n' \\\"$ARC_WORKTREE_PATH\\\" >> '{}/trace'\"\ntimeout = \"10s\"\n",
            markers.display()
        ),
    )
    .unwrap();
    let check_owner = format!(
        "sleep 0.05 && test \"$(cat \"$ARC_WORKTREE_BUILD/owner\")\" = \"$ARC_WORKTREE_PATH\" && printf 'gate:%s\\n' \"$ARC_WORKTREE_PATH\" >> '{}/trace'",
        markers.display()
    );
    write_two_gates(&repo, &check_owner, &check_owner);
    git(
        &repo.root,
        &["add", ".arc/gates.toml", ".arc/worktrees.toml"],
    );
    git(
        &repo.root,
        &["commit", "-m", "test: shared path-stable build dir"],
    );
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "parallel-shared-dir", "--no-worktree"]),
    );
    let worktrees_before = git_out(&repo.root, &["worktree", "list", "--porcelain"]);

    repo.arc(&repo.root)
        .args(["verify", "parallel-shared-dir", "--all", "--parallel"])
        .assert()
        .success()
        .stdout(predicates::str::contains("gates: 2/2 pass"));

    let status =
        json_stdout(
            repo.arc(&repo.root)
                .args(["status", "parallel-shared-dir", "--json"]),
        );
    assert!(
        status["gates"]
            .as_array()
            .unwrap()
            .iter()
            .all(|gate| gate["green_at_head"] == true && gate["worktree_dirty"] == false),
        "{status}"
    );
    let trace: Vec<String> = fs::read_to_string(markers.join("trace"))
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(trace.len(), 4, "{trace:?}");
    assert_eq!(
        trace[0].strip_prefix("prep:"),
        trace[1].strip_prefix("gate:"),
        "first gate did not consume its own preparation: {trace:?}"
    );
    assert_eq!(
        trace[2].strip_prefix("prep:"),
        trace[3].strip_prefix("gate:"),
        "second gate did not consume its own preparation: {trace:?}"
    );
    assert_eq!(
        git_out(&repo.root, &["worktree", "list", "--porcelain"]),
        worktrees_before
    );
}

#[test]
fn verify_all_parallel_failed_worktree_add_preserves_raced_branch_checkout_and_directory() {
    use std::os::unix::fs::PermissionsExt;

    let repo = Repo::new();
    let markers = repo.home.join("race-markers");
    fs::create_dir_all(&markers).unwrap();
    let gate_cmd = format!("pwd > '{}/slot0.pwd'", markers.display());
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/gates.toml"),
        format!("[gates.alpha]\ncommand = {gate_cmd:?}\n"),
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/gates.toml"]);
    git(&repo.root, &["commit", "-m", "test: add gate"]);
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "parallel-race", "--no-worktree"]),
    );

    // Discover the slot-0 path and confirm it cleaned up.
    repo.arc(&repo.root)
        .args(["verify", "parallel-race", "--all", "--parallel"])
        .assert()
        .success();
    let slot0_path = PathBuf::from(
        fs::read_to_string(markers.join("slot0.pwd"))
            .unwrap()
            .trim(),
    );
    assert!(!slot0_path.exists());

    let real_git = String::from_utf8(Command::new("which").arg("git").output().unwrap().stdout)
        .unwrap()
        .trim()
        .to_string();
    let bin = repo.home.join("fake-git-bin");
    fs::create_dir_all(&bin).unwrap();
    let wrapper = bin.join("git");
    let captured = repo.home.join("raced-target");
    let mode_file = repo.home.join("race-mode");
    // Intercept `git worktree add --detach --no-checkout <target> <rev>` right
    // before real git runs, inserting an external entry directly at `<target>`
    // so real git fails while arc preserves the external checkout or directory.
    let script = format!(
        r#"#!/bin/sh
if [ "$1" = "worktree" ] && [ "$2" = "add" ] && [ "$3" = "--detach" ] && [ "$4" = "--no-checkout" ]; then
    target="$5"
    printf '%s' "$target" > '{captured}'
    mode="$(cat '{mode_file}')"
    if [ "$mode" = "branch" ]; then
        '{real_git}' worktree add "$target" -b raced-branch >/dev/null 2>&1
        printf 'sentinel\n' > "$target/sentinel.txt"
    elif [ "$mode" = "plaindir" ]; then
        mkdir -p "$target"
        printf 'keep\n' > "$target/keep.txt"
    fi
fi
exec '{real_git}' "$@"
"#,
        captured = captured.display(),
        mode_file = mode_file.display(),
        real_git = real_git,
    );
    fs::write(&wrapper, script).unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    let path_env = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    // Case A: unrelated linked branch checkout + untracked sentinel inserted in
    // the race window must survive completely untouched.
    fs::write(&mode_file, "branch").unwrap();
    repo.arc(&repo.root)
        .env("PATH", &path_env)
        .args(["verify", "parallel-race", "--all", "--parallel", "--rerun"])
        .assert()
        .failure();
    let target = PathBuf::from(fs::read_to_string(&captured).unwrap());
    assert_eq!(
        fs::read_to_string(target.join("sentinel.txt")).unwrap(),
        "sentinel\n",
        "raced unrelated branch checkout sentinel was deleted"
    );
    let list = git_out(&repo.root, &["worktree", "list", "--porcelain"]);
    assert!(
        list.contains(target.to_str().unwrap()) && list.contains("branch refs/heads/raced-branch"),
        "raced unrelated branch checkout was unregistered: {list}"
    );
    git(
        &repo.root,
        &["worktree", "remove", "--force", target.to_str().unwrap()],
    );

    // Case B: plain populated directory inserted in the race window must
    // survive completely untouched.
    fs::write(&mode_file, "plaindir").unwrap();
    repo.arc(&repo.root)
        .env("PATH", &path_env)
        .args(["verify", "parallel-race", "--all", "--parallel", "--rerun"])
        .assert()
        .failure();
    let target = PathBuf::from(fs::read_to_string(&captured).unwrap());
    assert_eq!(
        fs::read_to_string(target.join("keep.txt")).unwrap(),
        "keep\n",
        "raced plain directory content was deleted"
    );
    fs::remove_dir_all(&target).unwrap();
}

#[test]
fn verify_all_parallel_live_replacement_and_stale_branch_reuse_preserve_unrelated_checkouts() {
    let repo = Repo::new();
    let markers = repo.home.join("replacement-markers");
    fs::create_dir_all(&markers).unwrap();
    let moved = repo.home.join("moved-owned-scratch");
    // Part A: while the owned scratch is live, move it away with
    // `git worktree move` and place a new branch checkout with an untracked
    // sentinel at the old path. Verify must fail (never recording evidence from
    // the replacement) and Drop must never delete the replacement branch
    // checkout or its sentinel.
    let replace_cmd = format!(
        "old=\"$PWD\"; printf '%s' \"$old\" > '{m}/old.pwd'; \
         git -C '{root}' worktree move \"$old\" '{moved}' && \
         git -C '{root}' worktree add \"$old\" -b live-replacement && \
         printf 'sentinel\\n' > \"$old/sentinel.txt\"",
        m = markers.display(),
        root = repo.root.display(),
        moved = moved.display(),
    );
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/gates.toml"),
        format!("[gates.alpha]\ncommand = {replace_cmd:?}\n"),
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/gates.toml"]);
    git(&repo.root, &["commit", "-m", "test: live replacement gate"]);
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "parallel-replace", "--no-worktree"]),
    );

    let part_a_output = repo
        .arc(&repo.root)
        .args([
            "verify",
            "parallel-replace",
            "--all",
            "--parallel",
            "--rerun",
        ])
        .output()
        .unwrap();
    assert!(
        !part_a_output.status.success(),
        "verify must refuse a replaced checkout"
    );
    let part_a_stderr = String::from_utf8_lossy(&part_a_output.stderr);
    assert!(
        part_a_stderr.contains("refusing to remove"),
        "expected Drop ownership-mismatch refusal warning, got: {part_a_stderr}"
    );
    let old_path = PathBuf::from(fs::read_to_string(markers.join("old.pwd")).unwrap().trim());
    assert_eq!(
        fs::read_to_string(old_path.join("sentinel.txt")).unwrap(),
        "sentinel\n",
        "live replacement branch checkout sentinel was deleted by Drop"
    );
    let list = git_out(&repo.root, &["worktree", "list", "--porcelain"]);
    assert!(
        list.contains(old_path.to_str().unwrap())
            && list.contains("branch refs/heads/live-replacement"),
        "live replacement branch checkout was unregistered by Drop: {list}"
    );
    git(
        &repo.root,
        &["worktree", "remove", "--force", old_path.to_str().unwrap()],
    );
    if moved.exists() {
        git(
            &repo.root,
            &["worktree", "remove", "--force", moved.to_str().unwrap()],
        );
    }

    // Part B: SIGKILL leaves an orphaned marked parallel scratch behind;
    // switching it onto a branch (`git switch -c unrelated-stale`) and adding
    // an untracked sentinel must leave it untouched while the next
    // `verify --all --parallel` succeeds cleanly on a fresh unique path.
    let repo_b = Repo::new();
    let markers_b = repo_b.home.join("stale-markers");
    fs::create_dir_all(&markers_b).unwrap();
    let block_cmd = format!(
        "echo $$ > '{m}/stale.pid'; printf '%s' \"$PWD\" > '{m}/stale.pwd'; touch '{m}/stale-entered'; \
         if [ ! -e '{m}/unblock' ]; then exec sleep 60; fi",
        m = markers_b.display()
    );
    fs::create_dir_all(repo_b.root.join(".arc")).unwrap();
    fs::write(
        repo_b.root.join(".arc/gates.toml"),
        format!("[gates.alpha]\ncommand = {block_cmd:?}\n"),
    )
    .unwrap();
    git(&repo_b.root, &["add", ".arc/gates.toml"]);
    git(
        &repo_b.root,
        &[
            "commit",
            "-m",
            "test: blocking gate for SIGKILL stale scratch",
        ],
    );
    stdout(
        repo_b
            .arc(&repo_b.root)
            .args(["begin", "parallel-stale", "--no-worktree"]),
    );
    let mut child = repo_b.spawn_arc_piped(
        &repo_b.root,
        &["verify", "parallel-stale", "--all", "--parallel", "--rerun"],
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while !markers_b.join("stale-entered").exists() && Instant::now() < deadline {
        if let Some(status) = child.try_wait().unwrap() {
            let output = child.wait_with_output().unwrap();
            panic!(
                "Part B arc verify exited early ({status:?}) before entering gate:\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(markers_b.join("stale-entered").exists());
    let stale_gate = FixturePid::read(&markers_b.join("stale.pid"));
    // SAFETY: `child.id()` is the live child spawned above.
    assert_eq!(
        unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGKILL) },
        0
    );
    let _ = child.wait().unwrap();
    drop(stale_gate);
    let stale_path = PathBuf::from(
        fs::read_to_string(markers_b.join("stale.pwd"))
            .unwrap()
            .trim(),
    );
    assert!(stale_path.exists());
    git(&stale_path, &["switch", "-c", "unrelated-stale"]);
    fs::write(stale_path.join("sentinel.txt"), "keep-branch\n").unwrap();

    fs::write(markers_b.join("unblock"), "").unwrap();
    repo_b
        .arc(&repo_b.root)
        .args(["verify", "parallel-stale", "--all", "--parallel", "--rerun"])
        .assert()
        .success();
    assert_eq!(
        fs::read_to_string(stale_path.join("sentinel.txt")).unwrap(),
        "keep-branch\n",
        "stale branch-repurposed checkout sentinel was deleted"
    );
    let list = git_out(&repo_b.root, &["worktree", "list", "--porcelain"]);
    assert!(
        list.contains(stale_path.to_str().unwrap())
            && list.contains("branch refs/heads/unrelated-stale"),
        "stale branch-repurposed checkout was unregistered: {list}"
    );
    git(
        &repo_b.root,
        &[
            "worktree",
            "remove",
            "--force",
            stale_path.to_str().unwrap(),
        ],
    );
}

#[test]
fn verify_all_parallel_sigterm_before_add_preserves_external_detached_checkout() {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::process::ExitStatusExt;

    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/gates.toml"),
        "[gates.alpha]\ncommand = \"true\"\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/gates.toml"]);
    git(&repo.root, &["commit", "-m", "test: add gate"]);
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "parallel-ext-detached", "--no-worktree"]),
    );

    let real_git = String::from_utf8(Command::new("which").arg("git").output().unwrap().stdout)
        .unwrap()
        .trim()
        .to_string();
    let bin = repo.home.join("ext-detached-git-bin");
    fs::create_dir_all(&bin).unwrap();
    let wrapper = bin.join("git");
    let captured = repo.home.join("ext-detached-target");
    // Right before arc's `git worktree add --detach --no-checkout <target>`
    // runs, another Git process adds a detached `--no-checkout` worktree
    // directly at `<target>` and sends SIGTERM to arc (our parent process).
    let script = format!(
        r#"#!/bin/sh
if [ "$1" = "worktree" ] && [ "$2" = "add" ] && [ "$3" = "--detach" ] && [ "$4" = "--no-checkout" ]; then
    target="$5"
    printf '%s' "$target" > '{captured}'
    '{real_git}' worktree add --detach --no-checkout "$target" HEAD >/dev/null 2>&1
    kill -TERM "$PPID"
    exec sleep 30
fi
exec '{real_git}' "$@"
"#,
        captured = captured.display(),
        real_git = real_git,
    );
    fs::write(&wrapper, script).unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    let path_env = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    let output = repo
        .arc(&repo.root)
        .env("PATH", &path_env)
        .args([
            "verify",
            "parallel-ext-detached",
            "--all",
            "--parallel",
            "--rerun",
        ])
        .output()
        .unwrap();
    assert_eq!(
        output.status.signal(),
        Some(libc::SIGTERM),
        "expected SIGTERM exit, got {:?}",
        output.status
    );
    let target = PathBuf::from(fs::read_to_string(&captured).unwrap());
    assert!(
        target.join(".git").is_file(),
        "external detached worktree .git file was deleted"
    );
    let list = git_out(&repo.root, &["worktree", "list", "--porcelain"]);
    assert!(
        list.contains(target.to_str().unwrap()),
        "external detached worktree registration was deleted: {list}"
    );
    git(
        &repo.root,
        &["worktree", "remove", "--force", target.to_str().unwrap()],
    );
}

#[test]
fn verify_all_parallel_works_with_relative_worktree_paths() {
    let repo = Repo::new();
    git(&repo.root, &["config", "worktree.useRelativePaths", "true"]);
    let markers = repo.home.join("relative-markers");
    fs::create_dir_all(&markers).unwrap();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/worktrees.toml"),
        "[prepare]\nmode = \"path-stable\"\ncommand = \"printf ok > \\\"$ARC_WORKTREE_BUILD/ready\\\"\"\ntimeout = \"10s\"\n",
    )
    .unwrap();
    write_two_gates(
        &repo,
        &format!(
            "cat .git > '{m}/alpha.dotgit' && test -f \"$ARC_WORKTREE_BUILD/ready\"",
            m = markers.display()
        ),
        &format!(
            "cat .git > '{m}/beta.dotgit' && test -f \"$ARC_WORKTREE_BUILD/ready\"",
            m = markers.display()
        ),
    );
    git(
        &repo.root,
        &["add", ".arc/gates.toml", ".arc/worktrees.toml"],
    );
    git(
        &repo.root,
        &[
            "commit",
            "-m",
            "test: relative worktree path parallel gates",
        ],
    );
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "parallel-relative", "--no-worktree"]),
    );
    let worktrees_before = git_out(&repo.root, &["worktree", "list", "--porcelain"]);

    repo.arc(&repo.root)
        .args([
            "verify",
            "parallel-relative",
            "--all",
            "--parallel",
            "--rerun",
        ])
        .assert()
        .success()
        .stdout(predicates::str::contains("gates: 2/2 pass"));

    for file in ["alpha.dotgit", "beta.dotgit"] {
        let dotgit = fs::read_to_string(markers.join(file)).unwrap();
        assert!(
            dotgit.trim().starts_with("gitdir: .."),
            "expected relative gitdir link in {file}, got: {dotgit}"
        );
    }
    let status = json_stdout(
        repo.arc(&repo.root)
            .args(["status", "parallel-relative", "--json"]),
    );
    assert!(
        status["gates"]
            .as_array()
            .unwrap()
            .iter()
            .all(|gate| gate["green_at_head"] == true && gate["worktree_dirty"] == false),
        "{status}"
    );
    assert_eq!(
        git_out(&repo.root, &["worktree", "list", "--porcelain"]),
        worktrees_before,
        "relative-path parallel scratch worktree was not cleaned up"
    );
}

#[test]
fn verify_all_parallel_checkout_swap_preserves_replacement_edits_and_refuses_gate() {
    use std::os::unix::fs::PermissionsExt;

    let real_git = String::from_utf8(Command::new("which").arg("git").output().unwrap().stdout)
        .unwrap()
        .trim()
        .to_string();

    // Case A: right before `git checkout HEAD`, move the scratch away and place
    // a replacement branch checkout with dirty tracked edits at the old path.
    // Because checkout runs via `fchdir(dir_fd)` and arc re-verifies live
    // ownership before running the gate, the replacement keeps its branch and
    // edits, the gate never runs, and Drop refuses to remove the replacement.
    {
        let repo = Repo::new();
        let markers = repo.home.join("swap-markers");
        fs::create_dir_all(&markers).unwrap();
        let moved = repo.home.join("moved-before-checkout");
        let gate_cmd = format!("touch '{}/gate-ran'", markers.display());
        fs::create_dir_all(repo.root.join(".arc")).unwrap();
        fs::write(
            repo.root.join(".arc/gates.toml"),
            format!("[gates.alpha]\ncommand = {gate_cmd:?}\n"),
        )
        .unwrap();
        fs::write(repo.root.join("tracked.txt"), "original\n").unwrap();
        git(&repo.root, &["add", ".arc/gates.toml", "tracked.txt"]);
        git(&repo.root, &["commit", "-m", "test: checkout swap fixture"]);
        stdout(
            repo.arc(&repo.root)
                .args(["begin", "parallel-swap", "--no-worktree"]),
        );

        let bin = repo.home.join("swap-git-bin");
        fs::create_dir_all(&bin).unwrap();
        let wrapper = bin.join("git");
        let captured = markers.join("swapped.pwd");
        let script = format!(
            r#"#!/bin/sh
if [ "$1" = "checkout" ] && [ "$2" = "HEAD" ]; then
    old="$PWD"
    printf '%s' "$old" > '{captured}'
    '{real_git}' -C '{root}' worktree move "$old" '{moved}' >/dev/null 2>&1
    '{real_git}' -C '{root}' worktree add "$old" -b swapped-branch >/dev/null 2>&1
    printf 'dirty-user-edit\n' > "$old/tracked.txt"
fi
exec '{real_git}' "$@"
"#,
            captured = captured.display(),
            real_git = real_git,
            root = repo.root.display(),
            moved = moved.display(),
        );
        fs::write(&wrapper, script).unwrap();
        fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
        let path_env = format!(
            "{}:{}",
            bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );

        repo.arc(&repo.root)
            .env("PATH", &path_env)
            .args(["verify", "parallel-swap", "--all", "--parallel", "--rerun"])
            .assert()
            .failure();
        assert!(
            !markers.join("gate-ran").exists(),
            "gate ran against a swapped replacement checkout"
        );
        let old_path = PathBuf::from(fs::read_to_string(&captured).unwrap());
        assert_eq!(
            fs::read_to_string(old_path.join("tracked.txt")).unwrap(),
            "dirty-user-edit\n",
            "replacement branch checkout tracked edit was discarded"
        );
        let list = git_out(&repo.root, &["worktree", "list", "--porcelain"]);
        assert!(
            list.contains(old_path.to_str().unwrap())
                && list.contains("branch refs/heads/swapped-branch"),
            "replacement branch checkout was detached or unregistered: {list}"
        );
        let events = stdout(repo.arc(&repo.root).args([
            "events",
            "--change",
            "parallel-swap",
            "--type",
            "verification-recorded",
        ]));
        assert!(
            events.trim().is_empty(),
            "unexpected evidence recorded for swapped checkout: {events}"
        );
        git(
            &repo.root,
            &["worktree", "remove", "--force", old_path.to_str().unwrap()],
        );
        if moved.exists() {
            git(
                &repo.root,
                &["worktree", "remove", "--force", moved.to_str().unwrap()],
            );
        }
    }

    // Case B: right before `git checkout HEAD`, switch the scratch in-place
    // onto a branch with dirty tracked edits. Because checkout runs without
    // `--detach` or `--force` and arc re-verifies detached HEAD, the branch
    // and edits survive, the gate never runs, and Drop refuses cleanup without
    // leaking HEAD.lock.
    {
        let repo = Repo::new();
        let markers = repo.home.join("inplace-markers");
        fs::create_dir_all(&markers).unwrap();
        let gate_cmd = format!("touch '{}/gate-ran'", markers.display());
        fs::create_dir_all(repo.root.join(".arc")).unwrap();
        fs::write(
            repo.root.join(".arc/gates.toml"),
            format!("[gates.alpha]\ncommand = {gate_cmd:?}\n"),
        )
        .unwrap();
        fs::write(repo.root.join("tracked.txt"), "original\n").unwrap();
        git(&repo.root, &["add", ".arc/gates.toml", "tracked.txt"]);
        git(
            &repo.root,
            &["commit", "-m", "test: inplace switch fixture"],
        );
        stdout(
            repo.arc(&repo.root)
                .args(["begin", "parallel-inplace", "--no-worktree"]),
        );

        let bin = repo.home.join("inplace-git-bin");
        fs::create_dir_all(&bin).unwrap();
        let wrapper = bin.join("git");
        let captured = markers.join("inplace.pwd");
        let script = format!(
            r#"#!/bin/sh
if [ "$1" = "checkout" ] && [ "$2" = "HEAD" ]; then
    printf '%s' "$PWD" > '{captured}'
    '{real_git}' switch -c inplace-branch >/dev/null 2>&1
    printf 'inplace-user-edit\n' > "$PWD/tracked.txt"
fi
exec '{real_git}' "$@"
"#,
            captured = captured.display(),
            real_git = real_git,
        );
        fs::write(&wrapper, script).unwrap();
        fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
        let path_env = format!(
            "{}:{}",
            bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );

        repo.arc(&repo.root)
            .env("PATH", &path_env)
            .args([
                "verify",
                "parallel-inplace",
                "--all",
                "--parallel",
                "--rerun",
            ])
            .assert()
            .failure();
        assert!(
            !markers.join("gate-ran").exists(),
            "gate ran after in-place branch switch"
        );
        let inplace_path = PathBuf::from(fs::read_to_string(&captured).unwrap());
        assert_eq!(
            fs::read_to_string(inplace_path.join("tracked.txt")).unwrap(),
            "inplace-user-edit\n",
            "in-place branch checkout tracked edit was discarded"
        );
        let list = git_out(&repo.root, &["worktree", "list", "--porcelain"]);
        assert!(
            list.contains(inplace_path.to_str().unwrap())
                && list.contains("branch refs/heads/inplace-branch"),
            "in-place branch checkout was detached or unregistered: {list}"
        );
        git(
            &repo.root,
            &[
                "worktree",
                "remove",
                "--force",
                inplace_path.to_str().unwrap(),
            ],
        );
    }
}

#[test]
fn verify_all_parallel_sigkill_orphan_and_corrupt_admin_never_strand_next_run() {
    let repo = Repo::new();
    let markers = repo.home.join("orphan-markers");
    fs::create_dir_all(&markers).unwrap();
    let gate_cmd = format!(
        "echo $$ > '{m}/gate.pid'; printf '%s' \"$PWD\" > '{m}/orphan.pwd'; touch '{m}/entered'; \
         if [ ! -e '{m}/unblock' ]; then exec sleep 60; fi",
        m = markers.display()
    );
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/gates.toml"),
        format!("[gates.alpha]\ncommand = {gate_cmd:?}\n"),
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/gates.toml"]);
    git(&repo.root, &["commit", "-m", "test: sigkill orphan gate"]);
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "parallel-orphan", "--no-worktree"]),
    );

    let mut child = repo.spawn_arc_piped(
        &repo.root,
        &[
            "verify",
            "parallel-orphan",
            "--all",
            "--parallel",
            "--rerun",
        ],
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while !markers.join("entered").exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    assert!(markers.join("entered").exists());
    let gate_pid = FixturePid::read(&markers.join("gate.pid"));
    // SAFETY: `child.id()` is the live child spawned above.
    assert_eq!(
        unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGKILL) },
        0
    );
    let _ = child.wait().unwrap();
    drop(gate_pid);

    let orphan_path = PathBuf::from(
        fs::read_to_string(markers.join("orphan.pwd"))
            .unwrap()
            .trim(),
    );
    assert!(orphan_path.exists());
    // Corrupt the orphaned admin's gitdir and owner marker to mimic a crash
    // mid-update; the next parallel run must still succeed cleanly on a fresh
    // unique checkout path.
    let admin = PathBuf::from(git_out(&orphan_path, &["rev-parse", "--absolute-git-dir"]));
    fs::write(admin.join("gitdir"), "/nonexistent/stage/.git\n").unwrap();
    fs::write(
        admin.join("arc-parallel-scratch-owner"),
        "arc-parallel-scratch/2\n/nonexistent\n/nonexistent/stage\ntoken\n",
    )
    .unwrap();

    fs::write(markers.join("unblock"), "").unwrap();
    repo.arc(&repo.root)
        .args([
            "verify",
            "parallel-orphan",
            "--all",
            "--parallel",
            "--rerun",
        ])
        .assert()
        .success()
        .stdout(predicates::str::contains("gates: 1/1 pass"));
    let second_path = PathBuf::from(
        fs::read_to_string(markers.join("orphan.pwd"))
            .unwrap()
            .trim(),
    );
    assert_ne!(
        second_path, orphan_path,
        "next run reused crashed orphan path instead of allocating a fresh unique path"
    );
    assert!(
        !second_path.exists(),
        "second run's fresh checkout was not cleaned up"
    );
    fs::remove_dir_all(&admin).unwrap();
    fs::remove_dir_all(&orphan_path).unwrap();
}

#[test]
fn verify_all_parallel_add_replacement_detached_checkout_is_never_adopted_or_deleted() {
    use std::os::unix::fs::PermissionsExt;

    let repo = Repo::new();
    let markers = repo.home.join("detached-replace-markers");
    fs::create_dir_all(&markers).unwrap();
    let moved = repo.home.join("moved-after-add");
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/gates.toml"),
        format!(
            "[gates.alpha]\ncommand = \"touch '{}/gate-ran'\"\n",
            markers.display()
        ),
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/gates.toml"]);
    git(
        &repo.root,
        &["commit", "-m", "test: detached replacement gate"],
    );
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "parallel-detach-swap", "--no-worktree"]),
    );

    let real_git = String::from_utf8(Command::new("which").arg("git").output().unwrap().stdout)
        .unwrap()
        .trim()
        .to_string();
    let bin = repo.home.join("detach-swap-git-bin");
    fs::create_dir_all(&bin).unwrap();
    let wrapper = bin.join("git");
    let captured = markers.join("target.pwd");
    // Let real `git worktree add --detach --no-checkout <target> <rev>` succeed,
    // then immediately move `<target>` away and swap in an unrelated detached
    // checkout at the exact same commit with an untracked sentinel before
    // returning exit 0 to arc.
    let script = format!(
        r#"#!/bin/sh
if [ "$1" = "worktree" ] && [ "$2" = "add" ] && [ "$3" = "--detach" ] && [ "$4" = "--no-checkout" ]; then
    target="$5"
    rev="$6"
    printf '%s' "$target" > '{captured}'
    '{real_git}' "$@" || exit $?
    '{real_git}' -C '{root}' worktree move "$target" '{moved}' >/dev/null 2>&1
    '{real_git}' -C '{root}' worktree add --detach "$target" "$rev" >/dev/null 2>&1
    printf 'precious-detached\n' > "$target/sentinel.txt"
    exit 0
fi
exec '{real_git}' "$@"
"#,
        captured = captured.display(),
        real_git = real_git,
        root = repo.root.display(),
        moved = moved.display(),
    );
    fs::write(&wrapper, script).unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    let path_env = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    repo.arc(&repo.root)
        .env("PATH", &path_env)
        .args([
            "verify",
            "parallel-detach-swap",
            "--all",
            "--parallel",
            "--rerun",
        ])
        .assert()
        .failure();
    assert!(
        !markers.join("gate-ran").exists(),
        "gate unexpectedly ran after detached checkout swap"
    );
    let target = PathBuf::from(fs::read_to_string(&captured).unwrap());
    assert_eq!(
        fs::read_to_string(target.join("sentinel.txt")).unwrap(),
        "precious-detached\n",
        "same-commit detached replacement sentinel was deleted"
    );
    let replacement_admin = PathBuf::from(git_out(&target, &["rev-parse", "--absolute-git-dir"]));
    assert!(
        !replacement_admin
            .join("arc-parallel-scratch-owner")
            .exists(),
        "arc stamped its ownership marker onto a replacement detached checkout"
    );
    let list = git_out(&repo.root, &["worktree", "list", "--porcelain"]);
    assert!(
        list.contains(target.to_str().unwrap()),
        "same-commit detached replacement was unregistered: {list}"
    );
    git(
        &repo.root,
        &["worktree", "remove", "--force", target.to_str().unwrap()],
    );
    if moved.exists() {
        git(
            &repo.root,
            &["worktree", "remove", "--force", moved.to_str().unwrap()],
        );
    }
}

#[test]
fn verify_all_parallel_gate_runs_in_pinned_dir_fd_when_path_is_swapped_before_launch() {
    use std::os::unix::fs::PermissionsExt;

    let repo = Repo::new();
    let markers = repo.home.join("gate-fd-markers");
    fs::create_dir_all(&markers).unwrap();
    let moved = repo.home.join("moved-before-gate-launch");
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/gates.toml"),
        "[gates.alpha]\ncommand = \"printf 'gate-side-effect\\n' > gate-wrote.txt\"\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/gates.toml"]);
    git(&repo.root, &["commit", "-m", "test: pinned fd gate"]);
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "parallel-gate-fd", "--no-worktree"]),
    );

    let real_git = String::from_utf8(Command::new("which").arg("git").output().unwrap().stdout)
        .unwrap()
        .trim()
        .to_string();
    let bin = repo.home.join("gate-fd-git-bin");
    fs::create_dir_all(&bin).unwrap();
    let wrapper = bin.join("git");
    let captured = markers.join("swapped.pwd");
    let once = markers.join("swapped.once");
    // Intercept `git rev-parse <rev>^{tree}` (invoked immediately after
    // `verify_live_ownership` and immediately before `execute_verification`),
    // moving the scratch away and placing a replacement branch checkout at the
    // old path. Because the gate launches via `fchdir(dir_fd)`, its side
    // effects stay inside `<moved>` and never touch the replacement checkout.
    let script = format!(
        r#"#!/bin/sh
case "$PWD:$1:$2" in
    */.arc-parallel/*:rev-parse:*^\{{tree\}})
        if [ ! -e '{once}' ]; then
            touch '{once}'
            old="$PWD"
            printf '%s' "$old" > '{captured}'
            '{real_git}' -C '{root}' worktree move "$old" '{moved}' >/dev/null 2>&1
            '{real_git}' -C '{root}' worktree add "$old" -b swapped-before-gate >/dev/null 2>&1
            printf 'keep-me\n' > "$old/sentinel.txt"
        fi
        ;;
esac
exec '{real_git}' "$@"
"#,
        once = once.display(),
        captured = captured.display(),
        real_git = real_git,
        root = repo.root.display(),
        moved = moved.display(),
    );
    fs::write(&wrapper, script).unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    let path_env = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    repo.arc(&repo.root)
        .env("PATH", &path_env)
        .args([
            "verify",
            "parallel-gate-fd",
            "--all",
            "--parallel",
            "--rerun",
        ])
        .assert()
        .failure();
    let old_path = PathBuf::from(fs::read_to_string(&captured).unwrap());
    assert!(
        !old_path.join("gate-wrote.txt").exists(),
        "gate executed in the replacement checkout instead of the pinned dir_fd"
    );
    assert_eq!(
        fs::read_to_string(moved.join("gate-wrote.txt")).unwrap(),
        "gate-side-effect\n",
        "gate did not execute inside the original pinned directory descriptor"
    );
    assert_eq!(
        fs::read_to_string(old_path.join("sentinel.txt")).unwrap(),
        "keep-me\n",
        "replacement branch checkout sentinel was touched or deleted"
    );
    let list = git_out(&repo.root, &["worktree", "list", "--porcelain"]);
    assert!(
        list.contains(old_path.to_str().unwrap())
            && list.contains("branch refs/heads/swapped-before-gate"),
        "replacement branch checkout was unregistered: {list}"
    );
    let events = stdout(repo.arc(&repo.root).args([
        "events",
        "--change",
        "parallel-gate-fd",
        "--type",
        "verification-recorded",
    ]));
    assert!(
        events.trim().is_empty(),
        "unexpected evidence recorded after checkout swap: {events}"
    );
    git(
        &repo.root,
        &["worktree", "remove", "--force", old_path.to_str().unwrap()],
    );
    if moved.exists() {
        git(
            &repo.root,
            &["worktree", "remove", "--force", moved.to_str().unwrap()],
        );
    }
}

#[test]
fn verify_all_parallel_sigterm_right_after_worktree_add_cleans_up_registration() {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::process::ExitStatusExt;

    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/gates.toml"),
        "[gates.alpha]\ncommand = \"true\"\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/gates.toml"]);
    git(
        &repo.root,
        &["commit", "-m", "test: sigterm after add gate"],
    );
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "parallel-term-after-add", "--no-worktree"]),
    );
    let worktrees_before = git_out(&repo.root, &["worktree", "list", "--porcelain"]);

    let real_git = String::from_utf8(Command::new("which").arg("git").output().unwrap().stdout)
        .unwrap()
        .trim()
        .to_string();
    let bin = repo.home.join("term-after-add-git-bin");
    fs::create_dir_all(&bin).unwrap();
    let wrapper = bin.join("git");
    let captured = repo.home.join("term-after-add-target");
    // Let real `git worktree add --detach --no-checkout` register the worktree
    // and succeed, then immediately deliver SIGTERM to arc and exit 0 so arc
    // must still adopt and clean up the newly registered checkout on exit.
    let script = format!(
        r#"#!/bin/sh
if [ "$1" = "worktree" ] && [ "$2" = "add" ] && [ "$3" = "--detach" ] && [ "$4" = "--no-checkout" ]; then
    printf '%s' "$5" > '{captured}'
    '{real_git}' "$@" || exit $?
    kill -TERM "$PPID"
    exit 0
fi
exec '{real_git}' "$@"
"#,
        captured = captured.display(),
        real_git = real_git,
    );
    fs::write(&wrapper, script).unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    let path_env = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    let output = repo
        .arc(&repo.root)
        .env("PATH", &path_env)
        .args([
            "verify",
            "parallel-term-after-add",
            "--all",
            "--parallel",
            "--rerun",
        ])
        .output()
        .unwrap();
    assert_eq!(
        output.status.signal(),
        Some(libc::SIGTERM),
        "expected SIGTERM exit, got {:?}; stderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let target = PathBuf::from(fs::read_to_string(&captured).unwrap());
    assert!(
        !target.exists(),
        "worktree created right before SIGTERM was leaked on disk"
    );
    assert_eq!(
        git_out(&repo.root, &["worktree", "list", "--porcelain"]),
        worktrees_before,
        "worktree registration created right before SIGTERM was leaked"
    );
}

#[test]
fn verify_all_parallel_preparation_stays_pinned_to_original_source_across_move_and_replacement() {
    for mode in ["path-stable", "source-bound"] {
        let repo = Repo::new();
        let markers = repo.home.join(format!("prep-pin-{mode}"));
        fs::create_dir_all(&markers).unwrap();
        let moved = repo.home.join(format!("moved-during-prep-{mode}"));
        fs::create_dir_all(repo.root.join(".arc")).unwrap();
        fs::write(repo.root.join("source.txt"), "original-source\n").unwrap();
        let prep_cmd = format!(
            "pwd > '{m}/build.pwd'; \
             touch '{m}/entered'; \
             n=0; until [ -e '{m}/swapped' ]; do n=$((n+1)); [ $n -lt 1000 ] || exit 1; sleep 0.01; done; \
             cat \"$ARC_WORKTREE_PATH/source.txt\" > '{m}/observed-source.txt'; \
             cat \"$ARC_WORKTREE_PATH/source.txt\" > \"$ARC_WORKTREE_BUILD/built-source.txt\"",
            m = markers.display()
        );
        fs::write(
            repo.root.join(".arc/worktrees.toml"),
            format!("[prepare]\nmode = {mode:?}\ncommand = {prep_cmd:?}\ntimeout = \"15s\"\n"),
        )
        .unwrap();
        fs::write(
            repo.root.join(".arc/gates.toml"),
            format!(
                "[gates.alpha]\ncommand = \"touch '{}/gate-ran'\"\n",
                markers.display()
            ),
        )
        .unwrap();
        git(
            &repo.root,
            &[
                "add",
                "source.txt",
                ".arc/worktrees.toml",
                ".arc/gates.toml",
            ],
        );
        git(
            &repo.root,
            &["commit", "-m", "test: mid-hook preparation move fixture"],
        );
        stdout(
            repo.arc(&repo.root)
                .args(["begin", "parallel-prep-pin", "--no-worktree"]),
        );

        let mut child = repo.spawn_arc_piped(
            &repo.root,
            &[
                "verify",
                "parallel-prep-pin",
                "--all",
                "--parallel",
                "--rerun",
            ],
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        while !markers.join("entered").exists() && Instant::now() < deadline {
            if let Some(status) = child.try_wait().unwrap() {
                let output = child.wait_with_output().unwrap();
                panic!(
                    "mode={mode}: arc verify exited early ({status:?}):\nstdout: {}\nstderr: {}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(markers.join("entered").exists(), "mode={mode}");

        let scratch_root = repo.home.join(".worktrees/.arc-parallel");
        let scratch_path = fs::read_dir(&scratch_root)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .find(|p| p.is_dir())
            .expect("live parallel scratch directory not found");
        git(
            &repo.root,
            &[
                "worktree",
                "move",
                scratch_path.to_str().unwrap(),
                moved.to_str().unwrap(),
            ],
        );
        git(
            &repo.root,
            &[
                "worktree",
                "add",
                scratch_path.to_str().unwrap(),
                "-b",
                "prep-replacement",
            ],
        );
        fs::write(scratch_path.join("source.txt"), "replacement-source\n").unwrap();
        fs::write(scratch_path.join("sentinel.txt"), "keep-me\n").unwrap();
        fs::write(markers.join("swapped"), "").unwrap();

        let output = child.wait_with_output().unwrap();
        assert!(
            !output.status.success(),
            "mode={mode}: verify must fail when checkout moved during preparation"
        );
        assert!(
            !markers.join("gate-ran").exists(),
            "mode={mode}: gate ran after mid-hook move and replacement"
        );
        assert_eq!(
            fs::read_to_string(markers.join("observed-source.txt")).unwrap(),
            "original-source\n",
            "mode={mode}: preparation hook read source from replacement instead of pinned checkout"
        );
        let build_dir = PathBuf::from(
            fs::read_to_string(markers.join("build.pwd"))
                .unwrap()
                .trim(),
        );
        assert_eq!(
            fs::read_to_string(build_dir.join("built-source.txt")).unwrap(),
            "original-source\n",
            "mode={mode}: build output came from replacement instead of pinned checkout"
        );
        if mode == "path-stable" {
            let parent = build_dir.parent().unwrap();
            let has_incomplete = fs::read_dir(parent)
                .unwrap()
                .filter_map(|e| e.ok())
                .any(|e| {
                    let name = e.file_name().to_string_lossy().into_owned();
                    name.starts_with(".arc-worktree-") && name.ends_with(".incomplete")
                });
            assert!(
                has_incomplete,
                "path-stable storage cleared incomplete marker after mid-hook checkout replacement"
            );
        } else {
            let replacement_admin =
                PathBuf::from(git_out(&scratch_path, &["rev-parse", "--absolute-git-dir"]));
            assert!(
                !replacement_admin.join("arc-warm-build").exists()
                    && !replacement_admin.join("arc-cold-build").exists(),
                "source-bound preparation wrote build storage into replacement checkout's admin dir"
            );
            assert!(
                !build_dir.join("prepared").exists(),
                "source-bound preparation stamped prepared receipt after mid-hook replacement"
            );
        }
        assert_eq!(
            fs::read_to_string(scratch_path.join("sentinel.txt")).unwrap(),
            "keep-me\n",
            "mode={mode}: replacement checkout sentinel was deleted"
        );
        let list = git_out(&repo.root, &["worktree", "list", "--porcelain"]);
        assert!(
            list.contains(scratch_path.to_str().unwrap())
                && list.contains("branch refs/heads/prep-replacement"),
            "mode={mode}: replacement branch checkout was unregistered: {list}"
        );
        git(
            &repo.root,
            &[
                "worktree",
                "remove",
                "--force",
                scratch_path.to_str().unwrap(),
            ],
        );
        if moved.exists() {
            git(
                &repo.root,
                &["worktree", "remove", "--force", moved.to_str().unwrap()],
            );
        }
    }
}

#[test]
fn verify_all_parallel_python_close_fds_subprocess_reads_pinned_source_unmoved_and_moved() {
    // Part A: unmoved ordinary execution across both preparation modes, where
    // Python preparation hooks, environment probes, and gate commands spawn
    // grandchildren with Python's default `close_fds=True` reading
    // `$ARC_WORKTREE_PATH/source.txt`.
    for mode in ["path-stable", "source-bound"] {
        let repo = Repo::new();
        let markers = repo.home.join(format!("py-unmoved-{mode}"));
        fs::create_dir_all(&markers).unwrap();
        fs::create_dir_all(repo.root.join(".arc")).unwrap();
        fs::write(repo.root.join("source.txt"), "original-source\n").unwrap();
        let prep_script = repo.home.join(format!("prep-unmoved-{mode}.py"));
        fs::write(
            &prep_script,
            format!(
                "import os, pathlib, subprocess\n\
                 p = os.path.join(os.environ['ARC_WORKTREE_PATH'], 'source.txt')\n\
                 out = subprocess.run(['cat', p], check=True, capture_output=True, text=True).stdout\n\
                 pathlib.Path({out:?}).write_text(out)\n",
                out = markers.join("prep-cat.txt").to_str().unwrap()
            ),
        )
        .unwrap();
        let gate_script = repo.home.join(format!("gate-unmoved-{mode}.py"));
        fs::write(
            &gate_script,
            format!(
                "import os, pathlib, subprocess\n\
                 p = os.path.join(os.environ['ARC_WORKTREE_PATH'], 'source.txt')\n\
                 out = subprocess.run(['cat', p], check=True, capture_output=True, text=True).stdout\n\
                 pathlib.Path({out:?}).write_text(out)\n",
                out = markers.join("gate-cat.txt").to_str().unwrap()
            ),
        )
        .unwrap();
        let probe_cmd = "python3 -c \"import os, subprocess; p = os.path.join(os.environ['ARC_WORKTREE_PATH'], 'source.txt'); print(subprocess.run(['cat', p], check=True, capture_output=True, text=True).stdout, end='')\"";
        fs::write(
            repo.root.join(".arc/worktrees.toml"),
            format!(
                "[prepare]\nmode = {mode:?}\ncommand = \"python3 '{}'\"\ntimeout = \"15s\"\n",
                prep_script.display()
            ),
        )
        .unwrap();
        fs::write(
            repo.root.join(".arc/gates.toml"),
            format!(
                "[gates.alpha]\ncommand = \"python3 '{}'\"\nenvironment = {probe_cmd:?}\n",
                gate_script.display()
            ),
        )
        .unwrap();
        git(
            &repo.root,
            &[
                "add",
                "source.txt",
                ".arc/worktrees.toml",
                ".arc/gates.toml",
            ],
        );
        git(
            &repo.root,
            &["commit", "-m", "test: python close_fds unmoved prep/gate"],
        );
        stdout(
            repo.arc(&repo.root)
                .args(["begin", "parallel-py-unmoved", "--no-worktree"]),
        );
        let worktrees_before = git_out(&repo.root, &["worktree", "list", "--porcelain"]);

        repo.arc(&repo.root)
            .args([
                "verify",
                "parallel-py-unmoved",
                "--all",
                "--parallel",
                "--rerun",
            ])
            .assert()
            .success()
            .stdout(predicates::str::contains("gates: 1/1 pass"));
        assert_eq!(
            fs::read_to_string(markers.join("prep-cat.txt")).unwrap(),
            "original-source\n",
            "mode={mode}: Python grandchild in prep hook failed to read ARC_WORKTREE_PATH"
        );
        assert_eq!(
            fs::read_to_string(markers.join("gate-cat.txt")).unwrap(),
            "original-source\n",
            "mode={mode}: Python grandchild in gate failed to read ARC_WORKTREE_PATH"
        );
        assert_eq!(
            git_out(&repo.root, &["worktree", "list", "--porcelain"]),
            worktrees_before
        );
    }

    // Part B: checkout is moved and replaced mid-hook while a Python
    // preparation hook spawns `subprocess.run(['cat', ...])` with default
    // `close_fds=True`. The grandchild must still read the original pinned
    // checkout's source rather than the replacement's.
    {
        let repo = Repo::new();
        let markers = repo.home.join("py-moved");
        fs::create_dir_all(&markers).unwrap();
        let moved = repo.home.join("py-moved-original");
        fs::create_dir_all(repo.root.join(".arc")).unwrap();
        fs::write(repo.root.join("source.txt"), "original-source\n").unwrap();
        let prep_script = repo.home.join("prep-moved.py");
        fs::write(
            &prep_script,
            format!(
                "import os, pathlib, subprocess, time\n\
                 markers = pathlib.Path({m:?})\n\
                 (markers / 'entered').write_text('1')\n\
                 deadline = time.monotonic() + 10.0\n\
                 while not (markers / 'swapped').exists() and time.monotonic() < deadline:\n\
                 \x20   time.sleep(0.01)\n\
                 assert (markers / 'swapped').exists()\n\
                 p = os.path.join(os.environ['ARC_WORKTREE_PATH'], 'source.txt')\n\
                 out = subprocess.run(['cat', p], check=True, capture_output=True, text=True).stdout\n\
                 (markers / 'observed.txt').write_text(out)\n",
                m = markers.to_str().unwrap()
            ),
        )
        .unwrap();
        fs::write(
            repo.root.join(".arc/worktrees.toml"),
            format!(
                "[prepare]\nmode = \"path-stable\"\ncommand = \"python3 '{}'\"\ntimeout = \"15s\"\n",
                prep_script.display()
            ),
        )
        .unwrap();
        fs::write(
            repo.root.join(".arc/gates.toml"),
            format!(
                "[gates.alpha]\ncommand = \"touch '{}/gate-ran'\"\n",
                markers.display()
            ),
        )
        .unwrap();
        git(
            &repo.root,
            &[
                "add",
                "source.txt",
                ".arc/worktrees.toml",
                ".arc/gates.toml",
            ],
        );
        git(
            &repo.root,
            &["commit", "-m", "test: python close_fds moved prep"],
        );
        stdout(
            repo.arc(&repo.root)
                .args(["begin", "parallel-py-moved", "--no-worktree"]),
        );

        let mut child = repo.spawn_arc_piped(
            &repo.root,
            &[
                "verify",
                "parallel-py-moved",
                "--all",
                "--parallel",
                "--rerun",
            ],
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        while !markers.join("entered").exists() && Instant::now() < deadline {
            if let Some(status) = child.try_wait().unwrap() {
                let output = child.wait_with_output().unwrap();
                panic!(
                    "arc verify exited early ({status:?}):\nstdout: {}\nstderr: {}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(markers.join("entered").exists());

        let scratch_root = repo.home.join(".worktrees/.arc-parallel");
        let scratch_path = fs::read_dir(&scratch_root)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .find(|p| p.is_dir())
            .expect("live parallel scratch directory not found");
        git(
            &repo.root,
            &[
                "worktree",
                "move",
                scratch_path.to_str().unwrap(),
                moved.to_str().unwrap(),
            ],
        );
        git(
            &repo.root,
            &[
                "worktree",
                "add",
                scratch_path.to_str().unwrap(),
                "-b",
                "py-prep-replacement",
            ],
        );
        fs::write(scratch_path.join("source.txt"), "replacement-source\n").unwrap();
        fs::write(scratch_path.join("sentinel.txt"), "keep-py\n").unwrap();
        fs::write(markers.join("swapped"), "").unwrap();

        let output = child.wait_with_output().unwrap();
        assert!(
            !output.status.success(),
            "verify must refuse after mid-hook move and replacement"
        );
        assert!(
            !markers.join("gate-ran").exists(),
            "gate ran after mid-hook move and replacement"
        );
        assert_eq!(
            fs::read_to_string(markers.join("observed.txt")).unwrap(),
            "original-source\n",
            "Python close_fds grandchild read replacement source instead of pinned original"
        );
        assert_eq!(
            fs::read_to_string(scratch_path.join("sentinel.txt")).unwrap(),
            "keep-py\n"
        );
        git(
            &repo.root,
            &[
                "worktree",
                "remove",
                "--force",
                scratch_path.to_str().unwrap(),
            ],
        );
        if moved.exists() {
            git(
                &repo.root,
                &["worktree", "remove", "--force", moved.to_str().unwrap()],
            );
        }
    }
}

#[test]
fn verify_all_parallel_overlapping_invocations_wait_on_shared_build_and_cache_leases() {
    // Part A: explicit shared `prepare.directory` across two overlapping
    // `arc verify --all --parallel --rerun` processes.
    {
        let repo = Repo::new();
        let markers = repo.home.join("overlap-shared-build");
        fs::create_dir_all(&markers).unwrap();
        fs::create_dir_all(repo.root.join(".arc")).unwrap();
        fs::write(
            repo.root.join(".arc/worktrees.toml"),
            "[prepare]\nmode = \"path-stable\"\ndirectory = \"../shared-build\"\ncommand = \"printf '%s' \\\"$ARC_WORKTREE_PATH\\\" > \\\"$ARC_WORKTREE_BUILD/owner\\\"\"\ntimeout = \"10s\"\n",
        )
        .unwrap();
        let gate_cmd = format!(
            "if [ ! -e '{m}/first-entered' ]; then \
               touch '{m}/first-entered'; \
               n=0; until [ -e '{m}/release-first' ]; do n=$((n+1)); [ $n -lt 1000 ] || exit 1; sleep 0.01; done; \
             fi; \
             test \"$(cat \"$ARC_WORKTREE_BUILD/owner\")\" = \"$ARC_WORKTREE_PATH\"",
            m = markers.display()
        );
        fs::write(
            repo.root.join(".arc/gates.toml"),
            format!("[gates.alpha]\ncommand = {gate_cmd:?}\n"),
        )
        .unwrap();
        git(
            &repo.root,
            &["add", ".arc/gates.toml", ".arc/worktrees.toml"],
        );
        git(
            &repo.root,
            &["commit", "-m", "test: shared build dir overlap"],
        );
        stdout(
            repo.arc(&repo.root)
                .args(["begin", "overlap-shared", "--no-worktree"]),
        );
        let worktrees_before = git_out(&repo.root, &["worktree", "list", "--porcelain"]);

        let first = repo.spawn_arc_piped(
            &repo.root,
            &["verify", "overlap-shared", "--all", "--parallel", "--rerun"],
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        while !markers.join("first-entered").exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(markers.join("first-entered").exists());
        let second = repo.spawn_arc_piped(
            &repo.root,
            &["verify", "overlap-shared", "--all", "--parallel", "--rerun"],
        );
        thread::sleep(Duration::from_millis(150));
        fs::write(markers.join("release-first"), "").unwrap();
        let first_out = first.wait_with_output().unwrap();
        let second_out = second.wait_with_output().unwrap();
        assert!(
            first_out.status.success(),
            "first failed: {}",
            String::from_utf8_lossy(&first_out.stderr)
        );
        assert!(
            second_out.status.success(),
            "second failed: {}",
            String::from_utf8_lossy(&second_out.stderr)
        );
        assert_eq!(
            git_out(&repo.root, &["worktree", "list", "--porcelain"]),
            worktrees_before
        );
    }

    // Part B: distinct default path-stable build directories while the first
    // process's preparation hook holds the shared preparation cache lease.
    {
        let repo = Repo::new();
        let markers = repo.home.join("overlap-cache-lease");
        fs::create_dir_all(&markers).unwrap();
        fs::create_dir_all(repo.root.join(".arc")).unwrap();
        let prep_cmd = format!(
            "if [ ! -e '{m}/prep-entered' ]; then \
               touch '{m}/prep-entered'; \
               n=0; until [ -e '{m}/prep-release' ]; do n=$((n+1)); [ $n -lt 1000 ] || exit 1; sleep 0.01; done; \
             fi; \
             printf '%s' \"$ARC_WORKTREE_PATH\" > \"$ARC_WORKTREE_BUILD/owner\"",
            m = markers.display()
        );
        fs::write(
            repo.root.join(".arc/worktrees.toml"),
            format!(
                "[prepare]\nmode = \"path-stable\"\ncommand = {prep_cmd:?}\ntimeout = \"15s\"\n"
            ),
        )
        .unwrap();
        fs::write(
            repo.root.join(".arc/gates.toml"),
            "[gates.alpha]\ncommand = \"test \\\"$(cat \\\"$ARC_WORKTREE_BUILD/owner\\\")\\\" = \\\"$ARC_WORKTREE_PATH\\\"\"\n",
        )
        .unwrap();
        git(
            &repo.root,
            &["add", ".arc/gates.toml", ".arc/worktrees.toml"],
        );
        git(
            &repo.root,
            &["commit", "-m", "test: default path-stable cache overlap"],
        );
        stdout(
            repo.arc(&repo.root)
                .args(["begin", "overlap-cache", "--no-worktree"]),
        );
        let worktrees_before = git_out(&repo.root, &["worktree", "list", "--porcelain"]);

        let first = repo.spawn_arc_piped(
            &repo.root,
            &["verify", "overlap-cache", "--all", "--parallel", "--rerun"],
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        while !markers.join("prep-entered").exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(markers.join("prep-entered").exists());
        let second = repo.spawn_arc_piped(
            &repo.root,
            &["verify", "overlap-cache", "--all", "--parallel", "--rerun"],
        );
        thread::sleep(Duration::from_millis(150));
        fs::write(markers.join("prep-release"), "").unwrap();
        let first_out = first.wait_with_output().unwrap();
        let second_out = second.wait_with_output().unwrap();
        assert!(
            first_out.status.success(),
            "first failed: {}",
            String::from_utf8_lossy(&first_out.stderr)
        );
        assert!(
            second_out.status.success(),
            "second failed: {}",
            String::from_utf8_lossy(&second_out.stderr)
        );
        assert_eq!(
            git_out(&repo.root, &["worktree", "list", "--porcelain"]),
            worktrees_before
        );
    }
}

#[test]
fn verify_all_parallel_sigterm_interrupts_blocked_post_checkout_hook_and_cleans_up() {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::process::ExitStatusExt;

    let repo = Repo::new();
    let markers = repo.home.join("post-checkout-markers");
    fs::create_dir_all(&markers).unwrap();
    write_two_gates(&repo, "true", "true");
    git(&repo.root, &["add", ".arc/gates.toml"]);
    git(&repo.root, &["commit", "-m", "test: add gates"]);
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "parallel-hook-sigterm", "--no-worktree"]),
    );

    // Install a post-checkout hook that records its PID and blocks without any
    // external release.
    let hook = repo.root.join(".git/hooks/post-checkout");
    fs::write(
        &hook,
        format!(
            "#!/bin/sh\necho $$ > '{m}/hook.pid'\ntouch '{m}/hook-entered'\nexec sleep 300\n",
            m = markers.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    let worktrees_before = git_out(&repo.root, &["worktree", "list", "--porcelain"]);

    let mut child = repo.spawn_arc_piped(
        &repo.root,
        &["verify", "parallel-hook-sigterm", "--all", "--parallel"],
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while !markers.join("hook-entered").exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    assert!(
        markers.join("hook-entered").exists(),
        "post-checkout hook never ran"
    );
    let hook_pid: i32 = fs::read_to_string(markers.join("hook.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();

    // Send SIGTERM to arc while post-checkout is blocked; do NOT release hook.
    // SAFETY: `child.id()` is the live child process spawned above.
    assert_eq!(
        unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) },
        0
    );
    let exit_deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < exit_deadline,
            "arc did not exit promptly on SIGTERM while post-checkout hook was blocked"
        );
        thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(
        status.signal(),
        Some(libc::SIGTERM),
        "expected SIGTERM exit, got {status:?}"
    );
    // Confirm the blocked hook process was killed and reaped (no stray process).
    let hook_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        // SAFETY: kill(pid, 0) only probes process existence.
        let alive = unsafe { libc::kill(hook_pid, 0) } == 0;
        let zombie = fs::read_to_string(format!("/proc/{hook_pid}/stat"))
            .ok()
            .and_then(|s| s.rsplit_once(") ").map(|(_, rest)| rest.starts_with('Z')))
            .unwrap_or(false);
        if !alive || zombie {
            break;
        }
        assert!(
            Instant::now() < hook_deadline,
            "blocked post-checkout hook {hook_pid} survived SIGTERM"
        );
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        git_out(&repo.root, &["worktree", "list", "--porcelain"]),
        worktrees_before,
        "SIGTERM during blocked post-checkout hook left detached parallel scratch worktree registered"
    );
    let recorded = stdout(repo.arc(&repo.root).args([
        "events",
        "--change",
        "parallel-hook-sigterm",
        "--type",
        "verification-recorded",
    ]));
    assert!(recorded.trim().is_empty(), "{recorded}");
}

#[test]
fn failing_gate_keeps_complete_private_diagnostics_beside_its_short_tail() {
    let repo = Repo::new();
    repo.redeclare_gates("[gates.failure]\ncommand = \"printf discard; head -c 4096 /dev/zero | tr '\\\\000' x; printf err >&2; exit 1\"\n");
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "output-tail", "--no-worktree"]),
    );

    repo.arc(&repo.root)
        .args(["verify", "output-tail", "--gate", "failure"])
        .assert()
        .code(1);

    let status: serde_json::Value = serde_json::from_str(&stdout(
        repo.arc(&repo.root).args(["status", "output-tail"]),
    ))
    .unwrap();
    let tail = status["gates"][0]["output_tail"].as_str().unwrap();
    assert_eq!(tail.len(), 4096);
    assert_eq!(tail, format!("{}err", "x".repeat(4093)));
    let artifact = &status["gates"][0]["output_artifact"];
    assert_eq!(artifact["truncated"], false);
    assert!(artifact.get("capture_error").is_none());
    let path = repo
        .root
        .join(".git/arc")
        .join(artifact["path"].as_str().unwrap());
    let bytes = fs::read(path).unwrap();
    assert_eq!(bytes, format!("discard{}err", "x".repeat(4096)).as_bytes());
    use sha2::Digest;
    assert_eq!(
        artifact["sha256"],
        hex::encode(sha2::Sha256::digest(&bytes))
    );
    assert_eq!(artifact["observed_sha256"], artifact["sha256"]);
    assert_eq!(artifact["observed_bytes"], bytes.len() as u64);
}

/// Claim: a gate that overruns its timeout is recorded as a timed-out failure
/// and returns with no live descendant and no natural completion. Rejects
/// killing only the shell while background work survives the runner, and a
/// timeout recorded as anything but a failure.
#[test]
fn gate_timeout_records_failure_and_kills_the_process_group() {
    let repo = Repo::new();
    let command = r#"(sleep 5; touch "$ARC_SANDBOX/timeout-completed") & echo $! > "$ARC_SANDBOX/timeout-child""#;
    repo.redeclare_gates(&format!(
        "[gates.slow]\ncommand={}\ntimeout='1s'\n",
        serde_json::to_string(command).unwrap()
    ));
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "gate-timeout", "--no-worktree"]),
    );

    repo.arc(&repo.root)
        .args(["verify", "gate-timeout", "--gate", "slow"])
        .assert()
        .code(1);
    assert!(
        !repo.home.join("timeout-completed").exists(),
        "descendant reached natural completion after timeout"
    );
    if let Ok(raw) = fs::read_to_string(repo.home.join("timeout-child")) {
        let pid: i32 = raw.trim().parse().unwrap();
        // SAFETY: signal zero observes the fixture's recorded descendant PID.
        assert_ne!(
            unsafe { libc::kill(pid, 0) },
            0,
            "timeout returned with a live descendant"
        );
    }

    let status: serde_json::Value = serde_json::from_str(&stdout(
        repo.arc(&repo.root).args(["status", "gate-timeout"]),
    ))
    .unwrap();
    assert_eq!(status["gates"][0]["result"], "fail");
    assert_eq!(status["gates"][0]["timed_out"], true);
}

#[test]
fn passing_gate_output_is_not_rendered_in_show() {
    let repo = Repo::new();
    repo.redeclare_gates("[gates.success]\ncommand = \"printf '\\\\164\\\\157\\\\153\\\\145\\\\156\\\\064\\\\062'\"\n");
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "pass-tail", "--no-worktree"]),
    );
    repo.arc(&repo.root)
        .args(["verify", "pass-tail", "--gate", "success"])
        .assert()
        .success();

    repo.arc(&repo.root)
        .args(["show", "pass-tail"])
        .assert()
        .success()
        .stdout(predicates::str::contains("token42").not());
}

#[test]
fn verify_all_rejects_conflicting_flags_without_appending() {
    let repo = Repo::new();
    let change_id = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "all-flags",
        "--no-worktree",
    ])));
    let before = event_count(&repo, &change_id);

    for args in [
        vec!["verify", "all-flags", "--all", "--gate", "x"],
        vec![
            "verify",
            "all-flags",
            "--all",
            "--attest",
            "--result",
            "pass",
        ],
        vec!["verify", "all-flags", "--all", "--command", "true"],
    ] {
        repo.arc(&repo.root).args(args).assert().failure();
    }
    assert_eq!(event_count(&repo, &change_id), before);
}

#[test]
fn verify_all_rejects_missing_or_empty_gates_without_appending() {
    for empty_file in [false, true] {
        let repo = Repo::new();
        if empty_file {
            fs::create_dir_all(repo.root.join(".arc")).unwrap();
            fs::write(repo.root.join(".arc/gates.toml"), "").unwrap();
        }
        let change_id = opened_change_id(&stdout(repo.arc(&repo.root).args([
            "begin",
            "all-empty",
            "--no-worktree",
        ])));
        let before = event_count(&repo, &change_id);
        let out = stdout(repo.arc(&repo.root).args(["verify", "all-empty", "--all"]));
        assert!(
            out.contains(
                "no gates declared for profile local; nothing was run (use `arc verify --command <cmd>` to record ad hoc verification)"
            ),
            "{out}"
        );
        assert!(out.contains(".arc/gates.toml"), "{out}");
        assert!(out.contains("arc guide gates"), "{out}");
        assert_eq!(event_count(&repo, &change_id), before);

        let against_out =
            stdout(
                repo.arc(&repo.root)
                    .args(["verify", "all-empty", "--against", "master"]),
            );
        assert!(
            against_out.contains(
                "no gates declared for profile local; nothing was run (use `arc verify --command <cmd>` to record ad hoc verification)"
            ),
            "{against_out}"
        );
        assert!(against_out.contains(".arc/gates.toml"), "{against_out}");
        assert!(against_out.contains("arc guide gates"), "{against_out}");
        assert_eq!(event_count(&repo, &change_id), before);

        // Named --gate still refuses undeclared gates.
        repo.arc(&repo.root)
            .args(["verify", "all-empty", "--gate", "missing"])
            .assert()
            .failure()
            .stderr(predicates::str::contains("not declared"));
        assert_eq!(event_count(&repo, &change_id), before);
    }
}

/// `verify --attest --result` records externally observed evidence without
/// running anything, counts it toward gate green-ness, and flags it attested
/// in both the machine status and the human render.
#[test]
fn verify_attest_records_gate_evidence_without_running() {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    let poison = repo.root.join("EXECUTED");
    fs::write(
        repo.root.join(".arc/gates.toml"),
        format!(
            "[gates.smoke]\ncommand = \"touch '{}' && exit 1\"\n",
            poison.display()
        ),
    )
    .unwrap();
    git(&repo.root, &["add", ".arc"]);
    git(&repo.root, &["commit", "-m", "gates"]);

    stdout(
        repo.arc(&repo.root)
            .args(["begin", "feat-att", "--title", "Attested"]),
    );
    let wt = repo.home.join(".worktrees").join("repo-feat-att");
    repo.commit(&wt, "att.txt", "att\n", "feat: add att");
    stdout(repo.arc(&wt).args(["snapshot", "feat-att"]));
    let tested_revision = repo.head(&wt);

    repo.arc(&wt)
        .args([
            "verify",
            "feat-att",
            "--gate",
            "smoke",
            "--attest",
            "--result",
            "pass",
            "--tested-revision",
            &tested_revision,
            "--execution-host",
            "sandbox",
            "--runner",
            "test-runner",
            "--note",
            "ran in sandbox",
        ])
        .assert()
        .success()
        .stdout(predicates::str::contains("Pass (attested)"));
    assert!(!poison.exists(), "attested verify must not run the command");

    let status: serde_json::Value =
        serde_json::from_str(&stdout(repo.arc(&repo.root).args(["status", "feat-att"]))).unwrap();
    let gate = &status["gates"][0];
    assert_eq!(gate["name"], "smoke");
    assert_eq!(gate["result"], "pass");
    assert_eq!(gate["green_at_head"], true);
    assert_eq!(gate["attested"], true);

    let events = stdout(repo.arc(&repo.root).args([
        "events",
        "--change",
        "feat-att",
        "--type",
        "verification-recorded",
    ]));
    let recorded: serde_json::Value = serde_json::from_str(events.lines().next().unwrap()).unwrap();
    let payload = recorded.as_object().unwrap();
    assert!(!payload.contains_key("exit_code"));
    assert!(!payload.contains_key("duration_ms"));

    let bundle = repo.home.join("attested-bundle.json");
    repo.arc(&repo.root)
        .args([
            "replica",
            "bundle",
            "export",
            "feat-att",
            "--output",
            bundle.to_str().unwrap(),
        ])
        .assert()
        .success();
    let destination = Repo::new();
    deliver_git_objects(&repo, &destination);
    destination
        .arc(&destination.root)
        .args(["replica", "bundle", "import", bundle.to_str().unwrap()])
        .assert()
        .success();
    let imported_events = stdout(destination.arc(&destination.root).args([
        "events",
        "--change",
        "feat-att",
        "--type",
        "verification-recorded",
    ]));
    let imported: serde_json::Value =
        serde_json::from_str(imported_events.lines().next().unwrap()).unwrap();
    let imported_payload = imported.as_object().unwrap();
    assert!(!imported_payload.contains_key("exit_code"));
    assert!(!imported_payload.contains_key("duration_ms"));

    repo.arc(&repo.root)
        .args(["show", "feat-att"])
        .assert()
        .success()
        .stdout(predicates::str::contains("green at head (attested)"))
        .stdout(predicates::str::contains("Pass (attested)"));
}

#[test]
fn attested_verification_uses_declared_execution_context() {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/gates.toml"),
        "[gates.smoke]\ncommand = \"false\"\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc"]);
    git(&repo.root, &["commit", "-m", "test: add smoke gate"]);
    stdout(repo.arc(&repo.root).args(["begin", "external-evidence"]));
    let worktree = repo.home.join(".worktrees/repo-external-evidence");
    repo.commit(
        &worktree,
        "implementation.txt",
        "implementation\n",
        "feat: implementation",
    );
    let tested_revision = repo.head(&worktree);
    repo.arc(&worktree)
        .args(["snapshot", "external-evidence"])
        .assert()
        .success();

    // The subject is a recording checkout whose own HEAD is not the revision
    // being attested. It gets a branch of its own so the target stays where
    // the change is based; whether a change behind its target is green is a
    // different question, asked elsewhere.
    let recorder = repo.home.join("recorder");
    git(
        &repo.root,
        &[
            "worktree",
            "add",
            "-b",
            "recorder",
            recorder.to_str().unwrap(),
        ],
    );
    repo.commit(
        &recorder,
        "recorder.txt",
        "recorder revision\n",
        "test: advance recorder",
    );
    let recorder_revision = repo.head(&recorder);
    assert_ne!(tested_revision, recorder_revision);
    let recorded = repo
        .arc(&recorder)
        .args([
            "verify",
            "external-evidence",
            "--gate",
            "smoke",
            "--attest",
            "--result",
            "pass",
            "--tested-revision",
            &tested_revision,
            "--execution-host",
            "sandbox-host",
            "--runner",
            "ci/job-42",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let recorded = String::from_utf8(recorded).unwrap();
    let evidence_event = recorded
        .lines()
        .find_map(|line| line.strip_prefix("event: "))
        .unwrap();

    let events = stdout(repo.arc(&repo.root).args([
        "events",
        "--change",
        "external-evidence",
        "--type",
        "verification-recorded",
    ]));
    let event: serde_json::Value = serde_json::from_str(events.lines().next().unwrap()).unwrap();
    assert_eq!(event["revision"], tested_revision);
    assert_ne!(event["revision"], recorder_revision);
    assert_eq!(event["hostname"], "sandbox-host");
    assert_eq!(event["runner"], "ci/job-42");

    let status = json_stdout(repo.arc(&repo.root).args(["status", "external-evidence"]));
    let gate = &status["gates"][0];
    assert_eq!(gate["green_at_head"], true);
    assert_eq!(gate["revision"], tested_revision);
    assert_eq!(gate["hostname"], "sandbox-host");
    assert_eq!(gate["runner"], "ci/job-42");
    assert_eq!(gate["evidence_event_id"], evidence_event);
    let human = stdout(repo.arc(&repo.root).args(["show", "external-evidence"]));
    assert!(
        human.contains("attested by ci/job-42 on sandbox-host"),
        "{human}"
    );

    let context_change = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "context-without-attest",
        "--no-worktree",
    ])));
    let before = event_count(&repo, &context_change);
    repo.arc(&repo.root)
        .args([
            "verify",
            "context-without-attest",
            "--command",
            "true",
            "--tested-revision",
            "HEAD",
            "--execution-host",
            "host",
            "--runner",
            "runner",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "--tested-revision, --execution-host, and --runner are only valid with --attest",
        ));
    assert_eq!(event_count(&repo, &context_change), before);
}

#[test]
fn probe_records_expected_baseline_fail_and_final_pass_against_one_brief() {
    let repo = Repo::new();
    let change_id = opened_change_id(&stdout(
        repo.arc(&repo.root).args(["begin", "declared-probe"]),
    ));
    let worktree = repo.home.join(".worktrees/repo-declared-probe");
    let brief_base = repo.head(&worktree);
    let before_invalid = event_count(&repo, &change_id);
    repo.arc(&worktree)
        .args([
            "brief",
            "declared-probe",
            "--body-file",
            "-",
            "--probes-json",
            "-",
        ])
        .write_stdin("ambiguous stdin\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "--body-file - and --probes-json - cannot both read stdin",
        ));
    assert_eq!(event_count(&repo, &change_id), before_invalid);
    let probes = worktree.join("probes.json");
    fs::write(
        &probes,
        r#"[
  {"name":"marker-exists","command":"test -f probe-marker.txt"},
  {"name":"unexpected-pass","command":"true"}
]"#,
    )
    .unwrap();
    let brief_output = repo
        .arc(&worktree)
        .args([
            "brief",
            "declared-probe",
            "--body-file",
            "-",
            "--probes-json",
            probes.to_str().unwrap(),
        ])
        .write_stdin("probe contract\n")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let brief_output = String::from_utf8(brief_output).unwrap();
    let brief_event = brief_output
        .lines()
        .find_map(|line| line.strip_prefix("event: "))
        .unwrap()
        .to_string();

    repo.arc(&worktree)
        .args([
            "verify",
            "declared-probe",
            "--probe",
            "unexpected-pass",
            "--probe-phase",
            "baseline",
        ])
        .assert()
        .code(1)
        .stdout(predicates::str::contains("Pass"));
    repo.arc(&worktree)
        .args([
            "verify",
            "declared-probe",
            "--probe",
            "marker-exists",
            "--probe-phase",
            "baseline",
        ])
        .assert()
        .success()
        .stdout(predicates::str::contains("Fail"));

    repo.commit(
        &worktree,
        "probe-marker.txt",
        "present\n",
        "feat: satisfy probe",
    );
    let final_revision = repo.head(&worktree);
    repo.arc(&worktree)
        .args(["snapshot", "declared-probe"])
        .assert()
        .success();
    repo.arc(&worktree)
        .args([
            "verify",
            "declared-probe",
            "--probe",
            "marker-exists",
            "--probe-phase",
            "baseline",
        ])
        .assert()
        .success();
    repo.arc(&worktree)
        .args(["verify", "declared-probe", "--probe", "marker-exists"])
        .assert()
        .success()
        .stdout(predicates::str::contains("Pass"));

    let events = stdout(repo.arc(&worktree).args([
        "events",
        "--change",
        "declared-probe",
        "--type",
        "verification-recorded",
    ]));
    let evidence = events
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .collect::<Vec<_>>();
    let marker = evidence
        .iter()
        .filter(|event| event["probe"]["name"] == "marker-exists")
        .collect::<Vec<_>>();
    assert_eq!(marker.len(), 3);
    assert_eq!(marker[0]["probe"]["brief_event_id"], brief_event);
    assert_eq!(marker[0]["probe"]["phase"], "baseline");
    assert_eq!(marker[0]["revision"], brief_base);
    assert_eq!(marker[0]["result"], "fail");
    assert_eq!(marker[2]["probe"]["brief_event_id"], brief_event);
    assert_eq!(marker[2]["probe"]["phase"], "final");
    assert_eq!(marker[2]["revision"], final_revision);
    assert_eq!(marker[2]["result"], "pass");
    assert!(marker.iter().all(|event| event.get("gate").is_none()));
    let unexpected = evidence
        .iter()
        .find(|event| event["probe"]["name"] == "unexpected-pass")
        .unwrap();
    assert_eq!(unexpected["result"], "pass");
    assert_eq!(unexpected["probe"]["phase"], "baseline");

    let show = json_stdout(
        repo.arc(&worktree)
            .args(["show", "declared-probe", "--json"]),
    );
    assert_eq!(
        show["briefs"][0]["acceptance_probes"][0]["name"],
        "marker-exists"
    );
    assert_eq!(
        show["briefs"][0]["acceptance_probes"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

/// Claim: a declared acceptance probe blocks check with exit 12 until it has
/// passed at the current head and failed at the base, for the current patchset
/// and brief: a pass at the head alone, or a discrimination recorded before the
/// head or the brief moved, does not count. Rejects a probe satisfied without
/// discriminating evidence for what is integrated.
#[test]
fn declared_probe_blocks_until_discriminating_evidence_matches_patchset() {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/gates.toml"),
        "[gates.test]\ncommand = \"true\"\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/gates.toml"]);
    git(&repo.root, &["commit", "-m", "test: add gate"]);
    stdout(repo.arc(&repo.root).args(["begin", "probe-readiness"]));
    let worktree = repo.home.join(".worktrees/repo-probe-readiness");
    let base_revision = repo.head(&worktree);
    let probes = worktree.join("readiness-probes.json");
    fs::write(
        &probes,
        r#"[{"name":"marker-exists","command":"test -f readiness-marker.txt"}]"#,
    )
    .unwrap();
    repo.arc(&worktree)
        .args([
            "brief",
            "probe-readiness",
            "--body-file",
            "-",
            "--probes-json",
            probes.to_str().unwrap(),
        ])
        .write_stdin("readiness contract v1\n")
        .assert()
        .success();
    repo.commit(
        &worktree,
        "readiness-marker.txt",
        "present\n",
        "feat: satisfy readiness probe",
    );
    repo.arc(&worktree)
        .args(["snapshot", "probe-readiness"])
        .assert()
        .success();
    repo.arc(&worktree)
        .args(["verify", "probe-readiness", "--all"])
        .assert()
        .success();
    repo.arc(&worktree)
        .args(["review", "probe-readiness", "--verdict", "approved"])
        .assert()
        .success();

    let output = repo
        .arc(&worktree)
        .args(["check", "probe-readiness", "--json"])
        .assert()
        .code(12)
        .get_output()
        .stdout
        .clone();
    let check: serde_json::Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(check["schema"], "arc-check/4");
    assert!(check["blockers"]
        .as_array()
        .unwrap()
        .iter()
        .any(
            |blocker| blocker["blocker"] == "acceptance-probes-not-green"
                && blocker["exit_code"] == 12
        ));

    repo.arc(&worktree)
        .args(["verify", "probe-readiness", "--probe", "marker-exists"])
        .assert()
        .success();
    repo.arc(&worktree)
        .args(["check", "probe-readiness"])
        .assert()
        .code(12);

    git(&worktree, &["switch", "--detach", &base_revision]);
    repo.arc(&worktree)
        .args([
            "verify",
            "probe-readiness",
            "--probe",
            "marker-exists",
            "--probe-phase",
            "baseline",
        ])
        .assert()
        .success();
    git(&worktree, &["switch", "arc/probe-readiness"]);
    repo.arc(&worktree)
        .args(["check", "probe-readiness"])
        .assert()
        .success();

    repo.commit(
        &worktree,
        "second-head.txt",
        "new head\n",
        "feat: move patchset head",
    );
    repo.arc(&worktree)
        .args(["snapshot", "probe-readiness"])
        .assert()
        .success();
    repo.arc(&worktree)
        .args(["verify", "probe-readiness", "--all"])
        .assert()
        .success();
    repo.arc(&worktree)
        .args(["review", "probe-readiness", "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&worktree)
        .args(["check", "probe-readiness"])
        .assert()
        .code(12);
    repo.arc(&worktree)
        .args(["verify", "probe-readiness", "--probe", "marker-exists"])
        .assert()
        .success();
    repo.arc(&worktree)
        .args(["check", "probe-readiness"])
        .assert()
        .success();

    repo.arc(&worktree)
        .args([
            "brief",
            "probe-readiness",
            "--body-file",
            "-",
            "--cause-note",
            "fixture revision",
            "--probes-json",
            probes.to_str().unwrap(),
        ])
        .write_stdin("readiness contract v2\n")
        .assert()
        .success();
    repo.arc(&worktree)
        .args(["snapshot", "probe-readiness"])
        .assert()
        .success();
    repo.arc(&worktree)
        .args(["review", "probe-readiness", "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&worktree)
        .args(["check", "probe-readiness"])
        .assert()
        .code(12);

    let status = json_stdout(repo.arc(&worktree).args(["status", "probe-readiness"]));
    assert_eq!(status["schema"], "arc-status/27");
    assert_eq!(status["probes"][0]["name"], "marker-exists");
    assert_eq!(status["probes"][0]["brief_version"], 2);
    assert_eq!(status["probes"][0]["discriminating_at_head"], false);
    let human = stdout(repo.arc(&worktree).args(["show", "probe-readiness"]));
    assert!(human.contains("proves behavioral discrimination, not semantic relevance"));
    assert!(human.contains("reviewer must inspect the baseline output"));
}

/// --attest requires --result; --result without --attest is a usage error; and
/// a failing attestation reports exit 1 while still recording evidence.
#[test]
fn verify_attest_result_flag_pairing_is_enforced() {
    let repo = Repo::new();
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "feat-pair", "--no-worktree"]),
    );

    repo.arc(&repo.root)
        .args(["verify", "feat-pair", "--command", "true", "--attest"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("--attest requires --result"));

    repo.arc(&repo.root)
        .args([
            "verify",
            "feat-pair",
            "--command",
            "true",
            "--result",
            "pass",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "--result is only valid with --attest",
        ));

    // A failing attestation is recorded and reports failure to the caller.
    let tested_revision = repo.head(&repo.root);
    repo.arc(&repo.root)
        .args([
            "verify",
            "feat-pair",
            "--command",
            "false",
            "--attest",
            "--result",
            "fail",
            "--tested-revision",
            &tested_revision,
            "--execution-host",
            "sandbox",
            "--runner",
            "test-runner",
        ])
        .assert()
        .code(1)
        .stdout(predicates::str::contains("Fail (attested)"));
}

/// A gate that advances the branch head while running triggers an advisory
/// warning; the recorded evidence stays pinned to the pre-gate revision.
#[test]
fn verify_warns_when_head_moves_during_the_gate() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "feat-move"]));
    let wt = repo.home.join(".worktrees").join("repo-feat-move");
    repo.commit(&wt, "move.txt", "move\n", "feat: add move");
    let pre = repo.head(&wt);

    repo.arc(&wt)
        .args([
            "verify",
            "feat-move",
            "--command",
            "git commit --allow-empty -m moved-during-gate",
        ])
        .assert()
        .success()
        .stderr(predicates::str::contains(format!(
            "head moved during verification ({pre}"
        )));

    let post = repo.head(&wt);
    assert_ne!(pre, post, "the gate command must have moved the head");

    let events = stdout(repo.arc(&repo.root).args([
        "events",
        "--change",
        "feat-move",
        "--type",
        "verification-recorded",
    ]));
    let recorded: serde_json::Value = serde_json::from_str(events.lines().next().unwrap()).unwrap();
    assert_eq!(recorded["revision"], pre);
}

/// Provenance comparison matches the claim actor against the git identity by
/// name or email. An actor that differs from the author name but equals its
/// email is the same identity, so no mismatch is raised.
#[test]
fn provenance_email_match_suppresses_name_only_false_positive() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "prov-eml"]));
    let wt = repo.home.join(".worktrees").join("repo-prov-eml");
    repo.arc(&wt)
        .env("ARC_ACTOR", "tester@example.invalid")
        .args(["claim", "prov-eml"])
        .assert()
        .success();
    repo.commit(&wt, "prov.txt", "prov\n", "feat: prov");
    repo.arc(&wt)
        .args(["snapshot", "prov-eml", "--solo"])
        .assert()
        .success();

    let status: serde_json::Value =
        serde_json::from_str(&stdout(repo.arc(&repo.root).args(["status", "prov-eml"]))).unwrap();
    assert_eq!(status["latest_patchset"]["author"]["name"], "Tester");
    assert_eq!(
        status["latest_patchset"]["author"]["email"],
        "tester@example.invalid"
    );
    assert_eq!(
        status["latest_patchset"]["claim_actor"],
        "tester@example.invalid"
    );
    assert_eq!(status["latest_patchset"]["provenance_mismatch"], false);
    assert_eq!(status["claim"]["provenance_mismatch"], false);

    repo.arc(&repo.root)
        .args(["show", "prov-eml"])
        .assert()
        .success()
        .stdout(predicates::str::contains("PROVENANCE MISMATCH").not());
}

/// Declaring one of the change's own integration gates as an acceptance probe
/// is usually the mistake that makes a probe undischargeable — a gate is
/// expected to be green on both sides. It is not provably one, since a gate
/// command can genuinely fail before a change and pass after, so it is said at
/// the moment of the declaration rather than refused.
#[test]
fn brief_warns_when_a_probe_runs_one_of_the_change_gates() {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/gates.toml"),
        "[gates.test]\ncommand = \"true\"\n\n[gates.publish]\ncommand = \"false\"\nprofiles = [\"release\"]\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/gates.toml"]);
    git(&repo.root, &["commit", "-m", "test: add gates"]);
    stdout(repo.arc(&repo.root).args(["begin", "gate-as-probe"]));
    let worktree = repo.home.join(".worktrees/repo-gate-as-probe");

    // Whitespace is not what distinguishes a copied gate from a retyped one.
    repo.arc(&worktree)
        .args([
            "brief",
            "gate-as-probe",
            "--body-file",
            "-",
            "--probes-json",
            r#"[{"name":"marker","command":"true "}]"#,
        ])
        .write_stdin("contract v1\n")
        .assert()
        .success()
        .stderr(predicates::str::contains("runs gate \"test\""));

    // A gate this change's profile does not require says nothing about it,
    // and the probe records inline.
    repo.arc(&worktree)
        .args([
            "brief",
            "gate-as-probe",
            "--body-file",
            "-",
            "--cause-note",
            "second declaration",
            "--probes-json",
            r#"[{"name":"marker","command":"false"}]"#,
        ])
        .write_stdin("contract v2\n")
        .assert()
        .success()
        .stderr(predicates::str::contains("runs gate").not());
    let show = json_stdout(
        repo.arc(&worktree)
            .args(["show", "gate-as-probe", "--json"]),
    );
    assert_eq!(show["briefs"][1]["acceptance_probes"][0]["name"], "marker");
}

/// A file that exists was named deliberately, whatever its name looks like.
#[test]
fn probes_json_prefers_an_existing_path_over_inline_json() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "bracket-path"]));
    let worktree = repo.home.join(".worktrees/repo-bracket-path");
    let path = worktree.join("[probes].json");
    fs::write(
        &path,
        r#"[{"name":"from-file","command":"test -f marker.txt"}]"#,
    )
    .unwrap();
    repo.arc(&worktree)
        .args([
            "brief",
            "bracket-path",
            "--body-file",
            "-",
            "--probes-json",
            path.to_str().unwrap(),
        ])
        .write_stdin("contract v1\n")
        .assert()
        .success();
    let show = json_stdout(repo.arc(&worktree).args(["show", "bracket-path", "--json"]));
    assert_eq!(
        show["briefs"][0]["acceptance_probes"][0]["name"],
        "from-file"
    );
}

/// A brief based on the head under review asks for a Fail and a Pass at one
/// revision. Nothing at declaration time can tell that apart from the
/// legitimate rebind — re-recording a brief and re-snapshotting to correct a
/// probe declaration — so the impossibility is named where it is provable: at
/// the blocker, where the base is the head that shipped.
#[test]
fn check_names_a_probe_that_cannot_discharge() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "base-is-head"]));
    let worktree = repo.home.join(".worktrees/repo-base-is-head");
    repo.commit(&worktree, "marker.txt", "present\n", "feat: work");
    let head = repo.head(&worktree);
    repo.arc(&worktree)
        .args([
            "brief",
            "base-is-head",
            "--body-file",
            "-",
            "--base",
            &head,
            "--probes-json",
            r#"[{"name":"marker","command":"test -f marker.txt"}]"#,
        ])
        .write_stdin("contract v1\n")
        .assert()
        .success();
    repo.arc(&worktree)
        .args(["snapshot", "base-is-head"])
        .assert()
        .success();

    let status = json_stdout(
        repo.arc(&worktree)
            .args(["status", "base-is-head", "--json"]),
    );
    assert_eq!(status["probes"][0]["undischargeable"], true, "{status}");
    let check =
        json_stdout_any_status(
            repo.arc(&worktree)
                .args(["check", "base-is-head", "--json"]),
        );
    assert!(
        check["blockers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|blocker| blocker["blocker"] == "acceptance-probes-not-green"),
        "{check}"
    );

    let text = stdout_any_status(repo.arc(&worktree).args(["check", "base-is-head"]));
    assert!(text.contains("cannot discharge"), "{text}");
    let explained =
        stdout_any_status(
            repo.arc(&worktree)
                .args(["check", "base-is-head", "--explain"]),
        );
    assert!(explained.contains("cannot discharge"), "{explained}");

    // Evidence claiming both a Fail and a Pass at one revision is
    // contradictory, not a discharged probe.
    repo.arc(&worktree)
        .args([
            "verify",
            "base-is-head",
            "--probe",
            "marker",
            "--probe-phase",
            "baseline",
            "--attest",
            "--result",
            "fail",
            "--tested-revision",
            &head,
            "--execution-host",
            "elsewhere",
            "--runner",
            "baseline",
        ])
        .assert()
        .success();
    repo.arc(&worktree)
        .args([
            "verify",
            "base-is-head",
            "--probe",
            "marker",
            "--attest",
            "--result",
            "pass",
            "--tested-revision",
            &head,
            "--execution-host",
            "elsewhere",
            "--runner",
            "final",
        ])
        .assert()
        .success();
    let status = json_stdout(
        repo.arc(&worktree)
            .args(["status", "base-is-head", "--json"]),
    );
    assert_eq!(
        status["probes"][0]["discriminating_at_head"], false,
        "{status}"
    );
}

/// A change whose probe cannot discharge: brief v1 is based on the head under
/// review, and the patchset binds it. With `implementer`, that actor claims
/// the change, writes the work, and snapshots it with `snapshot_args`, as
/// delegated work does. Returns the change id, its worktree, and the revision
/// the work started from.
fn undischargeable_probe_change(
    repo: &Repo,
    implementer: Option<&str>,
    snapshot_args: &[&str],
) -> (String, PathBuf, String) {
    let as_implementer = |cmd: &mut AssertCommand| {
        if let Some(actor) = implementer {
            cmd.env("ARC_ACTOR", actor).env("ARC_ROLE", "implementer");
        }
    };
    stdout(repo.arc(&repo.root).args(["begin", "rebase-probe"]));
    let worktree = repo.home.join(".worktrees/repo-rebase-probe");
    if implementer.is_some() {
        let mut claim = repo.arc(&worktree);
        as_implementer(&mut claim);
        claim.args(["claim", "rebase-probe"]).assert().success();
    }
    let started_from = repo.head(&worktree);
    repo.commit(&worktree, "marker.txt", "present\n", "feat: work");
    let head = repo.head(&worktree);
    repo.arc(&worktree)
        .args([
            "brief",
            "rebase-probe",
            "--body-file",
            "-",
            "--base",
            &head,
            "--probes-json",
            r#"[{"name":"marker","command":"test -f 'marker.txt'"}]"#,
        ])
        .write_stdin("contract v1\n")
        .assert()
        .success();
    let mut snapshot = repo.arc(&worktree);
    as_implementer(&mut snapshot);
    snapshot
        .args(["snapshot", "rebase-probe"])
        .args(snapshot_args)
        .assert()
        .success();

    let status = json_stdout(
        repo.arc(&worktree)
            .args(["status", "rebase-probe", "--json"]),
    );
    assert_eq!(status["probes"][0]["undischargeable"], true, "{status}");
    assert_eq!(status["next_action"], "run_probe:marker", "{status}");
    let change = status["change_id"].as_str().unwrap().to_string();
    (change, worktree, started_from)
}

/// `check`'s `Next step:` line for the probe, without the code after it.
fn printed_probe_line(repo: &Repo, worktree: &Path) -> String {
    let text = stdout_any_status(repo.arc(worktree).args(["check", "rebase-probe"]));
    text.lines()
        .find_map(|line| line.strip_prefix("Next step: "))
        .and_then(|step| step.strip_suffix(" (run_probe:marker)"))
        .unwrap_or_else(|| panic!("no probe step:\n{text}"))
        .to_string()
}

/// The command in `check`'s `Next step:` line for the probe, without the
/// prose before it or the code after it.
fn printed_probe_step(repo: &Repo, worktree: &Path) -> String {
    let step = printed_probe_line(repo, worktree);
    step.split_once(": arc ")
        .map(|(_, rest)| format!("arc {rest}"))
        .unwrap_or_else(|| panic!("no command in {step:?}"))
}

/// The printed recovery with its placeholders filled the way a lead would.
fn filled_recovery(repo: &Repo, command: &str, started_from: &str) -> String {
    let body = repo.home.join("contract-next.md");
    fs::write(&body, "contract, rebased on where the work started\n").unwrap();
    let filled = command
        .replace("<file>", body.to_str().unwrap())
        .replace("<revision the work started from>", started_from)
        .replace(
            "<why v1 could not discharge its probes>",
            "v1 was based on the head under review",
        );
    assert!(!filled.contains('<'), "unfilled placeholder in {filled}");
    filled
}

/// The patchset's contributors as status reports them.
fn patchset_contributors(repo: &Repo, worktree: &Path) -> serde_json::Value {
    let status = json_stdout(
        repo.arc(worktree)
            .args(["status", "rebase-probe", "--json"]),
    );
    status["latest_patchset"]["contributors"].clone()
}

/// After the recovery, the patchset binds `brief_version` with the probes
/// carried over, and following `check` from the baseline phase discharges the
/// probe.
fn discharge_recovered_probe(
    repo: &Repo,
    worktree: &Path,
    change: &str,
    started_from: &str,
    brief_version: usize,
) {
    let status = json_stdout(
        repo.arc(worktree)
            .args(["status", "rebase-probe", "--json"]),
    );
    let probe = &status["probes"][0];
    assert_eq!(probe["brief_version"], brief_version, "{status}");
    assert_eq!(probe["command"], "test -f 'marker.txt'", "{status}");
    assert_eq!(probe["baseline_revision"], started_from, "{status}");
    assert!(probe.get("undischargeable").is_none(), "{status}");
    assert_eq!(status["next_action"], "run_probe:marker", "{status}");
    assert_eq!(
        printed_probe_step(repo, worktree),
        format!("arc verify {change} --probe marker --probe-phase baseline")
    );

    git(worktree, &["switch", "--detach", started_from]);
    repo.arc(worktree)
        .args([
            "verify",
            "rebase-probe",
            "--probe",
            "marker",
            "--probe-phase",
            "baseline",
        ])
        .assert()
        .success();
    git(worktree, &["switch", "arc/rebase-probe"]);
    repo.arc(worktree)
        .args(["verify", "rebase-probe", "--probe", "marker"])
        .assert()
        .success();
    let status = json_stdout(
        repo.arc(worktree)
            .args(["status", "rebase-probe", "--json"]),
    );
    assert_eq!(
        status["probes"][0]["discriminating_at_head"], true,
        "{status}"
    );
}

/// The recovery `check` prints for an undischargeable probe is a command that
/// works as printed once its placeholders are filled: it records a brief
/// version a probe can fail at, carries the probes over (quoting included),
/// and rebinds the patchset, after which the baseline phase is what is owed.
#[test]
fn undischargeable_probe_recovery_runs_as_printed() {
    let repo = Repo::new();
    let (change, worktree, started_from) = undischargeable_probe_change(&repo, None, &[]);
    let command = printed_probe_step(&repo, &worktree);
    assert!(
        command.starts_with(&format!("arc brief {change} --body-file <file> --base ")),
        "{command}"
    );
    assert!(
        command.ends_with(&format!(" && arc snapshot {change} --contributors=tester")),
        "{command}"
    );
    repo.arc_shell(&worktree, &filled_recovery(&repo, &command, &started_from))
        .assert()
        .success();
    discharge_recovered_probe(&repo, &worktree, &change, &started_from, 2);
}

/// Delegated work is snapshotted under the implementer's live claim, which
/// refuses a lead's unattributed snapshot. The printed recovery declares the
/// patchset's contributors, so it runs as printed for the lead.
#[test]
fn undischargeable_probe_recovery_runs_under_a_delegated_claim() {
    let repo = Repo::new();
    let (change, worktree, started_from) =
        undischargeable_probe_change(&repo, Some("delegate"), &[]);
    repo.arc(&worktree)
        .args(["snapshot", "rebase-probe"])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "requires --contributors or --solo",
        ));
    let command = printed_probe_step(&repo, &worktree);
    assert!(
        command.ends_with(&format!(
            " && arc snapshot {change} --contributors=delegate"
        )),
        "{command}"
    );
    repo.arc_shell(&worktree, &filled_recovery(&repo, &command, &started_from))
        .assert()
        .success();
    assert_eq!(
        patchset_contributors(&repo, &worktree),
        serde_json::json!(["delegate"])
    );
    discharge_recovered_probe(&repo, &worktree, &change, &started_from, 2);
}

/// Each contributor is its own `--contributors=` argument, so an identity
/// that begins with `-` stays a value and one with a space stays one name:
/// the rebound patchset declares exactly the set the earlier one did.
#[test]
fn undischargeable_probe_recovery_keeps_exact_identities() {
    let repo = Repo::new();
    let (change, worktree, started_from) =
        undischargeable_probe_change(&repo, Some("-dash"), &["--contributors=-dash,Jane Doe"]);
    let recorded = patchset_contributors(&repo, &worktree);
    assert_eq!(recorded, serde_json::json!(["-dash", "Jane Doe"]));
    let command = printed_probe_step(&repo, &worktree);
    assert!(
        command.ends_with(&format!(
            " && arc snapshot {change} --contributors=-dash --contributors='Jane Doe'"
        )),
        "{command}"
    );
    repo.arc_shell(&worktree, &filled_recovery(&repo, &command, &started_from))
        .assert()
        .success();
    assert_eq!(patchset_contributors(&repo, &worktree), recorded);
    discharge_recovered_probe(&repo, &worktree, &change, &started_from, 2);
}

/// `--contributors` splits on commas, so an identity holding one has no
/// exact spelling. The recovery leaves a placeholder and says why, rather
/// than print a command that would record two contributors in its place.
#[test]
fn undischargeable_probe_recovery_names_an_identity_it_cannot_spell() {
    let repo = Repo::new();
    let (change, worktree, _) = undischargeable_probe_change(&repo, Some("Doe, Jane"), &[]);
    let line = printed_probe_line(&repo, &worktree);
    assert!(
        line.contains(
            r#"with <contributors> chosen by hand: "Doe, Jane" has no exact --contributors spelling"#
        ),
        "{line}"
    );
    let command = printed_probe_step(&repo, &worktree);
    assert!(
        command.ends_with(&format!(
            " && arc snapshot {change} --contributors=<contributors>"
        )),
        "{command}"
    );
    assert!(!command.contains("Doe"), "{command}");
}

/// A recovery stopped after its brief leaves the patchset on the
/// undischargeable version. `check` then prints only the snapshot that binds
/// the later version, rather than a brief that would record another one.
#[test]
fn undischargeable_probe_recovery_resumes_at_the_snapshot() {
    let repo = Repo::new();
    let (change, worktree, started_from) =
        undischargeable_probe_change(&repo, Some("delegate"), &[]);
    let command = printed_probe_step(&repo, &worktree);
    let filled = filled_recovery(&repo, &command, &started_from);
    let (brief, _) = filled.split_once(" && ").unwrap();
    repo.arc_shell(&worktree, brief).assert().success();

    assert_eq!(
        printed_probe_line(&repo, &worktree),
        format!(
            "snapshot to bind the patchset to brief v2: arc snapshot {change} --contributors=delegate"
        )
    );
    let resumed = printed_probe_step(&repo, &worktree);
    repo.arc_shell(&worktree, &resumed).assert().success();
    discharge_recovered_probe(&repo, &worktree, &change, &started_from, 2);
}

/// A later brief that is itself based on the head under review would leave
/// the probe undischargeable once bound, so it does not shorten the recovery
/// to a snapshot: `check` prints the whole repair, which binds a third version.
#[test]
fn undischargeable_probe_recovery_repairs_a_later_brief_with_the_same_flaw() {
    let repo = Repo::new();
    let (change, worktree, started_from) =
        undischargeable_probe_change(&repo, Some("delegate"), &[]);
    repo.arc(&worktree)
        .args([
            "brief",
            "rebase-probe",
            "--body-file",
            "-",
            "--cause-note",
            "restating the contract",
            "--probes-json",
            r#"[{"name":"marker","command":"test -f 'marker.txt'"}]"#,
        ])
        .write_stdin("contract v2, based on the invoking HEAD\n")
        .assert()
        .success();

    let command = printed_probe_step(&repo, &worktree);
    assert!(
        command.starts_with(&format!("arc brief {change} --body-file <file> --base ")),
        "{command}"
    );
    repo.arc_shell(&worktree, &filled_recovery(&repo, &command, &started_from))
        .assert()
        .success();
    discharge_recovered_probe(&repo, &worktree, &change, &started_from, 3);
}

/// A gate and a probe are different objects reached by adjacent flags, so a
/// gate lookup that misses a name the brief declares names the right flag
/// instead of only the file it searched.
#[test]
fn verify_gate_miss_points_at_a_declared_probe() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "gate-miss"]));
    let worktree = repo.home.join(".worktrees/repo-gate-miss");
    repo.arc(&worktree)
        .args([
            "brief",
            "gate-miss",
            "--body-file",
            "-",
            "--probes-json",
            r#"[{"name":"marker","command":"test -f marker.txt"}]"#,
        ])
        .write_stdin("contract v1\n")
        .assert()
        .success();

    repo.arc(&worktree)
        .args(["verify", "gate-miss", "--gate", "marker"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("arc verify --probe marker"));

    // A name that is neither still reports only what it searched.
    repo.arc(&worktree)
        .args(["verify", "gate-miss", "--gate", "nowhere"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("arc verify --probe").not());
}

/// Commands that take the change as an optional positional accept `--change`
/// too, so a caller moving between them does not have to guess which spelling
/// this one wanted.
#[test]
fn change_flag_works_where_the_positional_does() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "flagged"]));
    let worktree = repo.home.join(".worktrees/repo-flagged");
    let positional = stdout(repo.arc(&worktree).args(["log", "flagged"]));
    let flagged = stdout(repo.arc(&worktree).args(["log", "--change", "flagged"]));
    assert_eq!(positional, flagged);
    assert!(!positional.trim().is_empty());

    // Two spellings naming different changes is a mistake, not a precedence
    // question — but a slug and a full ID for one change are one reference.
    stdout(repo.arc(&repo.root).args(["begin", "other"]));
    repo.arc(&worktree)
        .args(["log", "flagged", "--change", "other"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("they disagree"));
    let id = stdout(repo.arc(&worktree).args(["list", "--json"]));
    let id = serde_json::from_str::<serde_json::Value>(&id).unwrap();
    let full = id
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["change_id"].as_str().unwrap().to_string())
        .find(|row| row.starts_with("flagged-"))
        .unwrap();
    repo.arc(&worktree)
        .args(["log", "flagged", "--change", &full])
        .assert()
        .success();

    // Commands that resolve the change themselves take the flag too, and
    // refuse a disagreeing pair on the same terms.
    repo.arc(&worktree)
        .args(["--change", "flagged", "status", "--line"])
        .assert()
        .success();
    repo.arc(&worktree)
        .args(["--change", "other", "changelog", "flagged"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("they disagree"));

    // A command that refuses a change beside --tag has to see the flag in
    // order to refuse it.
    repo.arc(&worktree)
        .args(["--change", "flagged", "show", "--tag", "no-such-tag"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("not both"));

    // An optional positional that never called infer takes it too.
    repo.arc(&worktree)
        .args(["--change", "flagged", "integrate", "--dry-run"])
        .assert()
        .stderr(predicates::str::contains("provide a change").not());

    // A command with its own --change still binds it locally, and the pair it
    // refuses stays refused when the flag is given before the subcommand.
    repo.arc(&worktree)
        .args(["stats", "--change", "flagged", "--json"])
        .assert()
        .success();
    repo.arc(&worktree)
        .args(["--change", "flagged", "stats", "--tag", "anything"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("mutually exclusive"));
}

/// Evidence recorded against a commit describes a tree no checkout of that
/// commit reproduces whenever the worktree carried uncommitted work — which is
/// the ordinary shape of agent execution. The run is still recorded, because
/// discarding it would push loops toward not recording at all; it just does
/// not count as green.
#[test]
fn evidence_from_a_dirty_worktree_is_recorded_and_not_green() {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/gates.toml"),
        "[gates.unit]\ncommand = \"true\"\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/gates.toml"]);
    git(&repo.root, &["commit", "-m", "test: add gate"]);
    stdout(repo.arc(&repo.root).args(["begin", "dirty"]));
    let wt = repo.home.join(".worktrees/repo-dirty");
    repo.commit(&wt, "work.rs", "done\n", "feat: work");

    // Clean: the recorded tree is the commit's own, and the gate is green.
    repo.arc(&wt)
        .args(["verify", "dirty", "--gate", "unit"])
        .assert()
        .success();
    let status = json_stdout(repo.arc(&wt).args(["status", "dirty", "--json"]));
    let gate = &status["gates"][0];
    assert_eq!(gate["green_at_head"], true, "{status}");
    assert_eq!(gate["worktree_dirty"], false, "{status}");
    assert!(
        gate["tested_tree"].as_str().is_some_and(|t| t.len() == 40),
        "{status}"
    );

    // Dirty: recorded, displayed, and not green.
    fs::write(wt.join("work.rs"), "staged but uncommitted\n").unwrap();
    repo.arc(&wt)
        .args(["verify", "dirty", "--gate", "unit", "--rerun"])
        .assert()
        .success();
    let status = json_stdout(repo.arc(&wt).args(["status", "dirty", "--json"]));
    let gate = &status["gates"][0];
    assert_eq!(gate["result"], "pass", "{status}");
    assert_eq!(gate["worktree_dirty"], true, "{status}");
    assert_eq!(gate["green_at_head"], false, "{status}");

    // An untracked file is uncommitted work too.
    fs::write(wt.join("work.rs"), "done\n").unwrap();
    fs::write(wt.join("scratch.rs"), "not committed\n").unwrap();
    repo.arc(&wt)
        .args(["verify", "dirty", "--gate", "unit"])
        .assert()
        .success();
    let status = json_stdout(repo.arc(&wt).args(["status", "dirty", "--json"]));
    assert_eq!(status["gates"][0]["worktree_dirty"], true, "{status}");
}

/// Dirt stays fatal by default, so the exception is declared rather than
/// assumed. The waiver binds the way the evidence it excuses binds — to one
/// revision — so the next commit ends it instead of leaving a standing
/// exemption with no principal and no expiry.
#[test]
fn a_dirty_tree_waiver_lets_evidence_count_and_dies_at_the_next_commit() {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/gates.toml"),
        "[gates.unit]\ncommand = \"true\"\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/gates.toml"]);
    git(&repo.root, &["commit", "-m", "test: add gate"]);
    stdout(repo.arc(&repo.root).args(["begin", "waived"]));
    let wt = repo.home.join(".worktrees/repo-waived");
    repo.commit(&wt, "work.rs", "done\n", "feat: work");

    // An untracked file nobody added: dirty, recorded, and not green.
    fs::write(wt.join("scratch.rs"), "not committed\n").unwrap();
    repo.arc(&wt)
        .args(["verify", "waived", "--gate", "unit"])
        .assert()
        .success();
    let status = json_stdout(repo.arc(&wt).args(["status", "waived", "--json"]));
    assert_eq!(status["gates"][0]["green_at_head"], false, "{status}");

    // A waiver must say why: excusing the gate with no stated reason records
    // the exemption and loses the only thing a reviewer could disagree with.
    repo.arc(&wt)
        .args(["verify", "waived", "--gate", "unit", "--waive-dirty", "   "])
        .assert()
        .failure()
        .stderr(predicates::str::contains(concat!(
            "error: --waive-dirty must say why dirty evidence should count; ",
            "an empty reason waives the gate without recording a reason\n",
        )));

    // Declared: the same dirty evidence now counts, and the waiver is visible
    // to whoever reviews the change.
    repo.arc(&wt)
        .args([
            "verify",
            "waived",
            "--gate",
            "unit",
            "--waive-dirty",
            "untracked fixture the build does not read",
        ])
        .assert()
        .success();
    let status = json_stdout(repo.arc(&wt).args(["status", "waived", "--json"]));
    assert_eq!(status["gates"][0]["worktree_dirty"], true, "{status}");
    assert_eq!(status["gates"][0]["green_at_head"], true, "{status}");
    assert_eq!(
        status["dirty_tree_waiver"]["reason"], "untracked fixture the build does not read",
        "{status}"
    );

    // The next commit ends it. Evidence recorded dirty at the new head is not
    // excused by a waiver declared against the old one.
    repo.commit(&wt, "more.rs", "more\n", "feat: more");
    fs::write(wt.join("scratch2.rs"), "still not committed\n").unwrap();
    repo.arc(&wt)
        .args(["verify", "waived", "--gate", "unit"])
        .assert()
        .success();
    let status = json_stdout(repo.arc(&wt).args(["status", "waived", "--json"]));
    assert_eq!(status["gates"][0]["green_at_head"], false, "{status}");
    assert!(status["dirty_tree_waiver"].is_null(), "{status}");
}

/// Parallel verification requires a clean change worktree and refuses
/// `--waive-dirty`; a dirty worktree (tracked or untracked) is refused cleanly
/// without recording a run or creating temporary worktrees, and a standing
/// dirty-tree waiver never greens evidence whose cleanliness is unknown.
#[test]
fn parallel_refuses_dirty_worktree_and_waiver_cannot_green_unknown_cleanliness() {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/gates.toml"),
        "[gates.unit]\ncommand = \"true\"\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/gates.toml"]);
    git(&repo.root, &["commit", "-m", "test: add gate"]);
    let begin = stdout(repo.arc(&repo.root).args(["begin", "unknown-prov"]));
    let change_id = begin
        .lines()
        .find_map(|line| line.strip_prefix("change: "))
        .unwrap()
        .to_string();
    let wt = repo.home.join(".worktrees/repo-unknown-prov");
    repo.commit(&wt, "work.rs", "done\n", "feat: work");
    fs::write(wt.join("scratch.rs"), "not committed\n").unwrap();
    let worktrees_before = git_out(&repo.root, &["worktree", "list", "--porcelain"]);

    // Asking for --waive-dirty with --parallel is refused cleanly.
    repo.arc(&wt)
        .args([
            "verify",
            "unknown-prov",
            "--all",
            "--parallel",
            "--waive-dirty",
            "untracked fixture",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "--waive-dirty cannot be combined with --parallel",
        ));

    // Running --parallel on a dirty worktree (untracked file) is refused cleanly
    // before creating temporary worktrees or recording a verification run.
    repo.arc(&wt)
        .args(["verify", "unknown-prov", "--all", "--parallel"])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "--parallel requires a clean worktree at HEAD",
        ));
    assert_eq!(
        git_out(&repo.root, &["worktree", "list", "--porcelain"]),
        worktrees_before
    );
    let runs = stdout(repo.arc(&wt).args([
        "events",
        "--change",
        "unknown-prov",
        "--type",
        "verification-run-started",
    ]));
    assert!(runs.trim().is_empty(), "{runs}");

    // Even with a standing dirty-tree waiver at HEAD, --parallel still refuses
    // a dirty worktree (tracked or untracked).
    repo.arc(&wt)
        .args([
            "verify",
            "unknown-prov",
            "--gate",
            "unit",
            "--waive-dirty",
            "untracked fixture",
        ])
        .assert()
        .success();
    repo.arc(&wt)
        .args(["verify", "unknown-prov", "--all", "--parallel", "--rerun"])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "--parallel requires a clean worktree at HEAD",
        ));
    fs::remove_file(wt.join("scratch.rs")).unwrap();
    fs::write(wt.join("work.rs"), "modified\n").unwrap();
    repo.arc(&wt)
        .args(["verify", "unknown-prov", "--all", "--parallel", "--rerun"])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "--parallel requires a clean worktree at HEAD",
        ));

    // And a standing waiver never greens legacy evidence whose recorded
    // cleanliness is unknown (`worktree_dirty: null`).
    rewrite_event(&repo, &change_id, "verification-recorded", |value| {
        value["worktree_dirty"] = serde_json::Value::Null;
    });
    let status = json_stdout(repo.arc(&wt).args(["status", "unknown-prov", "--json"]));
    let gate = &status["gates"][0];
    assert!(gate["worktree_dirty"].is_null(), "{status}");
    assert_eq!(gate["green_at_head"], false, "{status}");
    let resume = stdout(repo.arc(&wt).args(["catchup", "unknown-prov"]));
    assert!(resume.contains("gates: 0/1 green"), "{resume}");
    let check_out = repo
        .arc(&wt)
        .args(["check", "unknown-prov"])
        .assert()
        .code(3)
        .get_output()
        .stdout
        .clone();
    let check = String::from_utf8_lossy(&check_out);
    assert!(
        check.contains("not green at head: the worktree's cleanliness was not recorded"),
        "{check}"
    );
}

/// One bool could not say which kind of dirt wedged the gate, so the premise
/// that this fires overwhelmingly on untracked-only dirt was unmeasurable and
/// a waiver reason had to be written from memory.
#[test]
fn recorded_evidence_separates_tracked_dirt_from_untracked() {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/gates.toml"),
        "[gates.unit]\ncommand = \"true\"\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/gates.toml"]);
    git(&repo.root, &["commit", "-m", "test: add gate"]);
    stdout(repo.arc(&repo.root).args(["begin", "split"]));
    let wt = repo.home.join(".worktrees/repo-split");
    repo.commit(&wt, "work.rs", "done\n", "feat: work");

    // Untracked only.
    fs::write(wt.join("scratch.rs"), "not committed\n").unwrap();
    repo.arc(&wt)
        .args(["verify", "split", "--gate", "unit"])
        .assert()
        .success();
    let status = json_stdout(repo.arc(&wt).args(["status", "split", "--json"]));
    let gate = &status["gates"][0];
    assert_eq!(gate["worktree_dirty"], true, "{status}");
    assert_eq!(gate["worktree_dirty_tracked"], false, "{status}");
    assert_eq!(gate["worktree_dirty_untracked"], true, "{status}");

    // Tracked as well.
    fs::write(wt.join("work.rs"), "edited\n").unwrap();
    repo.arc(&wt)
        .args(["verify", "split", "--gate", "unit"])
        .assert()
        .success();
    let status = json_stdout(repo.arc(&wt).args(["status", "split", "--json"]));
    let gate = &status["gates"][0];
    assert_eq!(gate["worktree_dirty_tracked"], true, "{status}");
    assert_eq!(gate["worktree_dirty_untracked"], true, "{status}");
}

/// A gate whose evidence cannot be reused reads `pass` in every raw result
/// field, so a caller who is only shown the result concludes the opposite of
/// what readiness concluded. Every human-facing surface names the reason, and
/// the next step names the tree rather than another run against it — re-running
/// a gate on a still-dirty tree records the same unusable evidence forever.
#[test]
fn dirty_gate_evidence_is_named_by_resume_check_and_the_next_action() {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/gates.toml"),
        "[gates.unit]\ncommand = \"true\"\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/gates.toml"]);
    git(&repo.root, &["commit", "-m", "test: add gate"]);
    stdout(repo.arc(&repo.root).args(["begin", "named"]));
    let wt = repo.home.join(".worktrees/repo-named");
    repo.commit(&wt, "work.rs", "done\n", "feat: work");
    repo.arc(&wt).args(["snapshot", "named"]).assert().success();
    fs::write(wt.join("scratch.rs"), "untracked\n").unwrap();
    repo.arc(&wt)
        .args(["verify", "named", "--gate", "unit"])
        .assert()
        .success();

    let resume = stdout(repo.arc(&wt).args(["catchup", "named"]));
    assert!(
        resume.contains("(dirty)")
            && resume.contains("gates: 0/1 green (failing: unit)")
            && resume.contains("(clean_worktree:unit)"),
        "{resume}"
    );

    let check = String::from_utf8(
        repo.arc(&wt)
            .args(["check", "named"])
            .assert()
            // Not the gate exit code: an unapproved head outranks a gate that
            // is not green, and this change has no verdict. Pinning 3 keeps
            // that precedence asserted rather than accepting either code.
            .code(3)
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    assert!(
        check.contains("not green at head: evidence recorded on a dirty worktree"),
        "{check}"
    );

    let status = json_stdout(repo.arc(&wt).args(["status", "named", "--json"]));
    assert_eq!(status["next_action"], "clean_worktree:unit", "{status}");

    // `show` renders the same evidence as history; it must not read `Pass`
    // beside a summary saying the gate is not green.
    let shown = stdout(repo.arc(&wt).args(["show", "named"]));
    assert!(
        shown.contains("not reusable as evidence: the worktree was dirty"),
        "{shown}"
    );

    // Cleaning the tree at the same head is what the advice asked for, and it
    // must change the advice: the stale evidence can only be replaced by a
    // rerun, which cleaning cannot do.
    fs::remove_file(wt.join("scratch.rs")).unwrap();
    let status = json_stdout(repo.arc(&wt).args(["status", "named", "--json"]));
    assert_eq!(status["next_action"], "run_gate:unit", "{status}");
    assert_eq!(status["gates"][0]["green_at_head"], false, "{status}");

    // Only the rerun clears the gate.
    repo.arc(&wt)
        .args(["verify", "named", "--gate", "unit"])
        .assert()
        .success();
    let resume = stdout(repo.arc(&wt).args(["catchup", "named"]));
    assert!(
        resume.contains("(clean)") && !resume.contains("gates:"),
        "{resume}"
    );

    // A failing gate on a dirty tree is still told to clean first: while the
    // tree is dirty no run produces usable evidence, whatever the result. The
    // advice terminates because it reads the live tree — once clean, it is the
    // rerun.
    fs::write(
        repo.root.join(".arc/gates.toml"),
        "[gates.unit]\ncommand = \"test ! -e scratch.rs\"\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/gates.toml"]);
    git(
        &repo.root,
        &["commit", "-m", "test: a gate the untracked file fails"],
    );
    git(&wt, &["merge", "--no-edit", "master"]);
    stdout(repo.arc(&wt).args(["snapshot", "named"]));
    fs::write(wt.join("scratch.rs"), "untracked again\n").unwrap();
    repo.arc(&wt)
        .args(["verify", "named", "--gate", "unit"])
        .assert()
        .failure();
    let status = json_stdout(repo.arc(&wt).args(["status", "named", "--json"]));
    let gate = &status["gates"][0];
    assert_eq!(gate["result"], "fail", "{status}");
    assert_eq!(gate["worktree_dirty"], true, "{status}");
    assert_eq!(gate["revision"], status["current_head"], "{status}");
    assert_eq!(status["head_matches_latest_patchset"], true, "{status}");
    assert_eq!(status["next_action"], "clean_worktree:unit", "{status}");

    // This gate fails *only* because of the untracked file, which is the case
    // a rerun could never clear. Cleaning, then rerunning, reaches green —
    // and the advice walks exactly that path.
    fs::remove_file(wt.join("scratch.rs")).unwrap();
    let status = json_stdout(repo.arc(&wt).args(["status", "named", "--json"]));
    assert_eq!(status["next_action"], "run_gate:unit", "{status}");
    repo.arc(&wt)
        .args(["verify", "named", "--gate", "unit"])
        .assert()
        .success();
    let status = json_stdout(repo.arc(&wt).args(["status", "named", "--json"]));
    assert_eq!(status["gates"][0]["green_at_head"], true, "{status}");
}

/// Re-snapshotting at the same head is how a patchset binds to a corrected
/// brief. Counting that as a revision cycle would inflate the rework signal
/// for exactly the leads careful enough to correct one.
#[test]
fn a_rebind_is_not_a_rework_round() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "rebound"]));
    let wt = repo.home.join(".worktrees/repo-rebound");
    repo.arc(&wt)
        .args(["brief", "rebound", "--body-file", "-"])
        .write_stdin("contract v1\n")
        .assert()
        .success();
    repo.commit(&wt, "work.rs", "done\n", "feat: work");
    stdout(repo.arc(&wt).args(["snapshot", "rebound"]));
    repo.arc(&wt)
        .args([
            "review",
            "rebound",
            "--verdict",
            "changes-requested",
            "--cause",
            "brief",
        ])
        .assert()
        .success();

    // Correct the brief and rebind: the code has not moved.
    repo.arc(&wt)
        .args([
            "brief",
            "rebound",
            "--body-file",
            "-",
            "--cause-note",
            "the brief was wrong",
        ])
        .write_stdin("contract v2\n")
        .assert()
        .success();
    stdout(repo.arc(&wt).args(["snapshot", "rebound"]));
    repo.arc(&wt)
        .args(["review", "rebound", "--verdict", "approved"])
        .assert()
        .success();

    let stats = json_stdout(
        repo.arc(&wt)
            .args(["stats", "--change", "rebound", "--json"]),
    );
    assert_eq!(stats["changes"][0]["patchset_count"], 2, "{stats}");
    assert_eq!(stats["changes"][0]["completed_rework_rounds"], 0, "{stats}");
    assert_eq!(stats["changes"][0]["reworked"], false, "{stats}");

    // A later round that does move the code does not retroactively change
    // what the rebind was.
    repo.commit(&wt, "work.rs", "revised\n", "fix: revise");
    stdout(repo.arc(&wt).args(["snapshot", "rebound"]));
    repo.arc(&wt)
        .args(["review", "rebound", "--verdict", "approved"])
        .assert()
        .success();
    let stats = json_stdout(
        repo.arc(&wt)
            .args(["stats", "--change", "rebound", "--json"]),
    );
    assert_eq!(stats["changes"][0]["patchset_count"], 3, "{stats}");
    assert_eq!(stats["changes"][0]["completed_rework_rounds"], 0, "{stats}");
}

/// A request is answered by the patchset that follows it, so a later round
/// approving a patchset that happens to share the requested head does not
/// erase the revision cycle in between.
#[test]
fn a_rework_round_is_paired_with_the_patchset_that_answers_it() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "paired"]));
    let wt = repo.home.join(".worktrees/repo-paired");
    repo.commit(&wt, "work.rs", "first\n", "feat: first");
    stdout(repo.arc(&wt).args(["snapshot", "paired"]));
    repo.arc(&wt)
        .args([
            "review",
            "paired",
            "--verdict",
            "changes-requested",
            "--cause",
            "executor",
        ])
        .assert()
        .success();

    repo.commit(&wt, "work.rs", "second\n", "fix: revise");
    stdout(repo.arc(&wt).args(["snapshot", "paired"]));
    repo.arc(&wt)
        .args(["review", "paired", "--verdict", "approved"])
        .assert()
        .success();

    let stats = json_stdout(
        repo.arc(&wt)
            .args(["stats", "--change", "paired", "--json"]),
    );
    assert_eq!(stats["changes"][0]["completed_rework_rounds"], 1, "{stats}");
    assert_eq!(stats["changes"][0]["reworked"], true, "{stats}");
}

/// The recorded tree is kept reachable by a ref. A tree named only in the
/// ledger is a string, and Git does not read JSON.
#[test]
fn a_recorded_tree_survives_garbage_collection() {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/gates.toml"),
        "[gates.unit]\ncommand = \"true\"\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/gates.toml"]);
    git(&repo.root, &["commit", "-m", "test: add gate"]);
    stdout(repo.arc(&repo.root).args(["begin", "durable"]));
    let wt = repo.home.join(".worktrees/repo-durable");
    repo.commit(&wt, "work.rs", "done\n", "feat: work");
    fs::write(wt.join("scratch.rs"), "uncommitted\n").unwrap();
    repo.arc(&wt)
        .args(["verify", "durable", "--gate", "unit"])
        .assert()
        .success();

    let status = json_stdout(repo.arc(&wt).args(["status", "durable", "--json"]));
    let tree = status["gates"][0]["tested_tree"]
        .as_str()
        .unwrap()
        .to_string();
    git(&repo.root, &["reflog", "expire", "--expire=now", "--all"]);
    git(&repo.root, &["gc", "--prune=now", "--quiet"]);
    assert!(
        std::process::Command::new("git")
            .args(["cat-file", "-e", &tree])
            .current_dir(&repo.root)
            .status()
            .unwrap()
            .success(),
        "{tree} was collected"
    );

    // A pin that outlives the change forever would grow a ref per run. What
    // survives integration is what is not already reachable from what shipped.
    let refs_before = stdout_lines(&repo.root, "refs/arc/tree/");
    assert!(!refs_before.is_empty(), "{refs_before:?}");
    fs::remove_file(wt.join("scratch.rs")).unwrap();
    stdout(repo.arc(&wt).args(["snapshot", "durable"]));
    repo.arc(&wt)
        .args(["verify", "durable", "--gate", "unit"])
        .assert()
        .success();
    repo.arc(&wt)
        .args(["review", "durable", "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&wt)
        .args(["integrate", "durable"])
        .assert()
        .success();
    let kept = stdout_lines(&repo.root, "refs/arc/tree/");
    // The clean tree is now reachable from the integration commit and is
    // released; the dirty one never was, so it stays pinned.
    assert!(kept.len() < refs_before.len() + 1, "{kept:?}");
    assert!(
        std::process::Command::new("git")
            .args(["cat-file", "-e", &tree])
            .current_dir(&repo.root)
            .status()
            .unwrap()
            .success(),
        "the dirty tree {tree} must stay pinned"
    );
}

fn stdout_lines(cwd: &std::path::Path, prefix: &str) -> Vec<String> {
    let out = std::process::Command::new("git")
        .args(["for-each-ref", "--format=%(refname)", prefix])
        .current_dir(cwd)
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::to_string)
        .collect()
}

/// A change without a checkout cannot run gates in a primary checkout that
/// has moved past the change head; the refusal names a checkout to create.
#[test]
fn a_gate_run_away_from_the_change_head_is_refused_with_the_step_that_fixes_it() {
    let repo = Repo::new();
    write_two_gates(&repo, "true", "true");
    begin_without_checkout(&repo, "checkoutless", &[]);
    repo.commit(
        &repo.root,
        "moved.txt",
        "primary moved on",
        "chore: move on",
    );

    repo.arc(&repo.root)
        .args(["verify", "checkoutless", "--gate", "alpha"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("has no checkout"))
        .stderr(predicates::str::contains("git worktree add"))
        .stderr(predicates::str::contains("--attest --tested-revision"));

    // No evidence was recorded, so nothing landed at a revision status ignores.
    let events = stdout(repo.arc(&repo.root).args([
        "events",
        "--change",
        "checkoutless",
        "--type",
        "verification-recorded",
    ]));
    assert!(events.trim().is_empty(), "{events}");
}

/// A change that does have a checkout needs no refusal: its gates belong to
/// that checkout whichever one the caller stands in, and the evidence lands
/// at its head where status counts it.
#[test]
fn a_gate_run_from_another_checkout_runs_in_the_change_worktree() {
    let repo = Repo::new();
    write_two_gates(&repo, "true", "true");
    stdout(repo.arc(&repo.root).args(["begin", "elsewhere"]));
    let worktree = repo.home.join(".worktrees/repo-elsewhere");
    repo.commit(
        &repo.root,
        "moved.txt",
        "primary moved on",
        "chore: move on",
    );

    repo.arc(&repo.root)
        .args(["verify", "elsewhere", "--all"])
        .assert()
        .success()
        .stdout(predicates::str::contains(format!(
            "running in {}",
            worktree.display()
        )))
        .stdout(predicates::str::contains("gates: 2/2 pass"));

    let events = stdout(repo.arc(&repo.root).args([
        "events",
        "--change",
        "elsewhere",
        "--type",
        "verification-recorded",
    ]));
    let first: serde_json::Value =
        serde_json::from_str(events.lines().next().expect("alpha ran")).unwrap();
    assert_eq!(first["revision"], repo.head(&worktree), "{first}");
}

/// Attestation is the documented escape for evidence arc did not run, and it
/// carries its own revision, so the refusal must not reach it.
#[test]
fn attested_evidence_is_exempt_from_the_change_head_check() {
    let repo = Repo::new();
    write_two_gates(&repo, "true", "true");
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "attested", "--no-worktree"]),
    );
    let change_head = repo.head(&repo.root);
    repo.commit(
        &repo.root,
        "moved.txt",
        "primary moved on",
        "chore: move on",
    );

    repo.arc(&repo.root)
        .args([
            "verify",
            "attested",
            "--gate",
            "alpha",
            "--attest",
            "--result",
            "pass",
            "--tested-revision",
            &change_head,
            "--execution-host",
            "runner-1",
            "--runner",
            "ci",
        ])
        .assert()
        .success();
}

/// A probe at its default Final phase records evidence status counts only at
/// the patchset head, so it belongs to the change's checkout exactly as a gate
/// does. Only a baseline probe belongs off the head.
#[test]
fn a_final_probe_run_from_another_checkout_records_at_the_change_head() {
    let repo = Repo::new();
    let change_id = opened_change_id(&stdout(
        repo.arc(&repo.root).args(["begin", "final-probe-head"]),
    ));
    let worktree = repo.home.join(".worktrees/repo-final-probe-head");
    let probes = worktree.join("probes.json");
    fs::write(
        &probes,
        r#"[{"name":"marker-exists","command":"test -f probe-marker.txt"}]"#,
    )
    .unwrap();
    repo.arc(&worktree)
        .args([
            "brief",
            "final-probe-head",
            "--body-file",
            "-",
            "--probes-json",
            probes.to_str().unwrap(),
        ])
        .write_stdin("probe contract\n")
        .assert()
        .success();
    repo.commit(
        &repo.root,
        "moved.txt",
        "primary moved on",
        "chore: move on",
    );

    repo.arc(&repo.root)
        .args(["verify", "final-probe-head", "--probe", "marker-exists"])
        .assert()
        .failure();

    // The evidence sits at the change's head, where status counts it, rather
    // than at the head of the checkout the command was typed in.
    let events = stdout(repo.arc(&repo.root).args([
        "events",
        "--change",
        &change_id,
        "--type",
        "verification-recorded",
    ]));
    let recorded: serde_json::Value =
        serde_json::from_str(events.lines().next().expect("the probe ran")).unwrap();
    assert_eq!(recorded["revision"], repo.head(&worktree), "{recorded}");
    assert_ne!(recorded["revision"], repo.head(&repo.root), "{recorded}");
}

/// A baseline probe is the one evidence kind that must sit off the change
/// head, so the refusal must not reach it. It has its own, stricter rule.
#[test]
fn a_baseline_probe_still_runs_at_the_brief_base_revision() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "baseline-probe-head"]));
    let worktree = repo.home.join(".worktrees/repo-baseline-probe-head");
    let probes = worktree.join("probes.json");
    fs::write(
        &probes,
        r#"[{"name":"marker-exists","command":"test -f probe-marker.txt"}]"#,
    )
    .unwrap();
    repo.arc(&worktree)
        .args([
            "brief",
            "baseline-probe-head",
            "--body-file",
            "-",
            "--probes-json",
            probes.to_str().unwrap(),
        ])
        .write_stdin("probe contract\n")
        .assert()
        .success();

    let before = git_out(&worktree, &["worktree", "list", "--porcelain"]);
    repo.arc(&worktree)
        .args([
            "verify",
            "baseline-probe-head",
            "--probe",
            "marker-exists",
            "--probe-phase",
            "baseline",
        ])
        .assert()
        .success()
        .stderr(predicates::str::contains("baseline scratch checkout:").not());
    assert_eq!(
        git_out(&worktree, &["worktree", "list", "--porcelain"]),
        before
    );
}

/// Attestation is the caller's assertion, so arc takes the revision it is
/// given — but evidence off the change head is ignored exactly as it is for a
/// gate arc ran itself, and silence is what makes that a trap.
#[test]
fn attesting_off_the_change_head_warns_that_the_evidence_will_not_count() {
    let repo = Repo::new();
    write_two_gates(&repo, "true", "true");
    begin_without_checkout(&repo, "attest-off-head", &[]);
    repo.commit(
        &repo.root,
        "moved.txt",
        "primary moved on",
        "chore: move on",
    );
    let off_head = repo.head(&repo.root);

    repo.arc(&repo.root)
        .args([
            "verify",
            "attest-off-head",
            "--gate",
            "alpha",
            "--attest",
            "--result",
            "pass",
            "--tested-revision",
            &off_head,
            "--execution-host",
            "runner-1",
            "--runner",
            "ci",
        ])
        .assert()
        .success()
        .stderr(predicates::str::contains("will not discharge the gate"));
}

/// A checkout in the wrong state is not a missing checkout: advising
/// `git worktree add` beside a worktree that already exists is advice that
/// cannot be followed, which is the class of bug this change exists to close.
#[test]
fn a_detached_head_in_the_change_worktree_is_not_reported_as_having_no_checkout() {
    let repo = Repo::new();
    write_two_gates(&repo, "true", "true");
    stdout(repo.arc(&repo.root).args(["begin", "detached-here"]));
    let worktree = repo.home.join(".worktrees/repo-detached-here");
    repo.commit(&worktree, "work.txt", "work", "feat: work");
    git(&worktree, &["checkout", "--detach", "HEAD~1"]);

    for cwd in [&worktree, &repo.root] {
        repo.arc(cwd)
            .args(["verify", "detached-here", "--gate", "alpha"])
            .assert()
            .failure()
            .stderr(predicates::str::contains(format!(
                "{} but that worktree's HEAD is not its branch head",
                worktree.display()
            )))
            .stderr(predicates::str::contains(format!(
                "git -C {} checkout arc/detached-here",
                worktree.display()
            )))
            .stderr(predicates::str::contains("has no checkout").not());
    }
}

/// The ledger records whatever worktree path it was given, so a change opened
/// through a symlinked path stores the unresolved one while the caller's cwd
/// is always the kernel-resolved path. A lexical comparison of the two falls
/// through to the "no checkout" diagnosis, advising `git worktree add` beside
/// the checkout the caller is standing in.
#[test]
fn a_worktree_recorded_through_a_symlink_still_diagnoses_the_wrong_checkout_state() {
    let repo = Repo::new();
    write_two_gates(&repo, "true", "true");
    let real = repo.home.join("real-worktrees");
    fs::create_dir_all(&real).unwrap();
    let link = repo.home.join("linked-worktrees");
    std::os::unix::fs::symlink(&real, &link).unwrap();

    stdout(repo.arc(&repo.root).args([
        "begin",
        "linked-here",
        "--worktree",
        link.join("wt").to_str().unwrap(),
    ]));
    let worktree = real.join("wt");
    repo.commit(&worktree, "work.txt", "work", "feat: work");
    git(&worktree, &["checkout", "--detach", "HEAD~1"]);

    repo.arc(&worktree)
        .args(["verify", "linked-here", "--gate", "alpha"])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "but that worktree's HEAD is not its branch head",
        ))
        .stderr(predicates::str::contains("has no checkout").not());
}

/// A change declaring a gate that fails until a marker is committed, beside a
/// gate that only ever passes. Returns the change ID and the failing
/// evidence's event ID, with the fix committed and the gate not yet rerun.
fn change_with_a_fixed_gate(repo: &Repo, slug: &str) -> (String, String) {
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/gates.toml"),
        "[gates.fixable]\ncommand = \"test -f marker\"\n[gates.plain]\ncommand = \"true\"\n",
    )
    .unwrap();
    git(&repo.root, &["add", "."]);
    git(&repo.root, &["commit", "-m", "gates"]);
    let begun =
        stdout(
            repo.arc(&repo.root)
                .args(["begin", slug, "--no-worktree", "--target", "master"]),
        );
    let change_id = begun
        .lines()
        .find_map(|line| line.strip_prefix("change: "))
        .expect("begin names the change")
        .to_string();

    repo.arc(&repo.root)
        .args(["verify", slug, "--gate", "fixable"])
        .assert()
        .code(1);
    let failing = last_verification_event_id(repo, slug, "fail");
    repo.commit(&repo.root, "marker", "", "fix: add marker");
    (change_id, failing)
}

fn last_verification_event_id(repo: &Repo, slug: &str, result: &str) -> String {
    let events = stdout(repo.arc(&repo.root).args([
        "events",
        "--change",
        slug,
        "--type",
        "verification-recorded",
    ]));
    events
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .rfind(|event| event["result"] == result)
        .expect("a verification with that result")["event_id"]
        .as_str()
        .unwrap()
        .to_string()
}

fn last_gate_verification_event_id(repo: &Repo, slug: &str, gate: &str, result: &str) -> String {
    let events = stdout(repo.arc(&repo.root).args([
        "events",
        "--change",
        slug,
        "--type",
        "verification-recorded",
    ]));
    events
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .rfind(|event| event["result"] == result && event["gate"] == gate)
        .expect("a verification of that gate with that result")["event_id"]
        .as_str()
        .unwrap()
        .to_string()
}

fn gate_row(repo: &Repo, slug: &str, name: &str) -> serde_json::Value {
    let status: serde_json::Value =
        serde_json::from_str(&stdout(repo.arc(&repo.root).args(["status", slug]))).unwrap();
    status["gates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|gate| gate["name"] == name)
        .expect("gate row")
        .clone()
}

#[test]
fn a_falsified_pass_records_the_failure_it_answers() {
    let repo = Repo::new();
    let (_, failing) = change_with_a_fixed_gate(&repo, "falsified");

    repo.arc(&repo.root)
        .args([
            "verify",
            "falsified",
            "--gate",
            "fixable",
            "--falsified-by",
            &failing,
            "--predicted",
            "marker absent",
        ])
        .assert()
        .success();

    let events = stdout(repo.arc(&repo.root).args([
        "events",
        "--change",
        "falsified",
        "--type",
        "verification-recorded",
    ]));
    let recorded: serde_json::Value =
        serde_json::from_str(events.lines().next_back().unwrap()).unwrap();
    assert_eq!(recorded["result"], "pass");
    assert_eq!(recorded["falsification"]["event_id"], failing.as_str());
    assert_eq!(
        recorded["falsification"]["predicted_reason"],
        "marker absent"
    );
    // The revision is read from the referenced failure, never from the caller,
    // so the two halves of the reference cannot disagree.
    let failed_at = stdout(repo.arc(&repo.root).args([
        "events",
        "--change",
        "falsified",
        "--type",
        "verification-recorded",
    ]))
    .lines()
    .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
    .find(|event| event["event_id"] == failing.as_str())
    .unwrap()["revision"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(recorded["falsification"]["revision"], failed_at.as_str());
}

fn raw_events(repo: &Repo, change: &str) -> Vec<serde_json::Value> {
    let mut paths = fs::read_dir(event_dir(repo, change))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect::<Vec<_>>();
    paths.sort();
    paths
        .into_iter()
        .map(|path| serde_json::from_slice(&fs::read(path).unwrap()).unwrap())
        .collect()
}

fn rewritten_failure(repo: &Repo, slug: &str) -> (String, String, String, String, String) {
    repo.declare_gates_locally("[gates.fixable]\ncommand = 'test \"$(cat value)\" = fixed'\n");
    let change = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        slug,
        "--no-worktree",
    ])));
    repo.commit(&repo.root, "value", "broken", "feat: value");
    let old = repo.head(&repo.root);
    repo.arc(&repo.root)
        .args(["verify", slug, "--gate", "fixable"])
        .assert()
        .code(1);
    let failure = last_verification_event_id(repo, slug, "fail");
    fs::write(repo.root.join("value"), "fixed").unwrap();
    git(&repo.root, &["add", "value"]);
    git(&repo.root, &["commit", "--amend", "--no-edit"]);
    let new = repo.head(&repo.root);
    let map_event = record_failure_rewrite(repo, &old, &new);
    (change, failure, old, new, map_event)
}

fn record_failure_rewrite(repo: &Repo, old: &str, new: &str) -> String {
    let map = repo.home.join("failure-map");
    fs::write(&map, format!("{old} {new}\n")).unwrap();
    let recorded = stdout(repo.arc(&repo.root).args([
        "history",
        "rewrite",
        "--map",
        map.to_str().unwrap(),
        "--reason",
        "commit amendment",
    ]));
    recorded
        .lines()
        .find_map(|line| line.strip_prefix("event: "))
        .unwrap()
        .to_string()
}

fn answer_rewritten_failure(repo: &Repo, slug: &str, failure: &str) {
    repo.arc(&repo.root)
        .args([
            "verify",
            slug,
            "--gate",
            "fixable",
            "--falsified-by",
            failure,
            "--predicted",
            "broken value",
        ])
        .assert()
        .success();
}

#[test]
fn rewrite_safe_falsification_records_the_original_failure_revision() {
    let repo = Repo::new();
    let (change, failure, old, new, map) = rewritten_failure(&repo, "rewrite-failure");
    answer_rewritten_failure(&repo, "rewrite-failure", &failure);
    let raw = raw_events(&repo, &change);
    let passing = raw.iter().find(|event| event["result"] == "pass").unwrap();
    assert_eq!(passing["revision"], new);
    assert_eq!(passing["falsification"]["revision"], old);
    assert_eq!(
        gate_row(&repo, "rewrite-failure", "fixable")["result"],
        "pass"
    );
    repo.arc(&repo.root)
        .args(["verify", "rewrite-failure", "--all"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["history", "withdraw", &map, "--reason", "withdraw mapping"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["status", "rewrite-failure"])
        .assert()
        .success();
}

/// Claim: a falsification reference storing the failure's rewritten revision
/// is recovered through an active map, set aside and reported while that map
/// is withdrawn, and recovered again once the map is re-recorded; the ledger
/// is never edited. Rejects: the withdrawal making the change unreadable, or
/// the stranded reference still answering the failure.
#[test]
fn rewrite_safe_falsification_sets_aside_a_projected_revision_while_its_map_is_withdrawn() {
    let repo = Repo::new();
    let (change, failure, old, new, map) = rewritten_failure(&repo, "projected-failure");
    answer_rewritten_failure(&repo, "projected-failure", &failure);
    rewrite_event(&repo, &change, "verification-recorded", |event| {
        event["falsification"]["revision"] = serde_json::json!(new);
    });
    let falsification = |repo: &Repo| {
        let shown = json_stdout(
            repo.arc(&repo.root)
                .args(["show", "projected-failure", "--json"]),
        );
        let passing = shown["verifications"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["result"] == "pass")
            .cloned()
            .unwrap();
        (passing["falsification"].clone(), shown["set_aside"].clone())
    };
    let (recovered, set_aside) = falsification(&repo);
    assert_eq!(recovered["event_id"], failure.as_str(), "{recovered}");
    assert!(set_aside.is_null(), "{set_aside}");
    let before = raw_events(&repo, &change);
    repo.arc(&repo.root)
        .args(["history", "withdraw", &map, "--reason", "withdraw mapping"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["status", "projected-failure"])
        .assert()
        .success();
    let (stranded, set_aside) = falsification(&repo);
    assert!(
        stranded.is_null(),
        "a stranded reference still answers: {stranded}"
    );
    assert_eq!(set_aside[0]["reference"], "falsification", "{set_aside}");
    assert_eq!(set_aside[0]["revision"], new.as_str(), "{set_aside}");
    assert_eq!(set_aside[0]["follows"], old.as_str(), "{set_aside}");
    record_failure_rewrite(&repo, &old, &new);
    assert_eq!(raw_events(&repo, &change), before);
    let (restored, set_aside) = falsification(&repo);
    assert_eq!(restored["event_id"], failure.as_str(), "{restored}");
    assert!(set_aside.is_null(), "{set_aside}");
    repo.arc(&repo.root)
        .args(["verify", "projected-failure", "--all"])
        .assert()
        .success();
}

#[test]
fn rewrite_safe_falsification_rejects_unrelated_revision_with_same_successor() {
    let repo = Repo::new();
    let (change, failure, _, new, _) = rewritten_failure(&repo, "unrelated-failure");
    answer_rewritten_failure(&repo, "unrelated-failure", &failure);
    let unrelated = git_out(&repo.root, &["rev-parse", "master"]);
    record_failure_rewrite(&repo, &unrelated, &new);
    rewrite_event(&repo, &change, "verification-recorded", |event| {
        event["falsification"]["revision"] = serde_json::json!(unrelated);
    });
    repo.arc(&repo.root)
        .args(["status", "unrelated-failure"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("was recorded at"));
}

#[test]
fn rewrite_safe_falsification_recovers_an_intermediate_successor_in_a_chain() {
    let repo = Repo::new();
    let (change, failure, old, middle, _) = rewritten_failure(&repo, "chained-failure");
    answer_rewritten_failure(&repo, "chained-failure", &failure);
    rewrite_event(&repo, &change, "verification-recorded", |event| {
        event["falsification"]["revision"] = serde_json::json!(middle);
    });
    git(
        &repo.root,
        &["commit", "--amend", "-m", "feat: fixed value"],
    );
    let new = repo.head(&repo.root);
    record_failure_rewrite(&repo, &middle, &new);
    let shown: serde_json::Value = serde_json::from_str(&stdout(repo.arc(&repo.root).args([
        "show",
        "chained-failure",
        "--json",
    ])))
    .unwrap();
    assert_eq!(shown["verifications"][0]["revision"], new);
    assert_eq!(shown["verifications"][1]["falsification"]["revision"], new);
    answer_rewritten_failure(&repo, "chained-failure", &failure);
    assert_eq!(
        raw_events(&repo, &change).last().unwrap()["falsification"]["revision"],
        old
    );
    repo.arc(&repo.root)
        .args(["status", "chained-failure"])
        .assert()
        .success();
}

#[test]
fn rewrite_safe_falsification_revalidates_before_append_and_tree_pin() {
    let repo = Repo::new();
    let (change, failure, failed_at, _, _) = rewritten_failure(&repo, "append-failure");
    let path = event_dir(&repo, &change).join(format!("{failure}.json"));
    let command = format!(
        "sed -i 's/{failed_at}/{}/g' '{}'",
        "0".repeat(40),
        path.display()
    );
    repo.declare_gates_locally(&format!("[gates.fixable]\ncommand = {command:?}\n"));
    let count = raw_events(&repo, &change).len();
    let pins = git_out(&repo.root, &["for-each-ref", "refs/arc/tree"]);
    repo.arc(&repo.root)
        .args([
            "verify",
            "append-failure",
            "--gate",
            "fixable",
            "--falsified-by",
            &failure,
            "--predicted",
            "marker absent",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("was recorded at"));
    assert_eq!(raw_events(&repo, &change).len(), count);
    assert_eq!(
        git_out(&repo.root, &["for-each-ref", "refs/arc/tree"]),
        pins
    );
    repo.arc(&repo.root)
        .args(["status", "append-failure"])
        .assert()
        .success();
}

#[test]
fn a_falsification_reference_to_a_passing_event_is_refused() {
    let repo = Repo::new();
    change_with_a_fixed_gate(&repo, "ref-pass");
    repo.arc(&repo.root)
        .args(["verify", "ref-pass", "--gate", "plain"])
        .assert()
        .success();
    let passing = last_verification_event_id(&repo, "ref-pass", "pass");

    repo.arc(&repo.root)
        .args([
            "verify",
            "ref-pass",
            "--gate",
            "plain",
            "--falsified-by",
            &passing,
            "--predicted",
            "anything",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("recorded a pass"));
}

#[test]
fn a_falsification_reference_to_another_gate_is_refused() {
    let repo = Repo::new();
    let (_, failing) = change_with_a_fixed_gate(&repo, "ref-other-gate");

    repo.arc(&repo.root)
        .args([
            "verify",
            "ref-other-gate",
            "--gate",
            "plain",
            "--falsified-by",
            &failing,
            "--predicted",
            "marker absent",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "recorded gate \"fixable\", not gate \"plain\"",
        ));
}

#[test]
fn a_falsification_reference_to_another_change_is_refused() {
    let repo = Repo::new();
    let (_, failing) = change_with_a_fixed_gate(&repo, "ref-source");
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "ref-target", "--target", "master"]),
    );
    let worktree = repo.home.join(".worktrees").join("repo-ref-target");

    repo.arc(&worktree)
        .args([
            "verify",
            "ref-target",
            "--gate",
            "plain",
            "--falsified-by",
            &failing,
            "--predicted",
            "marker absent",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "names no earlier verification on this change",
        ));
}

/// The revision is derived at write time, so only a ledger edited by hand or
/// imported from elsewhere can carry a reference whose halves disagree. It is
/// refused on load rather than believed.
#[test]
fn a_falsification_reference_with_a_mismatched_revision_is_refused_on_load() {
    let repo = Repo::new();
    let (change_id, failing) = change_with_a_fixed_gate(&repo, "ref-revision");
    repo.arc(&repo.root)
        .args([
            "verify",
            "ref-revision",
            "--gate",
            "fixable",
            "--falsified-by",
            &failing,
            "--predicted",
            "marker absent",
        ])
        .assert()
        .success();
    rewrite_event(&repo, &change_id, "verification-recorded", |event| {
        event["falsification"]["revision"] = serde_json::Value::String("0".repeat(40));
    });

    repo.arc(&repo.root)
        .args(["status", "ref-revision"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("was recorded at"));
}

#[test]
fn each_half_of_a_falsification_reference_requires_the_other() {
    let repo = Repo::new();
    let (_, failing) = change_with_a_fixed_gate(&repo, "halves");

    repo.arc(&repo.root)
        .args([
            "verify",
            "halves",
            "--gate",
            "plain",
            "--predicted",
            "marker absent",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "--predicted requires --falsified-by",
        ));

    repo.arc(&repo.root)
        .args([
            "verify",
            "halves",
            "--gate",
            "plain",
            "--falsified-by",
            &failing,
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "--falsified-by requires --predicted",
        ));
}

#[test]
fn a_falsification_is_refused_before_the_gate_runs() {
    let repo = Repo::new();
    change_with_a_fixed_gate(&repo, "no-run");

    repo.arc(&repo.root)
        .args([
            "verify",
            "no-run",
            "--gate",
            "plain",
            "--falsified-by",
            "01ARZ3NDEKTSV4RRFFQ69G5FAV",
            "--predicted",
            "marker absent",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("running:").not());
}

#[test]
fn discrimination_renders_in_both_states_in_json_and_text() {
    let repo = Repo::new();
    let (_, failing) = change_with_a_fixed_gate(&repo, "both-states");
    repo.arc(&repo.root)
        .args([
            "verify",
            "both-states",
            "--gate",
            "fixable",
            "--falsified-by",
            &failing,
            "--predicted",
            "marker absent",
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["verify", "both-states", "--gate", "plain"])
        .assert()
        .success();

    let fixable = gate_row(&repo, "both-states", "fixable");
    assert_eq!(fixable["discrimination"], "discriminating");
    assert_eq!(fixable["falsification"]["event_id"], failing.as_str());
    let plain = gate_row(&repo, "both-states", "plain");
    assert_eq!(plain["discrimination"], "undiscriminated");
    assert!(plain["falsification"].is_null());

    let shown = stdout(repo.arc(&repo.root).args(["show", "both-states"]));
    assert!(shown.contains("(discriminating: failed at "));
    assert!(shown.contains(": marker absent)"));
    assert!(shown.contains("(undiscriminated)"));

    let explained =
        stdout_any_status(
            repo.arc(&repo.root)
                .args(["check", "both-states", "--explain"]),
        );
    assert!(explained.contains("gate `fixable`: (discriminating: failed at "));
    assert!(explained.contains("gate `plain`: (undiscriminated)"));
}

/// Evidence written before arc recorded falsification carries no such field.
/// It loads, and reads as undiscriminated rather than as a claim about what
/// the gate can detect.
#[test]
fn evidence_without_the_field_loads_as_undiscriminated() {
    let repo = Repo::new();
    let (change_id, failing) = change_with_a_fixed_gate(&repo, "legacy");
    repo.arc(&repo.root)
        .args([
            "verify",
            "legacy",
            "--gate",
            "fixable",
            "--falsified-by",
            &failing,
            "--predicted",
            "marker absent",
        ])
        .assert()
        .success();
    rewrite_event(&repo, &change_id, "verification-recorded", |event| {
        event.as_object_mut().unwrap().remove("falsification");
    });

    let fixable = gate_row(&repo, "legacy", "fixable");
    assert_eq!(fixable["result"], "pass");
    assert_eq!(fixable["discrimination"], "undiscriminated");
    assert!(fixable["falsification"].is_null());
}

/// Discrimination is advisory. Recording one changes what the gate row says
/// about the evidence and nothing about whether the change may integrate, so
/// the readiness codes are taken across the same change at the same head with
/// discrimination as the only thing that moved.
#[test]
fn readiness_codes_are_unaffected_by_discrimination() {
    let repo = Repo::new();
    let (_, failing) = change_with_a_fixed_gate(&repo, "advisory");
    for gate in ["fixable", "plain"] {
        repo.arc(&repo.root)
            .args(["verify", "advisory", "--gate", gate])
            .assert()
            .success();
    }
    let before = gate_row(&repo, "advisory", "fixable");
    assert_eq!(before["discrimination"], "undiscriminated");
    let check_before = repo
        .arc(&repo.root)
        .args(["check", "advisory"])
        .assert()
        .get_output()
        .status
        .code();
    let done_before = repo
        .arc(&repo.root)
        .args(["done", "advisory"])
        .assert()
        .get_output()
        .status
        .code();

    repo.arc(&repo.root)
        .args([
            "verify",
            "advisory",
            "--gate",
            "fixable",
            "--falsified-by",
            &failing,
            "--predicted",
            "marker absent",
        ])
        .assert()
        .success();

    // The variable actually moved, so the codes below are evidence rather than
    // two readings of the same state.
    let after = gate_row(&repo, "advisory", "fixable");
    assert_eq!(after["discrimination"], "discriminating");
    assert_eq!(
        repo.arc(&repo.root)
            .args(["check", "advisory"])
            .assert()
            .get_output()
            .status
            .code(),
        check_before
    );
    assert_eq!(
        repo.arc(&repo.root)
            .args(["done", "advisory"])
            .assert()
            .get_output()
            .status
            .code(),
        done_before
    );
}

/// Falsification is a fact about the gate at a revision, not about one run.
/// `verify --all` — and so every `arc done` — appends fresh passing evidence
/// with no reference at the same head; the gate must still read as having been
/// shown able to fail, with the two ids saying which run proved what.
#[test]
fn a_rerun_at_the_same_head_does_not_retract_discrimination() {
    let repo = Repo::new();
    let (_, failing) = change_with_a_fixed_gate(&repo, "rerun");
    repo.arc(&repo.root)
        .args([
            "verify",
            "rerun",
            "--gate",
            "fixable",
            "--falsified-by",
            &failing,
            "--predicted",
            "marker absent",
        ])
        .assert()
        .success();
    let discriminating_evidence =
        last_gate_verification_event_id(&repo, "rerun", "fixable", "pass");

    repo.arc(&repo.root)
        .args(["verify", "rerun", "--all", "--rerun"])
        .assert()
        .success();
    let counted = last_gate_verification_event_id(&repo, "rerun", "fixable", "pass");
    assert_ne!(
        counted, discriminating_evidence,
        "the rerun must append newer evidence, or this proves nothing"
    );

    let fixable = gate_row(&repo, "rerun", "fixable");
    assert_eq!(fixable["discrimination"], "discriminating");
    assert_eq!(fixable["evidence_event_id"], counted.as_str());
    assert_eq!(
        fixable["discrimination_event_id"],
        discriminating_evidence.as_str()
    );
    assert_eq!(fixable["falsification"]["event_id"], failing.as_str());

    // A gate that never carried a reference is untouched by the same rerun.
    let plain = gate_row(&repo, "rerun", "plain");
    assert_eq!(plain["discrimination"], "undiscriminated");
    assert!(plain["discrimination_event_id"].is_null());
}

#[test]
fn evidence_recorded_before_arc_kept_the_tree_still_counts_at_its_own_head() {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/gates.toml"),
        "[gates.unit]\ncommand = \"true\"\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc"]);
    git(&repo.root, &["commit", "-m", "test: add unit gate"]);
    let begun = stdout(repo.arc(&repo.root).args(["begin", "legacy-evidence"]));
    let change_id = begun
        .lines()
        .find_map(|line| line.strip_prefix("change: "))
        .unwrap()
        .to_string();
    let worktree = repo.home.join(".worktrees/repo-legacy-evidence");
    repo.commit(&worktree, "work.txt", "work\n", "feat: work");
    let recorded = stdout(
        repo.arc(&worktree)
            .args(["verify", "legacy-evidence", "--all"]),
    );
    let event_id = recorded
        .lines()
        .find_map(|line| line.strip_prefix("event: "))
        .unwrap();

    // A ledger written before arc recorded the tree beside the revision. The
    // revision it names is what resolves the tree back, so the evidence keeps
    // meaning what it meant.
    let path = repo
        .root
        .join(".git/arc/changes")
        .join(&change_id)
        .join("events")
        .join(format!("{event_id}.json"));
    let mut event: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert!(event["tree"].is_string(), "{event}");
    event.as_object_mut().unwrap().remove("tree");
    fs::write(&path, json_file_bytes(&event)).unwrap();

    let status = json_stdout(repo.arc(&repo.root).args(["status", "legacy-evidence"]));
    assert_eq!(status["gates"][0]["green_at_head"], true, "{status}");
    assert!(status["gates"][0]["evaluated_tree"].is_null(), "{status}");
    repo.arc(&worktree)
        .args(["snapshot", "legacy-evidence"])
        .assert()
        .success();
    repo.arc(&worktree)
        .args(["review", "legacy-evidence", "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["integrate", "legacy-evidence"])
        .assert()
        .success();
}

/// A change behind its target, with the unit gate evaluated on the merge.
///
/// Returns the worktree, the tree the gate answered for, and the revision the
/// evidence was recorded at.
fn evaluated_merge(repo: &Repo, slug: &str) -> (PathBuf, String, String) {
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/gates.toml"),
        "[gates.unit]\ncommand = \"true\"\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc"]);
    git(&repo.root, &["commit", "-m", "test: add unit gate"]);
    stdout(repo.arc(&repo.root).args(["begin", slug]));
    let worktree = repo.home.join(format!(".worktrees/repo-{slug}"));
    repo.commit(&worktree, "work.txt", "work\n", "feat: work");

    // The target moves without touching what the change touches, so the merge
    // ships content neither branch committed and the gate must answer for it.
    repo.commit(
        &repo.root,
        "sibling.txt",
        "sibling\n",
        "test: unrelated sibling",
    );
    repo.arc(&worktree)
        .args(["verify", slug, "--against", "master"])
        .assert()
        .success();

    let evaluated = json_stdout(repo.arc(&repo.root).args(["status", slug]));
    let merged_tree = evaluated["merged_tree"].as_str().unwrap().to_string();
    let revision = evaluated["gates"][0]["revision"]
        .as_str()
        .unwrap()
        .to_string();
    (worktree, merged_tree, revision)
}

#[test]
fn a_rebase_onto_the_evaluated_tree_inherits_the_gate_evidence() {
    let repo = Repo::new();
    let (worktree, merged_tree, evidence_revision) = evaluated_merge(&repo, "rebased");

    // The rebase moves the base and nothing else, so the new head carries the
    // very content the gate ran against.
    git(&worktree, &["rebase", "master"]);
    let head = repo.head(&worktree);
    assert_eq!(
        git_out(&worktree, &["rev-parse", "HEAD^{tree}"]),
        merged_tree
    );
    assert_ne!(head, evidence_revision);
    repo.arc(&worktree)
        .args(["snapshot", "rebased"])
        .assert()
        .success();

    let status = json_stdout(repo.arc(&repo.root).args(["status", "rebased"]));
    let gate = &status["gates"][0];
    assert_eq!(gate["result"], "pass", "{status}");
    assert_eq!(gate["green_at_head"], true, "{status}");
    // The head is on the target tip, so what ships is the head's own content
    // and there is no separate merged tree to name.
    assert!(gate["evaluated_tree"].is_null(), "{status}");
    assert_eq!(
        gate["inherited_from"],
        evidence_revision.as_str(),
        "{status}"
    );
    assert!(
        !status["blockers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|blocker| blocker["blocker"] == "gates-not-green"),
        "{status}"
    );

    repo.arc(&repo.root)
        .args(["check", "rebased", "--explain"])
        .assert()
        .stdout(predicates::str::contains(format!(
            "inherited from {}",
            &evidence_revision[..8]
        )));
}

#[test]
fn a_rebase_that_changes_what_ships_inherits_nothing() {
    let repo = Repo::new();
    let (worktree, merged_tree, _) = evaluated_merge(&repo, "restacked");

    // The target moves again before the rebase, so the head the rebase
    // produces holds content no run has answered for.
    repo.commit(
        &repo.root,
        "sibling.txt",
        "revised\n",
        "test: sibling moves",
    );
    git(&worktree, &["rebase", "master"]);
    assert_ne!(
        git_out(&worktree, &["rev-parse", "HEAD^{tree}"]),
        merged_tree
    );
    repo.arc(&worktree)
        .args(["snapshot", "restacked"])
        .assert()
        .success();

    let status = json_stdout(repo.arc(&repo.root).args(["status", "restacked"]));
    let gate = &status["gates"][0];
    assert_eq!(gate["result"], "pending", "{status}");
    assert_eq!(gate["green_at_head"], false, "{status}");
    assert!(gate["inherited_from"].is_null(), "{status}");
}

/// A gate command that fails unless it can see the change's own commit, so
/// the evidence proves which tree was read rather than only which revision
/// was recorded.
fn commit_gate_reading(repo: &Repo, file: &str) {
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/gates.toml"),
        format!("[gates.alpha]\ncommand = \"test -f {file}\"\n"),
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/gates.toml"]);
    git(&repo.root, &["commit", "-m", "test: add gates"]);
}

#[test]
fn snapshot_verify_from_another_checkout_gates_the_changes_worktree() {
    let repo = Repo::new();
    commit_gate_reading(&repo, "anchor-run.txt");
    let (_, worktree, head) = change_with_patchset(&repo, "anchor-run");

    let out = repo
        .arc(&repo.root)
        .args(["snapshot", "anchor-run", "--verify"])
        .output()
        .unwrap();
    let printed = String::from_utf8_lossy(&out.stdout).into_owned();
    assert_eq!(out.status.code(), Some(0), "{printed}");
    assert!(
        printed.contains(&format!("running in {}", worktree.display())),
        "the run names the checkout it happened in: {printed}"
    );
    assert!(printed.contains("gates: 1/1 pass"), "{printed}");

    let status: serde_json::Value =
        serde_json::from_str(&stdout(repo.arc(&repo.root).args(["status", "anchor-run"]))).unwrap();
    assert_eq!(status["gates"][0]["name"], "alpha", "{status}");
    assert_eq!(status["gates"][0]["green_at_head"], true, "{status}");

    let events = stdout(repo.arc(&repo.root).args([
        "events",
        "--change",
        "anchor-run",
        "--type",
        "verification-recorded",
    ]));
    let recorded: serde_json::Value =
        serde_json::from_str(events.lines().next().expect("one gate ran")).unwrap();
    assert_eq!(recorded["revision"], head, "{recorded}");
}

#[test]
fn verifying_from_another_checkout_refuses_when_the_worktree_is_gone() {
    let repo = Repo::new();
    commit_gate_reading(&repo, "gone.txt");
    let (change_id, worktree, _) = change_with_patchset(&repo, "gone");
    git(
        &repo.root,
        &[
            "worktree",
            "remove",
            "--force",
            &worktree.display().to_string(),
        ],
    );

    repo.arc(&repo.root)
        .args(["verify", "gone", "--gate", "alpha"])
        .assert()
        .failure()
        .stderr(
            predicates::str::contains(worktree.display().to_string()).and(
                predicates::str::contains(format!(
                    "git worktree add {} arc/gone",
                    worktree.display()
                )),
            ),
        );
    assert!(change_id.starts_with("gone"), "{change_id}");
}

/// Every `verification-recorded` event on the change, oldest first.
fn verification_events(repo: &Repo, slug: &str) -> Vec<serde_json::Value> {
    stdout(repo.arc(&repo.root).args([
        "events",
        "--change",
        slug,
        "--type",
        "verification-recorded",
    ]))
    .lines()
    .map(|line| serde_json::from_str(line).unwrap())
    .collect()
}

fn event_revision(repo: &Repo, slug: &str, event_id: &str) -> String {
    verification_events(repo, slug)
        .into_iter()
        .find(|event| event["event_id"] == event_id)
        .expect("the event")["revision"]
        .as_str()
        .unwrap()
        .to_string()
}

#[test]
fn pass_after_failure_infers_falsification() {
    let repo = Repo::new();
    let (_, failing) = change_with_a_fixed_gate(&repo, "inferred");
    repo.arc(&repo.root)
        .args(["verify", "inferred", "--gate", "fixable"])
        .assert()
        .success();

    let recorded = verification_events(&repo, "inferred").pop().unwrap();
    assert_eq!(recorded["result"], "pass");
    assert!(recorded.get("falsification").is_none(), "{recorded}");
    let inferred = &recorded["falsification_inferred"];
    assert_eq!(inferred["event_id"], failing.as_str());
    assert_eq!(
        inferred["revision"],
        event_revision(&repo, "inferred", &failing).as_str()
    );
    assert_eq!(inferred["source"], "prior-failure-same-change");

    // Structured views carry it under its own name, apart from the declared
    // field.
    let row = gate_row(&repo, "inferred", "fixable");
    assert_eq!(row["falsification_inferred"]["event_id"], failing.as_str());
    assert!(row["falsification"].is_null());
    let shown: serde_json::Value = serde_json::from_str(&stdout(
        repo.arc(&repo.root).args(["show", "inferred", "--json"]),
    ))
    .unwrap();
    let entry = shown["verifications"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .clone();
    assert_eq!(
        entry["falsification_inferred"]["source"],
        "prior-failure-same-change"
    );
    assert!(entry.get("falsification").is_none(), "{entry}");
}

#[test]
fn pass_without_prior_failure_infers_nothing() {
    let repo = Repo::new();
    change_with_a_fixed_gate(&repo, "uninferred");
    // `plain` never failed; the failure on `fixable` is another check's.
    repo.arc(&repo.root)
        .args(["verify", "uninferred", "--gate", "plain"])
        .assert()
        .success();

    let events = verification_events(&repo, "uninferred");
    let recorded = events.last().unwrap();
    assert_eq!(recorded["gate"], "plain");
    assert!(
        recorded.get("falsification_inferred").is_none(),
        "{recorded}"
    );
    // A failure infers nothing either.
    let failed = events
        .iter()
        .find(|event| event["result"] == "fail")
        .unwrap();
    assert!(failed.get("falsification_inferred").is_none(), "{failed}");
    assert!(gate_row(&repo, "uninferred", "plain")["falsification_inferred"].is_null());
}

#[test]
fn pass_of_an_unnamed_command_infers_from_the_same_command() {
    let repo = Repo::new();
    change_with_a_fixed_gate(&repo, "by-command");
    repo.arc(&repo.root)
        .args(["verify", "by-command", "--command", "test -f absent"])
        .assert()
        .code(1);
    let failing = last_verification_event_id(&repo, "by-command", "fail");
    fs::write(repo.root.join("absent"), "").unwrap();
    repo.arc(&repo.root)
        .args(["verify", "by-command", "--command", "true"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["verify", "by-command", "--command", "test -f absent"])
        .assert()
        .success();

    let events = verification_events(&repo, "by-command");
    let other = &events[events.len() - 2];
    assert!(other.get("falsification_inferred").is_none(), "{other}");
    let answered = events.last().unwrap();
    assert_eq!(
        answered["falsification_inferred"]["event_id"],
        failing.as_str()
    );
}

#[test]
fn declared_and_inferred_falsification_name_same_failure() {
    let repo = Repo::new();
    let (_, older) = change_with_a_fixed_gate(&repo, "both-named");
    fs::remove_file(repo.root.join("marker")).unwrap();
    repo.arc(&repo.root)
        .args(["verify", "both-named", "--gate", "fixable"])
        .assert()
        .code(1);
    let newest = last_verification_event_id(&repo, "both-named", "fail");
    assert_ne!(older, newest);
    git(&repo.root, &["checkout", "--", "marker"]);

    let pass_declaring = |failure: &str| {
        repo.arc(&repo.root)
            .args([
                "verify",
                "both-named",
                "--gate",
                "fixable",
                "--falsified-by",
                failure,
                "--predicted",
                "marker absent",
            ])
            .assert()
            .success();
        verification_events(&repo, "both-named").pop().unwrap()
    };

    let recorded = pass_declaring(&newest);
    assert_eq!(recorded["falsification"]["event_id"], newest.as_str());
    assert_eq!(
        recorded["falsification_inferred"]["event_id"],
        newest.as_str()
    );

    let recorded = pass_declaring(&older);
    assert_eq!(recorded["falsification"]["event_id"], older.as_str());
    assert_eq!(
        recorded["falsification_inferred"]["event_id"],
        newest.as_str()
    );
}

#[test]
fn inferred_falsification_leaves_gate_undiscriminated() {
    let repo = Repo::new();
    change_with_a_fixed_gate(&repo, "inferred-only");
    for gate in ["fixable", "plain"] {
        repo.arc(&repo.root)
            .args(["verify", "inferred-only", "--gate", gate])
            .assert()
            .success();
    }
    let fixable = gate_row(&repo, "inferred-only", "fixable");
    assert!(fixable["falsification_inferred"].is_object(), "{fixable}");
    assert_eq!(fixable["discrimination"], "undiscriminated");
    assert!(fixable["falsification"].is_null());

    // A change whose gates only ever passed stands exactly where this one does.
    let control = Repo::new();
    fs::create_dir_all(control.root.join(".arc")).unwrap();
    fs::write(
        control.root.join(".arc/gates.toml"),
        "[gates.fixable]\ncommand = \"test -f marker\"\n[gates.plain]\ncommand = \"true\"\n",
    )
    .unwrap();
    control.commit(&control.root, "marker", "", "gates and marker");
    control
        .arc(&control.root)
        .args([
            "begin",
            "passed-only",
            "--no-worktree",
            "--target",
            "master",
        ])
        .assert()
        .success();
    for gate in ["fixable", "plain"] {
        control
            .arc(&control.root)
            .args(["verify", "passed-only", "--gate", gate])
            .assert()
            .success();
    }
    let control_row = gate_row(&control, "passed-only", "fixable");
    assert_eq!(control_row["discrimination"], "undiscriminated");
    assert_eq!(control_row["green_at_head"], fixable["green_at_head"]);

    let check = |repo: &Repo, slug: &str| {
        repo.arc(&repo.root)
            .args(["check", slug])
            .output()
            .unwrap()
            .status
            .code()
    };
    assert_eq!(
        check(&repo, "inferred-only"),
        check(&control, "passed-only")
    );
}

/// Probes answer to their own baseline and final contract: a probe's failure
/// is no source for an inference, and a probe's pass records none.
#[test]
fn probe_evidence_neither_infers_nor_is_inferred_from() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "probe-inference"]));
    let worktree = repo.home.join(".worktrees/repo-probe-inference");
    let probes = repo.root.join("probes.json");
    fs::write(
        &probes,
        r#"[{"name":"marker","command":"test -f probe-marker"}]"#,
    )
    .unwrap();
    repo.arc(&worktree)
        .args([
            "brief",
            "probe-inference",
            "--body-file",
            "-",
            "--probes-json",
            probes.to_str().unwrap(),
        ])
        .write_stdin("contract\n")
        .assert()
        .success();
    repo.arc(&worktree)
        .args([
            "verify",
            "probe-inference",
            "--probe",
            "marker",
            "--probe-phase",
            "baseline",
        ])
        .assert()
        .success();
    repo.commit(&worktree, "probe-marker", "", "feat: add marker");
    repo.arc(&worktree)
        .args([
            "verify",
            "probe-inference",
            "--probe",
            "marker",
            "--probe-phase",
            "final",
        ])
        .assert()
        .success();
    repo.arc(&worktree)
        .args([
            "verify",
            "probe-inference",
            "--command",
            "test -f probe-marker",
        ])
        .assert()
        .success();

    let events = verification_events(&repo, "probe-inference");
    assert_eq!(events.len(), 3);
    assert_eq!(events[0]["result"], "fail");
    for event in &events[1..] {
        assert_eq!(event["result"], "pass");
        assert!(event.get("falsification_inferred").is_none(), "{event}");
    }
}

fn scratch_baseline_fixture(command: &str) -> (Repo, PathBuf, String) {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "scratch-baseline"]));
    let worktree = repo.home.join(".worktrees/repo-scratch-baseline");
    let base = repo.head(&worktree);
    repo.arc(&worktree)
        .args([
            "brief",
            "scratch-baseline",
            "--body-file",
            "-",
            "--probe",
            &format!("check={command}"),
        ])
        .write_stdin("Acceptance contract\n")
        .assert()
        .success();
    repo.commit(&worktree, "head-only", "head", "feat: change head");
    (repo, worktree, base)
}

#[test]
fn scratch_baseline_records_expected_failure_at_base_and_cleans_up() {
    scratch_baseline_result(false);
}

#[test]
fn scratch_baseline_records_unexpected_pass_at_base_and_cleans_up() {
    scratch_baseline_result(true);
}

fn scratch_baseline_result(pass: bool) {
    let (repo, worktree, base) = scratch_baseline_fixture(if pass {
        "test ! -f head-only"
    } else {
        "test -f head-only"
    });
    let observed = repo.home.join("observed-head");
    repo.arc(&worktree)
        .args([
            "brief",
            "scratch-baseline",
            "--cause-note",
            "Observe execution revision",
            "--probe",
            &format!(
                "check=git rev-parse HEAD > '{}'; {}",
                observed.display(),
                if pass {
                    "test ! -f head-only"
                } else {
                    "test -f head-only"
                }
            ),
        ])
        .assert()
        .success();
    let before = git_out(&worktree, &["worktree", "list", "--porcelain"]);
    repo.arc(&worktree)
        .args([
            "verify",
            "scratch-baseline",
            "--probe",
            "check",
            "--probe-phase",
            "baseline",
        ])
        .assert()
        .code(if pass { 1 } else { 0 })
        .stderr(predicates::str::contains("baseline scratch checkout:"));
    assert_eq!(fs::read_to_string(observed).unwrap().trim(), base);
    assert_eq!(
        git_out(&worktree, &["worktree", "list", "--porcelain"]),
        before
    );
    assert_eq!(
        fs::read_dir(repo.home.join(".worktrees")).unwrap().count(),
        1
    );
    let events = stdout(repo.arc(&worktree).args([
        "events",
        "--change",
        "scratch-baseline",
        "--type",
        "verification-recorded",
    ]));
    let evidence: serde_json::Value = serde_json::from_str(events.lines().last().unwrap()).unwrap();
    assert_eq!(evidence["revision"], base);
    assert_eq!(evidence["result"], if pass { "pass" } else { "fail" });
}

#[test]
fn scratch_baseline_unwritable_root_reports_manual_recipe() {
    let (repo, worktree, base) = scratch_baseline_fixture("false");
    let blocked = repo.home.join("blocked");
    fs::write(&blocked, "file").unwrap();
    repo.arc(&worktree)
        .env("ARC_WORKTREES_DIR", blocked.join("trees"))
        .args([
            "verify",
            "scratch-baseline",
            "--probe",
            "check",
            "--probe-phase",
            "baseline",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("cannot create"))
        .stderr(predicates::str::contains("git worktree add --detach"))
        .stderr(predicates::str::contains(base))
        .stderr(predicates::str::contains("arc verify"))
        .stderr(predicates::str::contains("--probe-phase baseline"))
        .stderr(predicates::str::contains("git worktree remove --force"));
}

#[test]
fn scratch_baseline_outside_sandbox_refuses_without_creating_checkout() {
    let (repo, worktree, _) = scratch_baseline_fixture("false");
    let outside = repo.root.parent().unwrap().join("outside");
    let before = git_out(&worktree, &["worktree", "list", "--porcelain"]);
    repo.arc(&worktree)
        .env("ARC_WORKTREES_DIR", &outside)
        .args([
            "verify",
            "scratch-baseline",
            "--probe",
            "check",
            "--probe-phase",
            "baseline",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("outside the sandbox"))
        .stderr(predicates::str::contains("git worktree add --detach"))
        .stderr(predicates::str::contains("git worktree remove --force"));
    assert!(!outside.exists());
    assert_eq!(
        git_out(&worktree, &["worktree", "list", "--porcelain"]),
        before
    );
}

#[test]
fn scratch_baseline_attestation_at_base_creates_no_checkout() {
    let (repo, worktree, base) = scratch_baseline_fixture("false");
    let blocked = repo.home.join("blocked");
    fs::write(&blocked, "file").unwrap();
    let before = git_out(&worktree, &["worktree", "list", "--porcelain"]);
    repo.arc(&worktree)
        .env("ARC_WORKTREES_DIR", blocked.join("trees"))
        .args([
            "verify",
            "scratch-baseline",
            "--probe",
            "check",
            "--probe-phase",
            "baseline",
            "--attest",
            "--result",
            "fail",
            "--tested-revision",
            &base,
            "--execution-host",
            "remote",
            "--runner",
            "operator",
        ])
        .assert()
        .success()
        .stderr(predicates::str::contains("baseline scratch checkout:").not());
    assert_eq!(
        git_out(&worktree, &["worktree", "list", "--porcelain"]),
        before
    );
}

#[test]
fn baseline_in_detached_manual_checkout_runs_in_place() {
    let (repo, worktree, base) = scratch_baseline_fixture("false");
    let manual = repo.home.join("manual");
    git(
        &worktree,
        &[
            "worktree",
            "add",
            "--detach",
            manual.to_str().unwrap(),
            &base,
        ],
    );
    let before = git_out(&worktree, &["worktree", "list", "--porcelain"]);
    repo.arc(&manual)
        .args([
            "verify",
            "scratch-baseline",
            "--probe",
            "check",
            "--probe-phase",
            "baseline",
        ])
        .assert()
        .success()
        .stderr(predicates::str::contains("baseline scratch checkout:").not());
    assert_eq!(
        git_out(&worktree, &["worktree", "list", "--porcelain"]),
        before
    );
}

#[test]
fn scratch_baseline_refuses_dirty_waiver_without_recording() {
    let (repo, worktree, _) = scratch_baseline_fixture("false");
    let before = stdout(
        repo.arc(&worktree)
            .args(["events", "--change", "scratch-baseline"]),
    );
    let checkouts = git_out(&worktree, &["worktree", "list", "--porcelain"]);
    repo.arc(&worktree)
        .args([
            "verify",
            "scratch-baseline",
            "--probe",
            "check",
            "--probe-phase",
            "baseline",
            "--waive-dirty",
            "local edits",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("scratch checkout is clean"));
    assert_eq!(
        stdout(
            repo.arc(&worktree)
                .args(["events", "--change", "scratch-baseline"])
        ),
        before
    );
    assert_eq!(
        git_out(&worktree, &["worktree", "list", "--porcelain"]),
        checkouts
    );
}

#[test]
fn baseline_in_place_dirty_waiver_binds_to_tested_base() {
    let (repo, worktree, base) = scratch_baseline_fixture("false");
    git(&worktree, &["checkout", "--detach", &base]);
    fs::write(worktree.join("README.md"), "dirty").unwrap();
    repo.arc(&worktree)
        .args([
            "verify",
            "scratch-baseline",
            "--probe",
            "check",
            "--probe-phase",
            "baseline",
            "--waive-dirty",
            "local edits",
        ])
        .assert()
        .success();
    let events = stdout(repo.arc(&worktree).args([
        "events",
        "--change",
        "scratch-baseline",
        "--type",
        "dirty-tree-waived",
    ]));
    let waiver: serde_json::Value = serde_json::from_str(events.lines().last().unwrap()).unwrap();
    assert_eq!(waiver["revision"], base);
}

#[test]
fn scratch_baseline_creation_failure_preserves_moved_worktree_registration() {
    use std::os::unix::fs::PermissionsExt;
    let (repo, worktree, _) = scratch_baseline_fixture("false");
    let peer = repo.home.join("peer");
    git(
        &repo.root,
        &["worktree", "add", "--detach", peer.to_str().unwrap()],
    );
    let admin = git_out(&peer, &["rev-parse", "--absolute-git-dir"]);
    let admin = PathBuf::from(admin);
    let head = fs::read(admin.join("HEAD")).unwrap();
    fs::write(admin.join("recovery-marker"), "preserve").unwrap();
    fs::rename(&peer, repo.home.join("moved-peer")).unwrap();
    let hook = repo.root.join(".git/hooks/post-checkout");
    fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    let output = repo
        .arc(&worktree)
        .args([
            "verify",
            "scratch-baseline",
            "--probe",
            "check",
            "--probe-phase",
            "baseline",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("manual recipe:"), "{error}");
    assert!(!error.contains("worktree prune"), "{error}");
    assert!(admin.is_dir(), "moved worktree registration was removed");
    assert_eq!(fs::read(admin.join("HEAD")).unwrap(), head);
    assert_eq!(
        fs::read_to_string(admin.join("recovery-marker")).unwrap(),
        "preserve"
    );
    assert_eq!(
        fs::read_dir(repo.home.join(".worktrees")).unwrap().count(),
        1
    );
}

#[test]
fn scratch_baseline_relative_directory_hook_failure_cleans_registration() {
    use std::os::unix::fs::PermissionsExt;
    let (repo, worktree, _) = scratch_baseline_fixture("false");
    let invoking = worktree.join("nested");
    fs::create_dir(&invoking).unwrap();
    let hook = repo.root.join(".git/hooks/post-checkout");
    fs::write(
        &hook,
        "#!/bin/sh\necho initializer > partial-work\nexit 1\n",
    )
    .unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    let before = git_out(&worktree, &["worktree", "list", "--porcelain"]);
    let output = repo
        .arc(&invoking)
        .env("ARC_WORKTREES_DIR", "../scratch")
        .args([
            "verify",
            "scratch-baseline",
            "--probe",
            "check",
            "--probe-phase",
            "baseline",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("manual recipe:"), "{error}");
    assert_eq!(
        git_out(&worktree, &["worktree", "list", "--porcelain"]),
        before,
        "{error}"
    );
    let scratch_root = repo.home.join(".worktrees/scratch");
    assert_eq!(fs::read_dir(&scratch_root).unwrap().count(), 0);
    let recreate = error
        .lines()
        .find(|line| line.starts_with("git worktree add --detach "))
        .unwrap();
    assert!(recreate.contains(scratch_root.to_str().unwrap()), "{error}");
    assert!(!recreate.contains("/../"), "{error}");
    fs::remove_file(hook).unwrap();
    stdout(&mut repo.arc_shell(&invoking, recreate));
    let remove = error
        .lines()
        .find(|line| line.starts_with("git worktree remove --force "))
        .unwrap();
    stdout(&mut repo.arc_shell(&invoking, remove));
    assert_eq!(
        git_out(&worktree, &["worktree", "list", "--porcelain"]),
        before
    );
}

#[test]
fn scratch_baseline_creation_hook_failure_cleans_allocation() {
    use std::os::unix::fs::PermissionsExt;
    let (repo, worktree, _) = scratch_baseline_fixture("false");
    let hook = repo.root.join(".git/hooks/post-checkout");
    fs::write(
        &hook,
        "#!/bin/sh\necho initializer > partial-work\nexit 1\n",
    )
    .unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    let before = git_out(&worktree, &["worktree", "list", "--porcelain"]);
    repo.arc(&worktree)
        .args([
            "verify",
            "scratch-baseline",
            "--probe",
            "check",
            "--probe-phase",
            "baseline",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("manual recipe:"));
    assert_eq!(
        git_out(&worktree, &["worktree", "list", "--porcelain"]),
        before
    );
    assert_eq!(
        fs::read_dir(repo.home.join(".worktrees")).unwrap().count(),
        1
    );
}

#[test]
fn scratch_baseline_creation_cleanup_failure_reports_retained_checkout() {
    use std::os::unix::fs::PermissionsExt;
    let (repo, worktree, _) = scratch_baseline_fixture("false");
    let hook = repo.root.join(".git/hooks/post-checkout");
    fs::write(
        &hook,
        r#"#!/bin/sh
git worktree lock "$PWD"
exit 1
"#,
    )
    .unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    let output = repo
        .arc(&worktree)
        .args([
            "verify",
            "scratch-baseline",
            "--probe",
            "check",
            "--probe-phase",
            "baseline",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("allocation retained:"), "{error}");
    assert!(!error.contains("manual recipe:"), "{error}");
    assert!(
        !error
            .lines()
            .any(|line| line.starts_with("git worktree add")),
        "{error}"
    );
    let cleanup = error
        .lines()
        .find_map(|line| line.strip_prefix("cleanup: "))
        .unwrap();
    stdout(&mut repo.arc_shell(&worktree, cleanup));
    assert_eq!(
        fs::read_dir(repo.home.join(".worktrees")).unwrap().count(),
        1
    );
}

#[test]
fn snapshot_verify_reuses_green_tree_evidence_and_reruns_failed_gates() {
    let repo = Repo::new();
    let runs = repo.home.join("runs");
    let failure = repo.home.join("fail-gate");
    repo.redeclare_gates(&format!(
        "[gates.unit]\ncommand = \"test ! -f '{}' && echo run >> '{}'\"\n",
        failure.display(),
        runs.display(),
    ));
    let id = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "snapshot-reuse",
        "--no-worktree",
    ])));
    stdout(
        repo.arc(&repo.root)
            .args(["snapshot", &id, "--verify", "--solo"]),
    );
    assert_eq!(fs::read_to_string(&runs).unwrap().lines().count(), 1);
    let reused = stdout(
        repo.arc(&repo.root)
            .args(["snapshot", &id, "--verify", "--solo"]),
    );
    assert!(reused.contains("skipped"), "{reused}");
    assert_eq!(fs::read_to_string(&runs).unwrap().lines().count(), 1);
    // A named gate is reused as well, and --rerun runs it anyway.
    stdout(
        repo.arc(&repo.root)
            .args(["snapshot", &id, "--verify", "--gate", "unit", "--solo"]),
    );
    assert_eq!(fs::read_to_string(&runs).unwrap().lines().count(), 1);
    stdout(repo.arc(&repo.root).args([
        "snapshot", &id, "--verify", "--gate", "unit", "--rerun", "--solo",
    ]));
    assert_eq!(fs::read_to_string(&runs).unwrap().lines().count(), 2);
    fs::write(&failure, "fail").unwrap();
    repo.arc(&repo.root)
        .args(["verify", &id, "--gate", "unit", "--rerun"])
        .assert()
        .code(1);
    fs::remove_file(&failure).unwrap();
    stdout(
        repo.arc(&repo.root)
            .args(["snapshot", &id, "--verify", "--solo"]),
    );
    assert_eq!(fs::read_to_string(&runs).unwrap().lines().count(), 3);
}

/// Claim: one `--attest` refusal names every required field it lacks. Rejects
/// naming only the first, which cost callers one refused retry per field.
#[test]
fn an_attestation_refusal_names_every_missing_field() {
    let repo = Repo::new();
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "attest-all", "--no-worktree"]),
    );
    let head = repo.head(&repo.root);
    repo.arc(&repo.root)
        .args([
            "verify",
            "attest-all",
            "--command",
            "true",
            "--attest",
            "--result",
            "pass",
        ])
        .args(["--tested-revision", &head])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "--attest requires --execution-host <VALUE>, --runner <VALUE>",
        ));
    let events = stdout(
        repo.arc(&repo.root)
            .args(["events", "--change", "attest-all"]),
    );
    assert!(!events.contains("verification"), "{events}");
}

/// Claim: a verify naming nothing to run says `--all` and lists the declared
/// gates, and with none declared says so, running nothing either way. Rejects
/// a refusal that offers only `--gate` and `--command`.
#[test]
fn a_verify_without_a_selector_names_all_and_the_declared_gates() {
    let repo = Repo::new();
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "no-selector", "--no-worktree"]),
    );
    repo.arc(&repo.root)
        .args(["verify", "no-selector"])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "pass --all for every declared gate",
        ))
        .stderr(predicates::str::contains("no gates are declared"));

    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/gates.toml"),
        "[gates.lint]\ncommand = 'true'\n[gates.smoke]\ncommand = 'true'\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/gates.toml"]);
    git(&repo.root, &["commit", "-m", "declare gates"]);
    repo.arc(&repo.root)
        .args(["verify", "no-selector"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("declared gates: lint, smoke"));
    let events = stdout(
        repo.arc(&repo.root)
            .args(["events", "--change", "no-selector"]),
    );
    assert!(!events.contains("verification"), "{events}");
}

/// A fixture process that is killed when dropped, so a failing assertion
/// leaves nothing running.
struct FixturePid(u32);

impl FixturePid {
    fn read(path: &Path) -> FixturePid {
        let deadline = Instant::now() + HANG_BOUND;
        loop {
            if let Some(pid) = fs::read_to_string(path)
                .ok()
                .and_then(|text| text.trim().parse().ok())
            {
                return FixturePid(pid);
            }
            assert!(
                Instant::now() < deadline,
                "{} was never written",
                path.display()
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// Whether the process is gone, or a zombie nobody has reaped yet,
    /// within `bound`.
    fn ends_within(&self, bound: Duration) -> bool {
        let deadline = Instant::now() + bound;
        loop {
            let state = fs::read_to_string(format!("/proc/{}/stat", self.0))
                .ok()
                .and_then(|stat| stat.rsplit_once(") ")?.1.chars().next());
            if matches!(state, None | Some('Z' | 'X')) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn signal(&self, name: &str) {
        let sent = Command::new("kill")
            .args([&format!("-{name}"), &self.0.to_string()])
            .status()
            .unwrap();
        assert!(sent.success());
    }
}

impl Drop for FixturePid {
    fn drop(&mut self) {
        if !self.ends_within(Duration::ZERO) {
            let _ = Command::new("kill")
                .args(["-KILL", &self.0.to_string()])
                .status();
        }
    }
}

/// A signal that ends `arc verify` ends the gate it is running, and the
/// stopped run is reported as interrupted rather than recorded. Rejects arc
/// dying on SIGINT while its gate shell and that shell's children run on,
/// reparented to init, rejects recording an interrupted run as evidence, and
/// rejects swallowing the signal into an ordinary failure exit. The gate's
/// child outlives every bound the test waits, so only arc stopping it ends it
/// in time.
/// The launcher records its PID before exec so the signal reaches arc through
/// any command-holder arrangement.
#[test]
fn an_interrupted_verify_stops_its_gate_and_records_nothing() {
    for signal in ["INT", "TERM"] {
        let repo = Repo::new();
        let marks = repo.home.join("marks");
        fs::create_dir_all(&marks).unwrap();
        let gate = format!(
            "echo $$ > {m}/leader.pid; \
             sleep {s} & echo $! > {m}/child.pid; wait",
            m = marks.display(),
            s = 2 * HANG_BOUND.as_secs()
        );
        fs::create_dir_all(repo.root.join(".arc")).unwrap();
        fs::write(
            repo.root.join(".arc/gates.toml"),
            format!("[gates.slow]\ncommand = {gate:?}\n"),
        )
        .unwrap();
        git(&repo.root, &["add", ".arc/gates.toml"]);
        git(&repo.root, &["commit", "-m", "test: declare a slow gate"]);
        stdout(
            repo.arc(&repo.root)
                .args(["begin", "interrupted", "--no-worktree"]),
        );

        let mut verify = repo.arc_shell(
            &repo.root,
            &format!(
                "echo $$ > '{m}/arc.pid'; exec \"$ARC_UNDER_TEST\" verify interrupted --gate slow",
                m = marks.display(),
            ),
        );
        let run = thread::spawn(move || verify.output().unwrap());
        let arc = FixturePid::read(&marks.join("arc.pid"));
        let leader = FixturePid::read(&marks.join("leader.pid"));
        let child = FixturePid::read(&marks.join("child.pid"));
        arc.signal(signal);

        let deadline = Instant::now() + HANG_BOUND;
        while !run.is_finished() {
            assert!(
                Instant::now() < deadline,
                "arc did not exit after SIG{signal}"
            );
            thread::sleep(Duration::from_millis(10));
        }
        let output = run.join().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            leader.ends_within(HANG_BOUND),
            "gate shell outlived arc after SIG{signal}"
        );
        assert!(
            child.ends_within(HANG_BOUND),
            "gate child outlived arc after SIG{signal}"
        );
        let expected = if signal == "INT" { 2 } else { 15 };
        assert_eq!(
            std::os::unix::process::ExitStatusExt::signal(&output.status),
            Some(expected),
            "arc must end by the signal it received; stderr: {stderr}"
        );
        assert!(
            stderr.contains(&format!("interrupted by SIG{signal}")),
            "stderr: {stderr}"
        );
        let events = stdout(repo.arc(&repo.root).args([
            "events",
            "--change",
            "interrupted",
            "--type",
            "verification-recorded",
        ]));
        assert!(events.trim().is_empty(), "recorded: {events}");
    }
}

#[test]
fn probe_cost_bounds_minimum_of_sources_and_over_budget_non_discharge() {
    let repo = Repo::new();
    // Declare a project-level [probes] cap alongside an unbudgeted gate so we
    // also confirm [probes] does not interfere with gate budget validation.
    repo.redeclare_gates("[probes]\nbudget = \"1s\"\n[gates.unit]\ncommand = \"true\"\n");

    let change_id = opened_change_id(&stdout(
        repo.arc(&repo.root).args(["begin", "probe-cost-cap"]),
    ));
    let worktree = repo.home.join(".worktrees/repo-probe-cost-cap");

    // Brief tries to declare a looser 2s budget; project's 1s cap must win.
    stdout(
        repo.arc(&worktree)
            .args([
                "brief",
                &change_id,
                "--body-file",
                "-",
                "--probe",
                "marker=test -f probe-marker.txt",
                "--probe-budget",
                "2s",
            ])
            .write_stdin("Probe cost cap contract\n"),
    );

    repo.commit(
        &worktree,
        "probe-marker.txt",
        "present\n",
        "feat: satisfy probe",
    );
    stdout(repo.arc(&worktree).args(["snapshot", &change_id]));
    stdout(repo.arc(&worktree).args(["verify", &change_id, "--all"]));
    stdout(
        repo.arc(&worktree)
            .args(["review", &change_id, "--verdict", "approved"]),
    );

    // Over-budget baseline failure must exit 1 (not masquerade as a valid baseline Fail)
    // and must not discharge the probe.
    let baseline_over = repo
        .arc(&worktree)
        .env("ARC_TEST_COMMAND_RUN_MS", "1500")
        .args([
            "verify",
            &change_id,
            "--probe",
            "marker",
            "--probe-phase",
            "baseline",
        ])
        .output()
        .unwrap();
    let baseline_over_text = format!(
        "{}{}",
        String::from_utf8_lossy(&baseline_over.stdout),
        String::from_utf8_lossy(&baseline_over.stderr)
    );
    assert_eq!(baseline_over.status.code(), Some(1), "{baseline_over_text}");
    assert!(
        baseline_over_text.contains("probe marker: over budget, ran 1.5s of 1s"),
        "{baseline_over_text}"
    );
    assert!(
        baseline_over_text.contains("Fail (over budget, ran 1.5s of 1s)"),
        "{baseline_over_text}"
    );

    // Even with a within-budget final pass, the over-budget baseline blocks check (exit 12).
    repo.arc(&worktree)
        .env("ARC_TEST_COMMAND_RUN_MS", "400")
        .args(["verify", &change_id, "--probe", "marker"])
        .assert()
        .success();
    let check_baseline = repo
        .arc(&worktree)
        .args(["check", &change_id])
        .output()
        .unwrap();
    assert_eq!(check_baseline.status.code(), Some(12));
    let check_baseline_text = String::from_utf8_lossy(&check_baseline.stdout);
    assert!(
        check_baseline_text.contains("baseline over budget (ran 1.5s of 1s)"),
        "{check_baseline_text}"
    );
    let status = json_stdout(repo.arc(&worktree).args(["status", &change_id]));
    assert_eq!(status["probes"][0]["discriminating_at_head"], false);
    assert_eq!(status["probes"][0]["budget_ms"], 1000);
    assert_eq!(status["probes"][0]["baseline_run_ms"], 1500);
    assert_eq!(
        status["probes"][0]["baseline_budget"]["verdict"],
        "over-budget"
    );
    assert_eq!(status["probes"][0]["final_run_ms"], 400);
    assert_eq!(
        status["probes"][0]["final_budget"]["verdict"],
        "within-budget"
    );
    let sources = status["probes"][0]["budget_sources"].as_array().unwrap();
    assert!(
        sources
            .iter()
            .any(|s| s["source"] == "brief" && s["milliseconds"] == 2000),
        "{sources:?}"
    );
    assert!(
        sources.iter().any(|s| s["source"]
            .as_str()
            .is_some_and(|n| n.contains(".arc/gates.toml"))
            && s["milliseconds"] == 1000),
        "{sources:?}"
    );

    // Re-run baseline within budget, then record an over-budget final run.
    repo.arc(&worktree)
        .env("ARC_TEST_COMMAND_RUN_MS", "400")
        .args([
            "verify",
            &change_id,
            "--probe",
            "marker",
            "--probe-phase",
            "baseline",
        ])
        .assert()
        .success();
    let final_over = repo
        .arc(&worktree)
        .env("ARC_TEST_COMMAND_RUN_MS", "1500")
        .args(["verify", &change_id, "--probe", "marker"])
        .output()
        .unwrap();
    let final_over_text = format!(
        "{}{}",
        String::from_utf8_lossy(&final_over.stdout),
        String::from_utf8_lossy(&final_over.stderr)
    );
    assert_eq!(final_over.status.code(), Some(1), "{final_over_text}");
    assert!(
        final_over_text.contains("probe marker: over budget, ran 1.5s of 1s"),
        "{final_over_text}"
    );
    assert!(
        final_over_text.contains("Pass (over budget, ran 1.5s of 1s)"),
        "{final_over_text}"
    );

    let check_final = repo
        .arc(&worktree)
        .args(["check", &change_id])
        .output()
        .unwrap();
    assert_eq!(check_final.status.code(), Some(12));
    let check_final_text = String::from_utf8_lossy(&check_final.stdout);
    assert!(
        check_final_text.contains("final over budget (ran 1.5s of 1s)"),
        "{check_final_text}"
    );
    let status = json_stdout(repo.arc(&worktree).args(["status", &change_id]));
    assert_eq!(status["probes"][0]["discriminating_at_head"], false);
    assert_eq!(status["probes"][0]["final_run_ms"], 1500);
    assert_eq!(
        status["probes"][0]["final_budget"]["verdict"],
        "over-budget"
    );

    // `arc show` markdown and `--json` surface effective budget and run_ms.
    let show_md = stdout(repo.arc(&worktree).args(["show", &change_id]));
    assert!(show_md.contains("[budget 1s]"), "{show_md}");
    assert!(show_md.contains("0.4s"), "{show_md}");
    assert!(show_md.contains("over budget, ran 1.5s of 1s"), "{show_md}");
    let show_json = json_stdout(repo.arc(&worktree).args(["show", &change_id, "--json"]));
    assert_eq!(show_json["probe_status"][0]["budget_ms"], 1000);
    assert_eq!(show_json["probe_status"][0]["baseline_run_ms"], 400);
    assert_eq!(show_json["probe_status"][0]["final_run_ms"], 1500);
    assert_eq!(
        show_json["probe_status"][0]["final_budget"]["verdict"],
        "over-budget"
    );
    stdout(
        repo.arc(&worktree)
            .args(["metadata", &change_id, "--tag", "probe-tag"]),
    );
    let tagged_json =
        json_stdout(
            repo.arc(&worktree)
                .args(["show", "--tag", "probe-tag", "--json"]),
        );
    assert_eq!(tagged_json[0]["probe_status"][0]["budget_ms"], 1000);
    assert_eq!(tagged_json[0]["probe_status"][0]["final_run_ms"], 1500);

    // Brief tightening the cap below the project default (500ms < 1s) takes effect.
    stdout(repo.arc(&worktree).args([
        "brief",
        &change_id,
        "--probe-budget",
        "marker=500ms",
        "--cause-note",
        "tighten probe cap",
    ]));
    stdout(repo.arc(&worktree).args(["snapshot", &change_id]));
    stdout(repo.arc(&worktree).args(["verify", &change_id, "--all"]));
    stdout(
        repo.arc(&worktree)
            .args(["review", &change_id, "--verdict", "approved"]),
    );
    repo.arc(&worktree)
        .env("ARC_TEST_COMMAND_RUN_MS", "300")
        .args([
            "verify",
            &change_id,
            "--probe",
            "marker",
            "--probe-phase",
            "baseline",
        ])
        .assert()
        .success();
    // 600ms fits the 1s project default but exceeds the 500ms brief cap.
    repo.arc(&worktree)
        .env("ARC_TEST_COMMAND_RUN_MS", "600")
        .args(["verify", &change_id, "--probe", "marker"])
        .assert()
        .code(1);
    let status = json_stdout(repo.arc(&worktree).args(["status", &change_id]));
    assert_eq!(status["probes"][0]["budget_ms"], 500);
    assert_eq!(status["probes"][0]["discriminating_at_head"], false);
    assert_eq!(
        status["probes"][0]["final_budget"]["verdict"],
        "over-budget"
    );

    // Passing within 500ms discharges the probe and makes check green.
    repo.arc(&worktree)
        .env("ARC_TEST_COMMAND_RUN_MS", "300")
        .args(["verify", &change_id, "--probe", "marker"])
        .assert()
        .success();
    let status = json_stdout(repo.arc(&worktree).args(["status", &change_id]));
    assert_eq!(status["probes"][0]["discriminating_at_head"], true);
    assert_eq!(
        status["probes"][0]["final_budget"]["verdict"],
        "within-budget"
    );
    repo.arc(&worktree)
        .args(["check", &change_id])
        .assert()
        .success();
}

#[test]
fn probe_cost_bounds_busy_host_excuse_discharges_baseline_and_final() {
    let repo = Repo::new();
    repo.redeclare_gates("[probes]\nbudget = \"1s\"\n");
    let change_id = opened_change_id(&stdout(
        repo.arc(&repo.root).args(["begin", "probe-busy-host"]),
    ));
    let worktree = repo.home.join(".worktrees/repo-probe-busy-host");

    stdout(
        repo.arc(&worktree)
            .args([
                "brief",
                &change_id,
                "--body-file",
                "-",
                "--probe",
                "marker=test -f probe-marker.txt",
            ])
            .write_stdin("Busy host probe contract\n"),
    );
    repo.commit(
        &worktree,
        "probe-marker.txt",
        "present\n",
        "feat: satisfy probe",
    );
    stdout(repo.arc(&worktree).args(["snapshot", &change_id]));
    stdout(
        repo.arc(&worktree)
            .args(["review", &change_id, "--verdict", "approved"]),
    );

    let readings = |instructions: u64, other: u64| {
        serde_json::json!({
            "instructions": instructions,
            "host_busy_ms": other + 100,
            "host_capacity_ms": 10000,
            "cpu_user_ms": 90,
            "cpu_system_ms": 10,
            "prior": {"busy_ms": 2600, "capacity_ms": 10000, "arc_cpu_ms": 100, "elapsed_ms": 1000},
            "host": {"logical_cpus": 10, "cpu_model": "fixture cpu", "unrestricted": true},
            "rule": {
                "version": 2,
                "instruction_ceiling_basis_points": 10300,
                "minimum_instruction_rate_basis_points": 1000,
                "minimum_other_basis_points": 2500,
                "wall_slack_basis_points": 12500,
                "minimum_prior_window_ms": 100,
                "clock_coverage_slack_basis_points": 500
            }
        })
        .to_string()
    };

    // Establish clean fitting references for both baseline and final phases.
    repo.arc(&worktree)
        .env("ARC_TEST_COMMAND_RUN_MS", "900")
        .env("ARC_TEST_GATE_WORK", readings(1000, 1000))
        .args([
            "verify",
            &change_id,
            "--probe",
            "marker",
            "--probe-phase",
            "baseline",
        ])
        .assert()
        .success();
    repo.arc(&worktree)
        .env("ARC_TEST_COMMAND_RUN_MS", "900")
        .env("ARC_TEST_GATE_WORK", readings(1000, 1000))
        .args(["verify", &change_id, "--probe", "marker"])
        .assert()
        .success();

    // Over-budget runs on a busy host with matching work are excused and discharge.
    let baseline_excused = stdout(
        repo.arc(&worktree)
            .env("ARC_TEST_COMMAND_RUN_MS", "1100")
            .env("ARC_TEST_GATE_WORK", readings(1020, 3000))
            .args([
                "verify",
                &change_id,
                "--probe",
                "marker",
                "--probe-phase",
                "baseline",
            ]),
    );
    assert!(
        baseline_excused.contains("accepted over budget"),
        "{baseline_excused}"
    );
    let final_excused = stdout(
        repo.arc(&worktree)
            .env("ARC_TEST_COMMAND_RUN_MS", "1100")
            .env("ARC_TEST_GATE_WORK", readings(1020, 3000))
            .args(["verify", &change_id, "--probe", "marker"]),
    );
    assert!(
        final_excused.contains("accepted over budget"),
        "{final_excused}"
    );

    let status = json_stdout(repo.arc(&worktree).args(["status", &change_id]));
    assert_eq!(status["probes"][0]["discriminating_at_head"], true);
    assert_eq!(status["probes"][0]["baseline_budget"]["verdict"], "excused");
    assert_eq!(status["probes"][0]["final_budget"]["verdict"], "excused");
    let show_md = stdout(repo.arc(&worktree).args(["show", &change_id]));
    assert!(show_md.contains("accepted over budget"), "{show_md}");
    repo.arc(&worktree)
        .args(["check", &change_id])
        .assert()
        .success();

    // Lowering the live budget via operator policy below the reference retires the excuse.
    repo.declare_gates_locally("[probes]\nbudget = \"800ms\"\n");
    let status = json_stdout(repo.arc(&worktree).args(["status", &change_id]));
    assert_eq!(status["probes"][0]["discriminating_at_head"], false);
    assert_eq!(
        status["probes"][0]["final_budget"]["verdict"],
        "over-budget"
    );
    repo.arc(&worktree)
        .args(["check", &change_id])
        .assert()
        .code(12);
}

#[test]
fn probe_timeout_kills_runaway_probe_and_refuses_discharge() {
    let repo = Repo::new();
    let change_id = opened_change_id(&stdout(
        repo.arc(&repo.root).args(["begin", "probe-timeout"]),
    ));
    let worktree = repo.home.join(".worktrees/repo-probe-timeout");

    stdout(
        repo.arc(&worktree)
            .args([
                "brief",
                &change_id,
                "--body-file",
                "-",
                "--probe",
                "hang=sleep 30",
                "--probe-timeout",
                "1s",
            ])
            .write_stdin("Timeout probe contract\n"),
    );
    repo.commit(&worktree, "work.txt", "change\n", "feat: commit");
    stdout(repo.arc(&worktree).args(["snapshot", &change_id]));
    stdout(
        repo.arc(&worktree)
            .args(["review", &change_id, "--verdict", "approved"]),
    );

    // Baseline timeout kills runaway probe and exits 1 (does not discharge baseline).
    let started = Instant::now();
    repo.arc(&worktree)
        .args([
            "verify",
            &change_id,
            "--probe",
            "hang",
            "--probe-phase",
            "baseline",
        ])
        .assert()
        .code(1);
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "baseline probe timeout did not kill runaway command promptly"
    );

    // Final timeout kills runaway probe and exits 1.
    let started = Instant::now();
    repo.arc(&worktree)
        .args(["verify", &change_id, "--probe", "hang"])
        .assert()
        .code(1);
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "final probe timeout did not kill runaway command promptly"
    );

    let show_json = json_stdout(repo.arc(&worktree).args(["show", &change_id, "--json"]));
    let verifications = show_json["verifications"].as_array().unwrap();
    assert_eq!(verifications.len(), 2);
    assert!(verifications
        .iter()
        .all(|entry| entry["timed_out"] == true && entry["result"] == "fail"));

    let status = json_stdout(repo.arc(&worktree).args(["status", &change_id]));
    assert_eq!(status["probes"][0]["timeout_seconds"], 1);
    assert_eq!(status["probes"][0]["discriminating_at_head"], false);
    repo.arc(&worktree)
        .args(["check", &change_id])
        .assert()
        .code(12);
}

#[test]
fn tighter_live_probe_timeout_invalidates_slower_and_unmeasured_receipts() {
    let repo = Repo::new();
    let change_id = opened_change_id(&stdout(
        repo.arc(&repo.root)
            .args(["begin", "probe-timeout-tighten"]),
    ));
    let worktree = repo.home.join(".worktrees/repo-probe-timeout-tighten");

    // Baseline fails after >1s via real wall-clock sleep; final passes immediately.
    stdout(
        repo.arc(&worktree)
            .args([
                "brief",
                &change_id,
                "--body-file",
                "-",
                "--probe",
                "marker=sh -c 'if test -f probe-marker.txt; then true; else sleep 1.2; exit 1; fi'",
            ])
            .write_stdin("Policy-tightened timeout contract\n"),
    );
    repo.commit(
        &worktree,
        "probe-marker.txt",
        "present\n",
        "feat: satisfy probe",
    );
    stdout(repo.arc(&worktree).args(["snapshot", &change_id]));
    stdout(
        repo.arc(&worktree)
            .args(["review", &change_id, "--verdict", "approved"]),
    );

    // Unbounded baseline (>1s) and final discharge the probe and check exits 0.
    repo.arc(&worktree)
        .args([
            "verify",
            &change_id,
            "--probe",
            "marker",
            "--probe-phase",
            "baseline",
        ])
        .assert()
        .success();
    repo.arc(&worktree)
        .args(["verify", &change_id, "--probe", "marker"])
        .assert()
        .success();
    let status = json_stdout(repo.arc(&worktree).args(["status", &change_id]));
    assert_eq!(status["probes"][0]["discriminating_at_head"], true);
    assert!(
        status["probes"][0]["baseline_run_ms"].as_u64().unwrap_or(0) > 1000,
        "expected real baseline sleep > 1000ms: {status}"
    );
    repo.arc(&worktree)
        .args(["check", &change_id])
        .assert()
        .success();

    // Tightening operator policy [probes] timeout = "1s" invalidates the slower baseline receipt.
    repo.declare_gates_locally("[probes]\ntimeout = \"1s\"\n");
    let status = json_stdout(repo.arc(&worktree).args(["status", &change_id]));
    assert_eq!(status["probes"][0]["timeout_seconds"], 1);
    assert_eq!(status["probes"][0]["discriminating_at_head"], false);
    let check = repo
        .arc(&worktree)
        .args(["check", &change_id])
        .output()
        .unwrap();
    assert_eq!(check.status.code(), Some(12));
    let check_text = String::from_utf8_lossy(&check.stdout);
    assert!(
        check_text.contains("baseline exceeded timeout"),
        "{check_text}"
    );
    assert!(
        check_text.contains("--probe-phase baseline"),
        "{check_text}"
    );
    let show_md = stdout(repo.arc(&worktree).args(["show", &change_id]));
    assert!(show_md.contains("[timeout 1s]"), "{show_md}");
    assert!(show_md.contains("exceeded timeout"), "{show_md}");

    // Test final receipt exceeding live timeout and unmeasured attested receipt under live timeout.
    let change2 = opened_change_id(&stdout(
        repo.arc(&repo.root).args(["begin", "probe-timeout-final"]),
    ));
    let wt2 = repo.home.join(".worktrees/repo-probe-timeout-final");
    // Remove local operator policy while recording unbounded receipts.
    repo.declare_gates_locally("");
    stdout(
        repo.arc(&wt2)
            .args([
                "brief",
                &change2,
                "--body-file",
                "-",
                "--probe",
                "marker=test -f probe-marker.txt",
            ])
            .write_stdin("Final timeout tightening contract\n"),
    );
    repo.commit(&wt2, "probe-marker.txt", "present\n", "feat: add marker");
    let head2 = repo.head(&wt2);
    stdout(repo.arc(&wt2).args(["snapshot", &change2]));
    stdout(
        repo.arc(&wt2)
            .args(["review", &change2, "--verdict", "approved"]),
    );
    repo.arc(&wt2)
        .env("ARC_TEST_COMMAND_RUN_MS", "200")
        .args([
            "verify",
            &change2,
            "--probe",
            "marker",
            "--probe-phase",
            "baseline",
        ])
        .assert()
        .success();
    repo.arc(&wt2)
        .env("ARC_TEST_COMMAND_RUN_MS", "1311")
        .args(["verify", &change2, "--probe", "marker"])
        .assert()
        .success();
    repo.arc(&wt2).args(["check", &change2]).assert().success();

    // Tightening timeout to 1s invalidates the 1311ms final receipt until rerun within 1s.
    repo.declare_gates_locally("[probes]\ntimeout = \"1s\"\n");
    let status2 = json_stdout(repo.arc(&wt2).args(["status", &change2]));
    assert_eq!(status2["probes"][0]["timeout_seconds"], 1);
    assert_eq!(status2["probes"][0]["discriminating_at_head"], false);
    let check2 = repo.arc(&wt2).args(["check", &change2]).output().unwrap();
    assert_eq!(check2.status.code(), Some(12));
    let check2_text = String::from_utf8_lossy(&check2.stdout);
    assert!(
        check2_text.contains("final exceeded timeout (ran 1.311s of 1s)"),
        "{check2_text}"
    );
    assert!(
        !check2_text.contains("--probe-phase baseline"),
        "next_action should point to final phase when baseline fits timeout:\n{check2_text}"
    );
    let show2 = stdout(repo.arc(&wt2).args(["show", &change2]));
    assert!(
        show2.contains("exceeded timeout, ran 1.311s of 1s"),
        "{show2}"
    );

    // An unmeasured attested final receipt also fails to discharge under a live timeout.
    let attested = repo
        .arc(&wt2)
        .args([
            "verify",
            &change2,
            "--probe",
            "marker",
            "--attest",
            "--result",
            "pass",
            "--tested-revision",
            &head2,
            "--execution-host",
            "remote",
            "--runner",
            "ci",
        ])
        .output()
        .unwrap();
    assert_eq!(attested.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&attested.stdout).contains("unmeasured for timeout 1s"),
        "{}",
        String::from_utf8_lossy(&attested.stdout)
    );
    let check2_unmeasured = repo.arc(&wt2).args(["check", &change2]).output().unwrap();
    assert_eq!(check2_unmeasured.status.code(), Some(12));
    assert!(
        String::from_utf8_lossy(&check2_unmeasured.stdout)
            .contains("final unmeasured for timeout 1s"),
        "{}",
        String::from_utf8_lossy(&check2_unmeasured.stdout)
    );

    // Rerunning final within 1s discharges the probe and makes check green again.
    repo.arc(&wt2)
        .env("ARC_TEST_COMMAND_RUN_MS", "250")
        .args(["verify", &change2, "--probe", "marker"])
        .assert()
        .success();
    let status2_ok = json_stdout(repo.arc(&wt2).args(["status", &change2]));
    assert_eq!(status2_ok["probes"][0]["discriminating_at_head"], true);
    repo.arc(&wt2).args(["check", &change2]).assert().success();
}

#[test]
fn undeclared_probes_remain_unaffected_without_cost_bounds() {
    let repo = Repo::new();
    let change_id = opened_change_id(&stdout(
        repo.arc(&repo.root).args(["begin", "probe-unbounded"]),
    ));
    let worktree = repo.home.join(".worktrees/repo-probe-unbounded");

    stdout(
        repo.arc(&worktree)
            .args([
                "brief",
                &change_id,
                "--body-file",
                "-",
                "--probe",
                "marker=test -f probe-marker.txt",
            ])
            .write_stdin("Unbounded probe contract\n"),
    );
    repo.commit(
        &worktree,
        "probe-marker.txt",
        "present\n",
        "feat: satisfy probe",
    );
    stdout(repo.arc(&worktree).args(["snapshot", &change_id]));
    stdout(
        repo.arc(&worktree)
            .args(["review", &change_id, "--verdict", "approved"]),
    );

    repo.arc(&worktree)
        .env("ARC_TEST_COMMAND_RUN_MS", "60000")
        .args([
            "verify",
            &change_id,
            "--probe",
            "marker",
            "--probe-phase",
            "baseline",
        ])
        .assert()
        .success();
    repo.arc(&worktree)
        .env("ARC_TEST_COMMAND_RUN_MS", "60000")
        .args(["verify", &change_id, "--probe", "marker"])
        .assert()
        .success();

    let status = json_stdout(repo.arc(&worktree).args(["status", &change_id]));
    let probe = status["probes"][0].as_object().unwrap();
    assert_eq!(probe["discriminating_at_head"], true);
    for omitted in [
        "budget_ms",
        "budget_sources",
        "timeout_seconds",
        "baseline_budget",
        "final_budget",
    ] {
        assert!(
            !probe.contains_key(omitted),
            "unexpected {omitted} on unbounded probe: {probe:?}"
        );
    }
    repo.arc(&worktree)
        .args(["check", &change_id])
        .assert()
        .success();
}

#[test]
fn undischargeable_probe_recovery_preserves_budget_and_timeout() {
    let repo = Repo::new();
    let change_id = opened_change_id(&stdout(
        repo.arc(&repo.root).args(["begin", "probe-redeclare"]),
    ));
    let worktree = repo.home.join(".worktrees/repo-probe-redeclare");
    repo.commit(&worktree, "done.txt", "done\n", "feat: commit first");
    stdout(
        repo.arc(&worktree)
            .args([
                "brief",
                &change_id,
                "--body-file",
                "-",
                "--probe",
                "marker=test -f done.txt",
                "--probe-budget",
                "2.5s",
                "--probe-timeout",
                "45s",
            ])
            .write_stdin("Late brief\n"),
    );
    stdout(repo.arc(&worktree).args(["snapshot", &change_id]));
    let check_text = stdout_any_status(repo.arc(&worktree).args(["check", &change_id]));
    assert!(check_text.contains("\"budget_ms\":2500"), "{check_text}");
    assert!(
        check_text.contains("\"timeout_seconds\":45"),
        "{check_text}"
    );
}

/// Invariant I5 (integration cannot weaken the target's required evidence).
/// Claim: a change linked to a standing local progress item with `proof = required`
/// blocks `check` and `integrate` with exit 23 (`items-unproved`) until covered by
/// a discriminating acceptance probe bound to that item on the current patchset's
/// brief; an unbound discriminating probe or an undischarged covering probe never
/// satisfies the requirement.
/// Rejected bad state: a change linked to a proof-required item without a covering
/// discharged probe passing `check` (exit 0) or integrating.
#[test]
fn proof_required_item_blocks_until_covered_by_discharged_probe() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args([
        "progress",
        "start",
        "proofs",
        "--title",
        "Proofs",
        "--proof",
        "required",
        "--item",
        "Deliver marker",
    ]));
    let change_id = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "proof-item",
        "--no-worktree",
        "--item",
        "proofs:i1",
    ])));
    let base_revision = repo.head(&repo.root);
    stdout(
        repo.arc(&repo.root)
            .args([
                "brief",
                &change_id,
                "--body-file",
                "-",
                "--probe",
                "marker=test -f marker.txt",
            ])
            .write_stdin("Contract without item binding\n"),
    );
    // Baseline fails in-place before the commit lands.
    repo.arc(&repo.root)
        .args([
            "verify",
            &change_id,
            "--probe",
            "marker",
            "--probe-phase",
            "baseline",
        ])
        .assert()
        .success();
    repo.commit(&repo.root, "marker.txt", "present\n", "feat: add marker");
    stdout(repo.arc(&repo.root).args(["snapshot", &change_id]));
    stdout(
        repo.arc(&repo.root)
            .args(["review", &change_id, "--verdict", "approved"]),
    );
    repo.arc(&repo.root)
        .args(["verify", &change_id, "--probe", "marker"])
        .assert()
        .success();

    // Unbound discriminating probe leaves proofs:i1 unproved: check and integrate refuse with 23.
    let output = repo
        .arc(&repo.root)
        .args(["check", &change_id, "--json"])
        .assert()
        .code(23)
        .get_output()
        .stdout
        .clone();
    let check: serde_json::Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(check["ready"], false);
    assert_eq!(check["exit_code"], 23);
    assert!(check["blockers"]
        .as_array()
        .unwrap()
        .iter()
        .any(|b| b["blocker"] == "items-unproved" && b["exit_code"] == 23));
    assert_eq!(check["unproved_items"][0]["topic"], "proofs");
    assert_eq!(check["unproved_items"][0]["item"], "i1");
    repo.arc(&repo.root)
        .args(["integrate", &change_id])
        .assert()
        .code(23);

    // Bind the probe via brief v2 and re-snapshot: before discharging v2, both 12 and 23 stand.
    stdout(repo.arc(&repo.root).args([
        "brief",
        &change_id,
        "--for",
        "marker=proofs:i1",
        "--cause-note",
        "bind marker probe to proofs:i1",
    ]));
    stdout(repo.arc(&repo.root).args(["snapshot", &change_id]));
    stdout(
        repo.arc(&repo.root)
            .args(["review", &change_id, "--verdict", "approved"]),
    );
    let mid_out = repo
        .arc(&repo.root)
        .args(["check", &change_id, "--json"])
        .assert()
        .code(12)
        .get_output()
        .stdout
        .clone();
    let mid: serde_json::Value = serde_json::from_slice(&mid_out).unwrap();
    let mid_blockers: Vec<&str> = mid["blockers"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|b| b["blocker"].as_str())
        .collect();
    assert_eq!(
        mid_blockers,
        vec!["acceptance-probes-not-green", "items-unproved"]
    );

    // Discharge brief v2's covering probe at base and head: check clears to exit 0.
    git(&repo.root, &["switch", "--detach", &base_revision]);
    repo.arc(&repo.root)
        .args([
            "verify",
            &change_id,
            "--probe",
            "marker",
            "--probe-phase",
            "baseline",
        ])
        .assert()
        .success();
    git(&repo.root, &["switch", "arc/proof-item"]);
    repo.arc(&repo.root)
        .args(["verify", &change_id, "--probe", "marker"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["check", &change_id])
        .assert()
        .success();
}

/// Claim: proof enforcement honors probe budgets (an over-budget covering probe
/// leaves `items-unproved` active), leaves non-proof series and opted-out items
/// unaffected, ignores cross-project series (local-journal-only), and renders
/// `prove_item:<topic>:<item>` guidance in `status`, `check --explain`, and `show --json`.
#[test]
fn proof_enforcement_respects_budget_opt_in_and_local_scope() {
    let repo = Repo::new();

    // 1. Plain series (`proof = none` by default): zero refusal, no `unproved_items`.
    stdout(repo.arc(&repo.root).args([
        "progress",
        "start",
        "ordinary",
        "--title",
        "Ordinary",
        "--item",
        "Plain task",
    ]));
    let plain_change = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "plain-work",
        "--item",
        "ordinary:i1",
    ])));
    let plain_wt = repo.home.join(".worktrees/repo-plain-work");
    repo.commit(&plain_wt, "plain.txt", "ok\n", "feat: plain work");
    stdout(repo.arc(&plain_wt).args(["snapshot", &plain_change]));
    stdout(
        repo.arc(&plain_wt)
            .args(["review", &plain_change, "--verdict", "approved"]),
    );
    let plain_check = json_stdout(repo.arc(&plain_wt).args(["check", &plain_change, "--json"]));
    assert_eq!(plain_check["ready"], true);
    assert!(plain_check.get("unproved_items").is_none());
    let plain_show = json_stdout(repo.arc(&plain_wt).args(["show", &plain_change, "--json"]));
    assert!(plain_show.get("unproved_items").is_none());

    // 2. Cross-project `proof = required` series linked to this project's change is NOT proof-checked.
    let foreign = repo.home.join("foreign-proj");
    fs::create_dir_all(&foreign).unwrap();
    git(&foreign, &["init", "-b", "master"]);
    git(&foreign, &["config", "user.name", "Tester"]);
    git(&foreign, &["config", "user.email", "tester@arc.local"]);
    fs::write(foreign.join("README.md"), "# Foreign\n").unwrap();
    git(&foreign, &["add", "README.md"]);
    git(&foreign, &["commit", "-m", "chore: init"]);
    stdout(repo.arc(&foreign).args([
        "progress",
        "start",
        "remote-proofs",
        "--title",
        "Remote Proofs",
        "--proof",
        "required",
        "--item",
        "Remote item",
    ]));
    // Register local repo in workspace registry by opening plain_change above; link remote item to local change.
    let local_slug = repo.root.file_name().unwrap().to_string_lossy().to_string();
    stdout(repo.arc(&foreign).args([
        "progress",
        "link",
        "remote-proofs",
        "i1",
        &format!("{local_slug}::{plain_change}"),
    ]));
    // Local check STILL passes (exit 0) because proof scope is local-journal-only!
    repo.arc(&plain_wt)
        .args(["check", &plain_change])
        .assert()
        .success();

    // 3. Local `proof = required` series with budget-bounded covering probe + per-item opt-out.
    stdout(repo.arc(&repo.root).args([
        "progress",
        "start",
        "guarded",
        "--title",
        "Guarded",
        "--proof",
        "required",
        "--item",
        "Fast deliverable",
        "--item",
        "Opted out deliverable",
    ]));
    stdout(
        repo.arc(&repo.root)
            .args(["progress", "proof", "guarded", "none", "--item", "i2"]),
    );
    let guarded_change = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "guarded-work",
        "--item",
        "guarded:i1",
        "--item",
        "guarded:i2",
    ])));
    let guarded_wt = repo.home.join(".worktrees/repo-guarded-work");
    let base_rev = repo.head(&guarded_wt);
    repo.commit(&guarded_wt, "fast.txt", "ok\n", "feat: deliver fast");
    stdout(repo.arc(&guarded_wt).args(["snapshot", &guarded_change]));
    stdout(
        repo.arc(&guarded_wt)
            .args(["review", &guarded_change, "--verdict", "approved"]),
    );

    // Before binding a probe: only guarded:i1 is unproved (guarded:i2 opted out).
    let st = json_stdout(repo.arc(&guarded_wt).args(["status", &guarded_change]));
    assert_eq!(st["next_action"], "prove_item:guarded:i1");
    assert_eq!(st["unproved_items"].as_array().unwrap().len(), 1);
    assert_eq!(st["unproved_items"][0]["item"], "i1");

    let show_json = json_stdout(
        repo.arc(&guarded_wt)
            .args(["show", &guarded_change, "--json"]),
    );
    assert_eq!(show_json["unproved_items"][0]["topic"], "guarded");
    assert_eq!(show_json["unproved_items"][0]["item"], "i1");

    let explain =
        stdout_any_status(
            repo.arc(&guarded_wt)
                .args(["check", &guarded_change, "--explain"]),
        );
    assert!(explain.contains("guarded:i1"), "{explain}");
    assert!(
        explain.contains("Exit code: 23 (items-unproved)"),
        "{explain}"
    );

    // Declare covering probe with 100ms budget, discharge baseline fast, but final OVER budget -> still unproved!
    stdout(
        repo.arc(&guarded_wt)
            .args([
                "brief",
                &guarded_change,
                "--body-file",
                "-",
                "--base",
                &base_rev,
                "--probe",
                "fast-check=test -f fast.txt",
                "--probe-budget",
                "100ms",
                "--for",
                "guarded:i1",
            ])
            .write_stdin("Guarded contract\n"),
    );
    stdout(repo.arc(&guarded_wt).args(["snapshot", &guarded_change]));
    stdout(
        repo.arc(&guarded_wt)
            .args(["review", &guarded_change, "--verdict", "approved"]),
    );
    repo.arc(&guarded_wt)
        .env("ARC_TEST_COMMAND_RUN_MS", "20")
        .args([
            "verify",
            &guarded_change,
            "--probe",
            "fast-check",
            "--probe-phase",
            "baseline",
        ])
        .assert()
        .success();
    repo.arc(&guarded_wt)
        .env("ARC_TEST_COMMAND_RUN_MS", "250")
        .args(["verify", &guarded_change, "--probe", "fast-check"])
        .assert()
        .code(1);
    let over_out = repo
        .arc(&guarded_wt)
        .args(["check", &guarded_change, "--json"])
        .assert()
        .code(12)
        .get_output()
        .stdout
        .clone();
    let over: serde_json::Value = serde_json::from_slice(&over_out).unwrap();
    assert_eq!(over["unproved_items"][0]["item"], "i1");

    // Re-run final within budget: both blockers clear and check exits 0!
    repo.arc(&guarded_wt)
        .env("ARC_TEST_COMMAND_RUN_MS", "30")
        .args(["verify", &guarded_change, "--probe", "fast-check"])
        .assert()
        .success();
    repo.arc(&guarded_wt)
        .args(["check", &guarded_change])
        .assert()
        .success();
}

/// Claim: proof checking leaves repositories without a local journal (or with an
/// empty journal directory lacking `events.jsonl`) unaffected, and fails closed
/// with exit 23 (`items-unproved`) and a named `proof_check_error` whenever an
/// existing local journal is unreadable, corrupt, or cannot be resolved.
#[test]
fn proof_check_fails_closed_on_unreadable_or_unresolvable_journal_and_allows_absent_journal() {
    use std::os::unix::fs::PermissionsExt;

    let repo = Repo::new();
    let change_id = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "journal-fail-closed",
        "--no-worktree",
    ])));
    repo.commit(&repo.root, "work.txt", "ok\n", "feat: deliver work");
    stdout(repo.arc(&repo.root).args(["snapshot", &change_id]));
    stdout(
        repo.arc(&repo.root)
            .args(["review", &change_id, "--verdict", "approved"]),
    );

    // 1. Journal directory does not exist -> unaffected (exit 0, no proof_check_error).
    let jdir = PathBuf::from(stdout(repo.arc(&repo.root).args(["journal", "dir"])).trim());
    if jdir.exists() {
        fs::remove_dir_all(&jdir).unwrap();
    }
    assert!(!jdir.exists(), "journal dir should be absent for case 1");
    let absent_check = json_stdout(repo.arc(&repo.root).args(["check", &change_id, "--json"]));
    assert_eq!(absent_check["ready"], true);
    assert!(absent_check.get("proof_check_error").is_none());

    // 2. Journal directory exists without events.jsonl -> still unaffected (exit 0).
    fs::create_dir_all(&jdir).unwrap();
    let empty_dir_check = json_stdout(repo.arc(&repo.root).args(["check", &change_id, "--json"]));
    assert_eq!(empty_dir_check["ready"], true);
    assert!(empty_dir_check.get("proof_check_error").is_none());

    // 3. Create a proof-required series linked to this change, then make events.jsonl unreadable.
    stdout(repo.arc(&repo.root).args([
        "progress",
        "start",
        "req-series",
        "--title",
        "Required Series",
        "--proof",
        "required",
        "--item",
        "Must be proved",
    ]));
    stdout(
        repo.arc(&repo.root)
            .args(["progress", "link", "req-series", "i1", &change_id]),
    );
    let events_path = jdir.join("events.jsonl");
    let original_bytes = fs::read(&events_path).unwrap();
    fs::set_permissions(&events_path, fs::Permissions::from_mode(0o000)).unwrap();

    let unreadable_out = repo
        .arc(&repo.root)
        .args(["check", &change_id, "--json"])
        .assert()
        .code(23)
        .get_output()
        .stdout
        .clone();
    let unreadable: serde_json::Value = serde_json::from_slice(&unreadable_out).unwrap();
    assert_eq!(unreadable["ready"], false);
    assert_eq!(unreadable["exit_code"], 23);
    assert!(unreadable["proof_check_error"]
        .as_str()
        .is_some_and(|msg| msg.contains("events.jsonl")));
    let st_unreadable = json_stdout(repo.arc(&repo.root).args(["status", &change_id]));
    assert_eq!(st_unreadable["next_action"], "repair_journal");
    assert!(st_unreadable["proof_check_error"].is_string());
    let show_unreadable = json_stdout(repo.arc(&repo.root).args(["show", &change_id, "--json"]));
    assert!(show_unreadable["proof_check_error"].is_string());
    let explain = stdout_any_status(
        repo.arc(&repo.root)
            .args(["check", &change_id, "--explain"]),
    );
    assert!(
        explain.contains("local journal unreadable")
            && explain.contains("Exit code: 23 (items-unproved)"),
        "{explain}"
    );
    repo.arc(&repo.root)
        .args(["integrate", &change_id])
        .assert()
        .code(23);

    // Restore permissions so subsequent cases and cleanup work cleanly.
    fs::set_permissions(&events_path, fs::Permissions::from_mode(0o644)).unwrap();

    // 4. Corrupt non-JSON line in events.jsonl fails closed with exit 23 and line number.
    fs::write(&events_path, "{not valid json\n").unwrap();
    let corrupt_out = repo
        .arc(&repo.root)
        .args(["check", &change_id, "--json"])
        .assert()
        .code(23)
        .get_output()
        .stdout
        .clone();
    let corrupt: serde_json::Value = serde_json::from_slice(&corrupt_out).unwrap();
    assert!(corrupt["proof_check_error"]
        .as_str()
        .is_some_and(|msg| msg.contains("malformed JSON") && msg.contains("line 1")));

    // 5. Torn trailing line without newline fails closed with exit 23.
    let mut torn = original_bytes.clone();
    torn.extend_from_slice(b"{\"schema\":\"journal-events/2\"");
    fs::write(&events_path, &torn).unwrap();
    let torn_out = repo
        .arc(&repo.root)
        .args(["check", &change_id, "--json"])
        .assert()
        .code(23)
        .get_output()
        .stdout
        .clone();
    let torn_json: serde_json::Value = serde_json::from_slice(&torn_out).unwrap();
    assert!(torn_json["proof_check_error"]
        .as_str()
        .is_some_and(|msg| msg.contains("torn trailing event")));

    // Restore valid journal bytes.
    fs::write(&events_path, &original_bytes).unwrap();

    // 6. Unresolvable journal (ARC_JOURNAL_DIR pointing at a regular file) fails closed with exit 23.
    let bogus_file = repo.home.join("not-a-journal-dir");
    fs::write(&bogus_file, "file\n").unwrap();
    let bogus_out = repo
        .arc(&repo.root)
        .env("ARC_JOURNAL_DIR", &bogus_file)
        .args(["check", &change_id, "--json"])
        .assert()
        .code(23)
        .get_output()
        .stdout
        .clone();
    let bogus_json: serde_json::Value = serde_json::from_slice(&bogus_out).unwrap();
    assert!(bogus_json["proof_check_error"]
        .as_str()
        .is_some_and(|msg| msg.contains("is not a directory")));

    // 7. Unreadable journal directory (chmod 000) fails closed with exit 23.
    fs::set_permissions(&jdir, fs::Permissions::from_mode(0o000)).unwrap();
    let unreadable_dir_out = repo
        .arc(&repo.root)
        .args(["check", &change_id, "--json"])
        .assert()
        .code(23)
        .get_output()
        .stdout
        .clone();
    let unreadable_dir: serde_json::Value = serde_json::from_slice(&unreadable_dir_out).unwrap();
    assert!(
        unreadable_dir["proof_check_error"]
            .as_str()
            .is_some_and(|msg| msg.contains("events.jsonl")),
        "expected unreadable journal dir error, got: {unreadable_dir}"
    );
    fs::set_permissions(&jdir, fs::Permissions::from_mode(0o755)).unwrap();

    // 8. Empty ARC_JOURNAL_DIR makes resolve_dir fail -> fails closed with exit 23.
    let resolve_err_out = repo
        .arc(&repo.root)
        .env("ARC_JOURNAL_DIR", "")
        .args(["check", &change_id, "--json"])
        .assert()
        .code(23)
        .get_output()
        .stdout
        .clone();
    let resolve_err: serde_json::Value = serde_json::from_slice(&resolve_err_out).unwrap();
    assert!(
        resolve_err["proof_check_error"]
            .as_str()
            .is_some_and(|msg| msg.contains("cannot resolve local project journal")),
        "expected resolve error, got: {resolve_err}"
    );

    // 9. Malformed recognized event (corrupted timestamp on `item-linked`) fails closed with exit 23.
    let corrupted_ts = String::from_utf8(original_bytes.clone())
        .unwrap()
        .lines()
        .map(|line| {
            if line.contains("\"event\":\"item-linked\"") {
                let mut val: serde_json::Value = serde_json::from_str(line).unwrap();
                val["ts"] = serde_json::json!("not-a-timestamp");
                serde_json::to_string(&val).unwrap()
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    fs::write(&events_path, corrupted_ts).unwrap();
    let bad_link_out = repo
        .arc(&repo.root)
        .args(["check", &change_id, "--json"])
        .assert()
        .code(23)
        .get_output()
        .stdout
        .clone();
    let bad_link: serde_json::Value = serde_json::from_slice(&bad_link_out).unwrap();
    assert!(
        bad_link["proof_check_error"]
            .as_str()
            .is_some_and(|msg| msg.contains("malformed 'item-linked' journal event")),
        "expected malformed item-linked error, got: {bad_link}"
    );
    fs::write(&events_path, &original_bytes).unwrap();

    // 10. Dangling symlink in a parent component of the journal path fails closed with exit 23.
    let dangling_parent = repo.home.join("dangling-journal-parent");
    std::os::unix::fs::symlink(repo.home.join("nonexistent-target"), &dangling_parent).unwrap();
    let nested_under_dangling = dangling_parent.join("child-journal");
    let dangling_out = repo
        .arc(&repo.root)
        .env("ARC_JOURNAL_DIR", &nested_under_dangling)
        .args(["check", &change_id, "--json"])
        .assert()
        .code(23)
        .get_output()
        .stdout
        .clone();
    let dangling_json: serde_json::Value = serde_json::from_slice(&dangling_out).unwrap();
    assert!(
        dangling_json["proof_check_error"]
            .as_str()
            .is_some_and(|msg| msg.contains("dangling or inaccessible symlink")),
        "expected dangling symlink error, got: {dangling_json}"
    );

    // 11. Forward compatibility: an unknown `milestone-*` event under a supported
    // schema is ignored and does NOT fail closed on an unrelated ready change,
    // while a malformed recognized `milestone-wave-added` event DOES fail closed.
    let forward_repo = Repo::new();
    let fwd_cid = opened_change_id(&stdout(forward_repo.arc(&forward_repo.root).args([
        "begin",
        "fwd-compat",
        "--no-worktree",
    ])));
    forward_repo.commit(&forward_repo.root, "ok.txt", "ok\n", "feat: ok");
    stdout(
        forward_repo
            .arc(&forward_repo.root)
            .args(["snapshot", &fwd_cid]),
    );
    stdout(forward_repo.arc(&forward_repo.root).args([
        "review",
        &fwd_cid,
        "--verdict",
        "approved",
    ]));
    let fwd_jdir = PathBuf::from(
        stdout(
            forward_repo
                .arc(&forward_repo.root)
                .args(["journal", "dir"]),
        )
        .trim(),
    );
    fs::create_dir_all(&fwd_jdir).unwrap();
    let fwd_events = fwd_jdir.join("events.jsonl");
    fs::write(
        &fwd_events,
        "{\"schema\":\"journal-events/2\",\"ts\":\"2026-12-02T00:00:00Z\",\"event\":\"milestone-future-advisory\",\"topic\":\"m\",\"file\":\"20261202T000000Z-m-milestone.md\"}\n",
    )
    .unwrap();
    forward_repo
        .arc(&forward_repo.root)
        .args(["check", &fwd_cid, "--json"])
        .assert()
        .code(0);

    // Malformed recognized milestone event fails closed with exit 23.
    fs::write(
        &fwd_events,
        "{\"schema\":\"journal-events/2\",\"ts\":\"2026-12-02T00:00:00Z\",\"event\":\"milestone-wave-added\",\"topic\":\"m\",\"file\":\"20261202T000000Z-m-milestone.md\"}\n",
    )
    .unwrap();
    forward_repo
        .arc(&forward_repo.root)
        .args(["check", &fwd_cid, "--json"])
        .assert()
        .code(23);
}

#[test]
fn brief_refuses_duplicate_canonical_probe_item_bindings_via_for_and_probes_json() {
    let repo = Repo::new();
    let series_file = stdout(repo.arc(&repo.root).args([
        "progress", "start", "demo", "--title", "Demo", "--proof", "required", "--item", "One",
    ]))
    .lines()
    .next()
    .unwrap()
    .to_string();
    let cid = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "dup-for",
        "--no-worktree",
        "--item",
        "demo:i1",
    ])));

    // Duplicate via topic + canonical filename in `--for` is refused.
    repo.arc(&repo.root)
        .args([
            "brief",
            &cid,
            "--body-file",
            "-",
            "--probe",
            "p=test -f a.txt",
            "--for",
            "demo:i1",
            "--for",
            &format!("{series_file}:i1"),
        ])
        .write_stdin("Brief body\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains("duplicate --for item"));

    // Duplicate via topic + canonical filename in `--probes-json` is refused.
    let probes_json = serde_json::json!([{
        "name": "p",
        "command": "test -f a.txt",
        "items": ["demo:i1", format!("{series_file}:i1")],
    }])
    .to_string();
    repo.arc(&repo.root)
        .args([
            "brief",
            &cid,
            "--body-file",
            "-",
            "--probes-json",
            &probes_json,
        ])
        .write_stdin("Brief body\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains("duplicate item"));

    // Valid single binding succeeds, and idempotent reassertion across brief v2 succeeds.
    repo.arc(&repo.root)
        .args([
            "brief",
            &cid,
            "--body-file",
            "-",
            "--probe",
            "p=test -f a.txt",
            "--for",
            "demo:i1",
        ])
        .write_stdin("Brief body\n")
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "brief",
            &cid,
            "--cause-note",
            "idempotent reassert",
            "--for",
            &format!("p={series_file}:i1"),
        ])
        .assert()
        .success();
}

/// Invariant I5 (integration cannot weaken the target's required evidence).
/// Claim: a change whose current patchset binds a brief with `siblings = "enforce"`
/// (such as the built-in `bounded` scaffold) blocks `check` and `integrate` with
/// exit 22 (`siblings-unchanged`) until every declared `changed` path is touched
/// between the brief's base revision and the patchset head; changing the missing
/// sibling, snapshotting, and approving clears `check` to exit 0.
/// Rejected bad state: an enforced-siblings change with an untouched declared
/// `changed` sibling passing `check` (exit 0) or integrating.
#[test]
fn enforced_siblings_block_until_declared_paths_change() {
    let repo = Repo::new();
    let change_id = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "enforced-siblings",
        "--no-worktree",
    ])));
    let brief_body = "\
## Ledger
Bounded-plan witness slice.

## Siblings
```siblings
changed first.txt
changed second.txt
```

## Scope
Update both declared sibling paths.

## Out of scope
Unrelated files.

## Acceptance
Both declared sibling paths change between base and patchset head.
";
    stdout(
        repo.arc(&repo.root)
            .args([
                "brief",
                &change_id,
                "--scaffold",
                "bounded",
                "--body-file",
                "-",
            ])
            .write_stdin(brief_body),
    );

    // Touch only one of the two declared `changed` siblings.
    repo.commit(
        &repo.root,
        "first.txt",
        "one\n",
        "feat: touch first sibling",
    );
    stdout(repo.arc(&repo.root).args(["snapshot", &change_id]));
    stdout(
        repo.arc(&repo.root)
            .args(["review", &change_id, "--verdict", "approved"]),
    );

    let output = repo
        .arc(&repo.root)
        .args(["check", &change_id, "--json"])
        .assert()
        .code(22)
        .get_output()
        .stdout
        .clone();
    let check: serde_json::Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(check["ready"], false);
    assert_eq!(check["exit_code"], 22);
    assert!(check["blockers"]
        .as_array()
        .unwrap()
        .iter()
        .any(|b| b["blocker"] == "siblings-unchanged" && b["exit_code"] == 22));
    assert_eq!(check["siblings"]["enforced"], true);
    assert_eq!(
        check["siblings"]["missing_changed"],
        serde_json::json!(["second.txt"])
    );
    repo.arc(&repo.root)
        .args(["integrate", &change_id])
        .assert()
        .code(22);

    // Touch the missing sibling, snapshot, and approve: check clears to exit 0.
    repo.commit(
        &repo.root,
        "second.txt",
        "two\n",
        "feat: touch second sibling",
    );
    stdout(repo.arc(&repo.root).args(["snapshot", &change_id]));
    stdout(
        repo.arc(&repo.root)
            .args(["review", &change_id, "--verdict", "approved"]),
    );
    repo.arc(&repo.root)
        .args(["check", &change_id])
        .assert()
        .success();
}

/// Claim: deletions count as touched, renames count both old and new paths as
/// touched (`--no-renames`), and directory prefixes match nested paths under
/// `siblings = "enforce"`.
#[test]
fn enforced_siblings_match_deletions_renames_and_directory_prefixes() {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join("dir/nested")).unwrap();
    fs::create_dir_all(repo.root.join("keep")).unwrap();
    fs::write(repo.root.join("to_delete.txt"), "delete me\n").unwrap();
    fs::write(repo.root.join("old_name.txt"), "rename me with same body\n").unwrap();
    fs::write(repo.root.join("dir/nested/file.txt"), "v1\n").unwrap();
    fs::write(repo.root.join("keep/stable.txt"), "stable\n").unwrap();
    git(&repo.root, &["add", "."]);
    git(&repo.root, &["commit", "-m", "chore: seed sibling files"]);

    let change_id = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "siblings-diff-rules",
        "--no-worktree",
    ])));
    let brief_body = "\
## Ledger
CA0 diff matching test.

## Siblings
```siblings
changed to_delete.txt
changed old_name.txt
changed new_name.txt
changed dir/
unaffected keep/stable.txt -- untouched
```

## Scope
Delete, rename, and edit beneath dir/.

## Out of scope
keep/stable.txt.

## Acceptance
Diff check matches deletion, both rename sides, and directory prefix.
";
    stdout(
        repo.arc(&repo.root)
            .args([
                "brief",
                &change_id,
                "--scaffold",
                "bounded",
                "--body-file",
                "-",
            ])
            .write_stdin(brief_body),
    );

    git(&repo.root, &["rm", "to_delete.txt"]);
    git(&repo.root, &["mv", "old_name.txt", "new_name.txt"]);
    fs::write(repo.root.join("dir/nested/file.txt"), "v2\n").unwrap();
    git(&repo.root, &["add", "dir/nested/file.txt"]);
    git(
        &repo.root,
        &["commit", "-m", "feat: delete, rename, and edit nested path"],
    );

    stdout(repo.arc(&repo.root).args(["snapshot", &change_id]));
    stdout(
        repo.arc(&repo.root)
            .args(["review", &change_id, "--verdict", "approved"]),
    );

    let check = json_stdout(repo.arc(&repo.root).args(["check", &change_id, "--json"]));
    assert_eq!(check["ready"], true);
    assert_eq!(check["exit_code"], 0);
    assert_eq!(check["siblings"]["enforced"], true);
    assert_eq!(check["siblings"]["missing_changed"], serde_json::json!([]));
    assert_eq!(check["siblings"]["undeclared_scope"], serde_json::json!([]));
}

/// Claim: advisory siblings mode, plain briefs with a `siblings` block, and
/// `undeclared_scope` (even under `siblings = "enforce"`) never block readiness
/// and emit advisories; plain briefs without a `siblings` block omit `siblings`
/// from JSON and remain completely unaffected.
#[test]
fn siblings_advisory_undeclared_scope_and_opt_in_isolation() {
    let repo = Repo::new();

    // 1. Plain brief without a `siblings` block is completely unaffected.
    let plain_id = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "plain-brief",
        "--no-worktree",
    ])));
    stdout(
        repo.arc(&repo.root)
            .args(["brief", &plain_id, "--body-file", "-"])
            .write_stdin("Ordinary contract without siblings block.\n"),
    );
    repo.commit(&repo.root, "plain.txt", "ok\n", "feat: plain change");
    stdout(repo.arc(&repo.root).args(["snapshot", &plain_id]));
    stdout(
        repo.arc(&repo.root)
            .args(["review", &plain_id, "--verdict", "approved"]),
    );
    let plain_check = json_stdout(repo.arc(&repo.root).args(["check", &plain_id, "--json"]));
    assert_eq!(plain_check["ready"], true);
    assert!(plain_check.get("siblings").is_none());
    let plain_status = json_stdout(repo.arc(&repo.root).args(["status", &plain_id]));
    assert!(plain_status.get("siblings").is_none());
    let plain_show = json_stdout(repo.arc(&repo.root).args(["show", &plain_id, "--json"]));
    assert!(plain_show.get("siblings").is_none());

    // Reset back to master for next changes.
    git(&repo.root, &["switch", "master"]);

    // 2. Plain brief WITH a `siblings` block runs in advisory mode (exit 0 + advisories).
    let adv_plain_id = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "plain-with-siblings",
        "--no-worktree",
    ])));
    stdout(
        repo.arc(&repo.root)
            .args(["brief", &adv_plain_id, "--body-file", "-"])
            .write_stdin("```siblings\nchanged missing.txt\n```\n"),
    );
    repo.commit(&repo.root, "extra.txt", "extra\n", "feat: touch extra");
    stdout(repo.arc(&repo.root).args(["snapshot", &adv_plain_id]));
    stdout(
        repo.arc(&repo.root)
            .args(["review", &adv_plain_id, "--verdict", "approved"]),
    );
    let adv_check = json_stdout(
        repo.arc(&repo.root)
            .args(["check", &adv_plain_id, "--json"]),
    );
    assert_eq!(adv_check["ready"], true);
    assert_eq!(adv_check["exit_code"], 0);
    assert_eq!(adv_check["siblings"]["enforced"], false);
    assert_eq!(
        adv_check["siblings"]["missing_changed"],
        serde_json::json!(["missing.txt"])
    );
    assert_eq!(
        adv_check["siblings"]["undeclared_scope"],
        serde_json::json!(["extra.txt"])
    );
    let adv_codes: Vec<&str> = adv_check["advisories"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|a| a["code"].as_str())
        .collect();
    assert!(adv_codes.contains(&"siblings-unchanged"), "{adv_codes:?}");
    assert!(adv_codes.contains(&"undeclared-scope"), "{adv_codes:?}");

    let adv_explain = stdout(
        repo.arc(&repo.root)
            .args(["check", &adv_plain_id, "--explain"]),
    );
    assert!(adv_explain.contains("missing.txt"), "{adv_explain}");
    assert!(adv_explain.contains("extra.txt"), "{adv_explain}");
    assert!(
        adv_explain.contains("Ready to integrate (exit 0)"),
        "{adv_explain}"
    );

    let adv_show_text = stdout(repo.arc(&repo.root).args(["show", &adv_plain_id]));
    assert!(
        adv_show_text.contains("## Siblings (advisory)"),
        "{adv_show_text}"
    );
    assert!(adv_show_text.contains("missing.txt"), "{adv_show_text}");
    assert!(adv_show_text.contains("extra.txt"), "{adv_show_text}");
    let adv_show_json = json_stdout(repo.arc(&repo.root).args(["show", &adv_plain_id, "--json"]));
    assert_eq!(adv_show_json["siblings"]["enforced"], false);

    // 3. Repo template with `siblings = "advisory"` allows omitting block and evaluates present block advisory.
    git(&repo.root, &["switch", "master"]);
    fs::create_dir_all(repo.root.join(".arc/templates")).unwrap();
    fs::write(
        repo.root.join(".arc/templates/adv.md"),
        "+++\nsiblings = \"advisory\"\n+++\n\n{{body}}\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/templates/adv.md"]);
    git(
        &repo.root,
        &["commit", "-m", "chore: add advisory scaffold"],
    );

    let adv_scaf_id = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "advisory-scaffold",
        "--no-worktree",
    ])));
    stdout(
        repo.arc(&repo.root)
            .args([
                "brief",
                &adv_scaf_id,
                "--scaffold",
                "adv",
                "--body-file",
                "-",
            ])
            .write_stdin("No siblings block needed in advisory mode.\n"),
    );
    repo.commit(&repo.root, "adv.txt", "ok\n", "feat: advisory work");
    stdout(repo.arc(&repo.root).args(["snapshot", &adv_scaf_id]));
    stdout(
        repo.arc(&repo.root)
            .args(["review", &adv_scaf_id, "--verdict", "approved"]),
    );
    let adv_scaf_check = json_stdout(repo.arc(&repo.root).args(["check", &adv_scaf_id, "--json"]));
    assert_eq!(adv_scaf_check["ready"], true);
    assert!(adv_scaf_check.get("siblings").is_none());

    // 4. Enforced (`bounded`) brief where all `changed` paths ARE touched plus an undeclared file: exit 0 + undeclared-scope advisory.
    git(&repo.root, &["switch", "master"]);
    let enforced_extra_id = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "enforced-undeclared",
        "--no-worktree",
    ])));
    let enforced_body = "\
## Ledger
Slice.

## Siblings
```siblings
changed declared.txt
```

## Scope
Update declared.txt.

## Out of scope
Bonus files.

## Acceptance
Check exits 0 with undeclared_scope advisory.
";
    stdout(
        repo.arc(&repo.root)
            .args([
                "brief",
                &enforced_extra_id,
                "--scaffold",
                "bounded",
                "--body-file",
                "-",
            ])
            .write_stdin(enforced_body),
    );
    fs::write(repo.root.join("declared.txt"), "ok\n").unwrap();
    fs::write(repo.root.join("bonus.txt"), "extra\n").unwrap();
    git(&repo.root, &["add", "declared.txt", "bonus.txt"]);
    git(
        &repo.root,
        &["commit", "-m", "feat: touch declared plus bonus"],
    );
    stdout(repo.arc(&repo.root).args(["snapshot", &enforced_extra_id]));
    stdout(
        repo.arc(&repo.root)
            .args(["review", &enforced_extra_id, "--verdict", "approved"]),
    );
    let enf_check = json_stdout(
        repo.arc(&repo.root)
            .args(["check", &enforced_extra_id, "--json"]),
    );
    assert_eq!(enf_check["ready"], true);
    assert_eq!(enf_check["exit_code"], 0);
    assert_eq!(enf_check["siblings"]["enforced"], true);
    assert_eq!(
        enf_check["siblings"]["missing_changed"],
        serde_json::json!([])
    );
    assert_eq!(
        enf_check["siblings"]["undeclared_scope"],
        serde_json::json!(["bonus.txt"])
    );
    assert!(enf_check["advisories"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a["code"] == "undeclared-scope"));
}

/// Claim: blocker precedence strictly obeys 12 (`acceptance-probes-not-green`) >
/// 22 (`siblings-unchanged`) > 23 (`items-unproved`) > 4 (`hold-active`), and
/// `status`, `check --explain`, `show`, and `integrate` surface missing siblings
/// and `touch_sibling:<path>` cleanly.
#[test]
fn siblings_blocker_precedence_12_22_23_4_and_rendering() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args([
        "progress",
        "start",
        "prec",
        "--title",
        "Precedence",
        "--proof",
        "required",
        "--item",
        "Proved item",
        "--item",
        "Unproved item",
    ]));
    let change_id = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "precedence-check",
        "--no-worktree",
        "--item",
        "prec:i1",
        "--item",
        "prec:i2",
    ])));
    let base_rev = repo.head(&repo.root);
    let body = "\
## Ledger
Precedence test.

## Siblings
```siblings
changed missing.txt
```

## Scope
Touch missing.txt and satisfy probe.

## Out of scope
Other files.

## Acceptance
Probe discriminates and sibling changes.
";
    stdout(
        repo.arc(&repo.root)
            .args([
                "brief",
                &change_id,
                "--scaffold",
                "bounded",
                "--body-file",
                "-",
                "--probe",
                "marker=test -f marker.txt",
                "--for",
                "prec:i1",
            ])
            .write_stdin(body),
    );
    // Baseline probe run at base before committing.
    repo.arc(&repo.root)
        .args([
            "verify",
            &change_id,
            "--probe",
            "marker",
            "--probe-phase",
            "baseline",
        ])
        .assert()
        .success();

    // Commit marker.txt (undeclared) without touching missing.txt.
    repo.commit(&repo.root, "marker.txt", "present\n", "feat: add marker");
    stdout(repo.arc(&repo.root).args(["snapshot", &change_id]));
    stdout(
        repo.arc(&repo.root)
            .args(["review", &change_id, "--verdict", "approved"]),
    );
    stdout(
        repo.arc(&repo.root)
            .args(["hold", &change_id, "--reason", "operator pause"]),
    );

    // 1. All four active: 12 > 22 > 23 > 4.
    let out12 = repo
        .arc(&repo.root)
        .args(["check", &change_id, "--json"])
        .assert()
        .code(12)
        .get_output()
        .stdout
        .clone();
    let j12: serde_json::Value = serde_json::from_slice(&out12).unwrap();
    let blockers12: Vec<&str> = j12["blockers"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|b| b["blocker"].as_str())
        .collect();
    assert_eq!(
        blockers12,
        vec![
            "acceptance-probes-not-green",
            "siblings-unchanged",
            "items-unproved",
            "hold-active",
        ]
    );

    // 2. Discharge probe `marker` at head -> 22 > 23 > 4.
    repo.arc(&repo.root)
        .args(["verify", &change_id, "--probe", "marker"])
        .assert()
        .success();
    let out22 = repo
        .arc(&repo.root)
        .args(["check", &change_id, "--json"])
        .assert()
        .code(22)
        .get_output()
        .stdout
        .clone();
    let j22: serde_json::Value = serde_json::from_slice(&out22).unwrap();
    let blockers22: Vec<&str> = j22["blockers"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|b| b["blocker"].as_str())
        .collect();
    assert_eq!(
        blockers22,
        vec!["siblings-unchanged", "items-unproved", "hold-active"]
    );
    assert_eq!(j22["siblings"]["enforced"], true);
    assert_eq!(
        j22["siblings"]["missing_changed"],
        serde_json::json!(["missing.txt"])
    );
    assert_eq!(
        j22["siblings"]["undeclared_scope"],
        serde_json::json!(["marker.txt"])
    );

    // Check status, show, check --explain, and integrate refusal while blocked on 22.
    let st22 = json_stdout(repo.arc(&repo.root).args(["status", &change_id]));
    assert_eq!(st22["siblings"]["enforced"], true);
    assert_eq!(
        st22["siblings"]["missing_changed"],
        serde_json::json!(["missing.txt"])
    );
    assert!(st22.get("review_options").is_none());

    let explain22 =
        stdout_any_status(
            repo.arc(&repo.root)
                .args(["check", &change_id, "--explain"]),
        );
    assert!(
        explain22.contains("declared changed siblings touched"),
        "{explain22}"
    );
    assert!(explain22.contains("missing.txt"), "{explain22}");
    assert!(
        explain22.contains("undeclared scope: marker.txt"),
        "{explain22}"
    );
    assert!(
        explain22.contains("Exit code: 22 (siblings-unchanged)"),
        "{explain22}"
    );
    assert!(explain22.contains("arc guide probes"), "{explain22}");

    let show_text = stdout(repo.arc(&repo.root).args(["show", &change_id]));
    assert!(show_text.contains("## Siblings (enforced)"), "{show_text}");
    assert!(show_text.contains("missing.txt"), "{show_text}");
    assert!(show_text.contains("marker.txt"), "{show_text}");

    let show_json = json_stdout(repo.arc(&repo.root).args(["show", &change_id, "--json"]));
    assert_eq!(
        show_json["siblings"]["missing_changed"],
        serde_json::json!(["missing.txt"])
    );

    let int_out = repo
        .arc(&repo.root)
        .args(["integrate", &change_id])
        .assert()
        .code(22)
        .get_output()
        .clone();
    let int_combined = format!(
        "{}{}",
        String::from_utf8_lossy(&int_out.stdout),
        String::from_utf8_lossy(&int_out.stderr)
    );
    assert!(int_combined.contains("missing.txt"), "{int_combined}");

    // Also confirm next_action is `touch_sibling:missing.txt` when hold is released while siblings block.
    let hold_id = st22["holds"][0]["hold_event_id"]
        .as_str()
        .unwrap()
        .to_string();
    stdout(
        repo.arc(&repo.root)
            .args(["hold", &change_id, "--release", &hold_id]),
    );
    let st_touch = json_stdout(repo.arc(&repo.root).args(["status", &change_id]));
    assert_eq!(st_touch["next_action"], "touch_sibling:missing.txt");
    // Re-add hold to verify 23 > 4 once missing.txt is touched.
    stdout(
        repo.arc(&repo.root)
            .args(["hold", &change_id, "--reason", "operator pause 2"]),
    );

    // 3. Touch missing.txt, snapshot, approve, re-verify probe at new head -> 23 > 4.
    repo.commit(
        &repo.root,
        "missing.txt",
        "touched\n",
        "feat: touch missing",
    );
    stdout(repo.arc(&repo.root).args(["snapshot", &change_id]));
    stdout(
        repo.arc(&repo.root)
            .args(["review", &change_id, "--verdict", "approved"]),
    );
    let _ = base_rev;
    repo.arc(&repo.root)
        .args(["verify", &change_id, "--probe", "marker"])
        .assert()
        .success();

    let out23 = repo
        .arc(&repo.root)
        .args(["check", &change_id, "--json"])
        .assert()
        .code(23)
        .get_output()
        .stdout
        .clone();
    let j23: serde_json::Value = serde_json::from_slice(&out23).unwrap();
    let blockers23: Vec<&str> = j23["blockers"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|b| b["blocker"].as_str())
        .collect();
    assert_eq!(blockers23, vec!["items-unproved", "hold-active"]);

    // 4. Opt out prec:i2 -> only exit 4 (`hold-active`) remains.
    stdout(
        repo.arc(&repo.root)
            .args(["progress", "proof", "prec", "none", "--item", "i2"]),
    );
    let out4 = repo
        .arc(&repo.root)
        .args(["check", &change_id, "--json"])
        .assert()
        .code(4)
        .get_output()
        .stdout
        .clone();
    let j4: serde_json::Value = serde_json::from_slice(&out4).unwrap();
    let blockers4: Vec<&str> = j4["blockers"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|b| b["blocker"].as_str())
        .collect();
    assert_eq!(blockers4, vec!["hold-active"]);
}

#[test]
fn siblings_enforced_hardening_diff_failure_raw_bytes_and_legacy_enforcing_briefs() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    // 1. Enforced brief with ONLY `unaffected` entries fails closed with exit 22
    // when git merge-base/diff for the patchset fails (no `changed` entries needed).
    let repo1 = Repo::new();
    let base_before = repo1.head(&repo1.root);
    // Create a detached commit to use as a vanished patchset base, then prune it so merge-base fails.
    git(&repo1.root, &["checkout", "--detach", "HEAD"]);
    repo1.commit(&repo1.root, "temp.txt", "temp\n", "temp base");
    let vanished_base = repo1.head(&repo1.root);
    git(&repo1.root, &["checkout", "master"]);
    assert_eq!(repo1.head(&repo1.root), base_before);

    let cid1 = opened_change_id(&stdout(repo1.arc(&repo1.root).args([
        "begin",
        "diff-fail",
        "--no-worktree",
    ])));
    let unaffected_only = "\
## Ledger
Item 1.

## Siblings
```siblings
unaffected README.md -- stable
```

## Scope
Work.

## Out of scope
None.

## Acceptance
Tests.
";
    stdout(
        repo1
            .arc(&repo1.root)
            .args(["brief", &cid1, "--scaffold", "bounded", "--body-file", "-"])
            .write_stdin(unaffected_only),
    );
    repo1.commit(&repo1.root, "work.txt", "ok\n", "feat: work");
    stdout(
        repo1
            .arc(&repo1.root)
            .args(["snapshot", &cid1, "--base", &vanished_base]),
    );
    stdout(
        repo1
            .arc(&repo1.root)
            .args(["review", &cid1, "--verdict", "approved"]),
    );
    // Prune the detached commit object so `git merge-base <vanished_base> <head>` fails.
    git(&repo1.root, &["reflog", "expire", "--expire=now", "--all"]);
    git(&repo1.root, &["gc", "--prune=now"]);
    let out1 = repo1
        .arc(&repo1.root)
        .args(["check", &cid1, "--json"])
        .assert()
        .code(22)
        .get_output()
        .stdout
        .clone();
    let j1: serde_json::Value = serde_json::from_slice(&out1).unwrap();
    assert_eq!(j1["siblings"]["enforced"], true);
    assert!(
        j1["siblings"]["error"]
            .as_str()
            .is_some_and(|e| e.contains("cannot resolve merge base")),
        "expected merge-base error, got: {j1}"
    );
    let st1 = json_stdout(repo1.arc(&repo1.root).args(["status", &cid1]));
    assert_eq!(st1["next_action"], "repair_siblings");

    // 2. Non-UTF-8 raw Git path (`file\xff`) must NOT satisfy UTF-8 `changed file\u{FFFD}`.
    let repo2 = Repo::new();
    let cid2 = opened_change_id(&stdout(repo2.arc(&repo2.root).args([
        "begin",
        "raw-bytes",
        "--no-worktree",
    ])));
    let replacement_brief = "\
## Ledger
Item 1.

## Siblings
```siblings
changed file\u{FFFD}
```

## Scope
Raw bytes test.

## Out of scope
None.

## Acceptance
Tests.
";
    stdout(
        repo2
            .arc(&repo2.root)
            .args(["brief", &cid2, "--scaffold", "bounded", "--body-file", "-"])
            .write_stdin(replacement_brief),
    );
    let non_utf8_name = OsStr::from_bytes(b"file\xff");
    fs::write(repo2.root.join(non_utf8_name), b"bytes\n").unwrap();
    git(&repo2.root, &["add", "--all"]);
    git(&repo2.root, &["commit", "-m", "feat: non-utf8 file"]);
    stdout(repo2.arc(&repo2.root).args(["snapshot", &cid2]));
    stdout(
        repo2
            .arc(&repo2.root)
            .args(["review", &cid2, "--verdict", "approved"]),
    );
    let out2 = repo2
        .arc(&repo2.root)
        .args(["check", &cid2, "--json"])
        .assert()
        .code(22)
        .get_output()
        .stdout
        .clone();
    let j2: serde_json::Value = serde_json::from_slice(&out2).unwrap();
    assert_eq!(
        j2["siblings"]["missing_changed"],
        serde_json::json!(["file\u{FFFD}"])
    );

    // 3. Pre-BP3 legacy enforcing brief (empty persisted `siblings`, `siblings_mode: "enforce"`)
    // is still evaluated from `brief.body`, and probe-only brief updates persist parsed entries.
    let repo3 = Repo::new();
    let cid3 = opened_change_id(&stdout(repo3.arc(&repo3.root).args([
        "begin",
        "legacy-enforce",
        "--no-worktree",
    ])));
    let legacy_brief = "\
## Ledger
Item 1.

## Siblings
```siblings
changed untouched.rs
```

## Scope
Legacy test.

## Out of scope
None.

## Acceptance
Tests.
";
    stdout(
        repo3
            .arc(&repo3.root)
            .args(["brief", &cid3, "--scaffold", "bounded", "--body-file", "-"])
            .write_stdin(legacy_brief),
    );
    // Strip `"siblings"` from the recorded brief_recorded event file to simulate a pre-BP3 brief.
    let events_dir = repo3
        .root
        .join(".git/arc/changes")
        .join(&cid3)
        .join("events");
    let mut stripped = false;
    for entry in fs::read_dir(&events_dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let mut event: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        if event.get("type").and_then(|t| t.as_str()) == Some("brief_recorded")
            || event
                .get("payload")
                .and_then(|p| p.get("kind"))
                .and_then(|k| k.as_str())
                == Some("brief_recorded")
            || event.get("siblings").is_some()
        {
            if let Some(obj) = event.as_object_mut() {
                if obj.remove("siblings").is_some() {
                    stripped = true;
                }
            }
            if let Some(payload) = event.get_mut("payload").and_then(|p| p.as_object_mut()) {
                if payload.remove("siblings").is_some() {
                    stripped = true;
                }
            }
            fs::write(&path, serde_json::to_vec_pretty(&event).unwrap()).unwrap();
        }
    }
    assert!(
        stripped,
        "expected to find and strip siblings field on brief_recorded event"
    );

    repo3.commit(&repo3.root, "other.rs", "other\n", "feat: other");
    stdout(repo3.arc(&repo3.root).args(["snapshot", &cid3]));
    stdout(
        repo3
            .arc(&repo3.root)
            .args(["review", &cid3, "--verdict", "approved"]),
    );
    let out3 = repo3
        .arc(&repo3.root)
        .args(["check", &cid3, "--json"])
        .assert()
        .code(22)
        .get_output()
        .stdout
        .clone();
    let j3: serde_json::Value = serde_json::from_slice(&out3).unwrap();
    assert_eq!(
        j3["siblings"]["missing_changed"],
        serde_json::json!(["untouched.rs"])
    );

    // Probe-only update on that legacy brief re-parses and persists `siblings`.
    let v2 = json_stdout(repo3.arc(&repo3.root).args([
        "brief",
        &cid3,
        "--cause-note",
        "add probe",
        "--probe",
        "smoke=true",
        "--json",
    ]));
    assert_eq!(
        v2["brief"]["siblings"],
        serde_json::json!([{"kind": "changed", "path": "untouched.rs"}])
    );
}

#[test]
fn verify_dry_run_previews_selection_reuse_and_target_movement_without_side_effects() {
    let repo = Repo::new();
    let gate_poison = repo.root.join("GATE_EXECUTED");
    let prep_poison = repo.root.join("PREP_EXECUTED");
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/gates.toml"),
        format!(
            concat!(
                "[gates.all_events]\n",
                "command = \"touch '{gp}' && true\"\n\n",
                "[gates.integ_only]\n",
                "events = [\"integration\"]\n",
                "command = \"touch '{gp}' && true\"\n\n",
                "[gates.pub_only]\n",
                "events = [\"publication\"]\n",
                "command = \"touch '{gp}' && true\"\n",
            ),
            gp = gate_poison.display(),
        ),
    )
    .unwrap();
    fs::write(
        repo.root.join(".arc/worktrees.toml"),
        format!(
            "[prepare]\ncommand = \"touch '{}'\"\n",
            prep_poison.display()
        ),
    )
    .unwrap();
    git(
        &repo.root,
        &["add", ".arc/gates.toml", ".arc/worktrees.toml"],
    );
    git(
        &repo.root,
        &["commit", "-m", "chore: declare gates and prep"],
    );

    let change_id = opened_change_id(&stdout(
        repo.arc(&repo.root).args(["begin", "dry-run-preview"]),
    ));
    let wt = repo.home.join(".worktrees/repo-dry-run-preview");
    // Preparation ran during `begin`; remove the prep marker so we prove `--dry-run` does not run it.
    let _ = fs::remove_file(&prep_poison);
    repo.commit(&wt, "feature.txt", "v1\n", "feat: add feature");
    stdout(repo.arc(&wt).args(["snapshot", &change_id]));

    let events_before = event_count(&repo, &change_id);
    let refs_before = git_out(&repo.root, &["for-each-ref", "refs/arc"]);

    // 1. Publication-only preview: selects `all_events` and `pub_only`, omits `integ_only`.
    let pub_json = json_stdout(repo.arc(&wt).args([
        "verify",
        &change_id,
        "--all",
        "--event",
        "publication",
        "--dry-run",
        "--json",
    ]));
    assert_eq!(pub_json["schema"], "arc-verify-preview/1");
    assert_eq!(pub_json["change_id"], change_id);
    assert_eq!(pub_json["profile"], "local");
    assert_eq!(pub_json["event"], "publication");
    assert_eq!(pub_json["selector"], "all");
    assert_eq!(pub_json["evaluated_tree_kind"], "branch-head");
    let pub_names: Vec<&str> = pub_json["gates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| g["name"].as_str().unwrap())
        .collect();
    assert_eq!(pub_names, vec!["all_events", "pub_only"]);
    assert_eq!(pub_json["gates"][0]["disposition"], "execute");
    assert_eq!(pub_json["gates"][1]["disposition"], "execute");

    // 2. Plain text preview.
    let text = stdout(
        repo.arc(&wt)
            .args(["verify", &change_id, "--all", "--dry-run"]),
    );
    assert!(text.contains("dry run: verify preview"), "{text}");
    assert!(text.contains("event: integration"), "{text}");
    assert!(text.contains("all_events: execute"), "{text}");
    assert!(text.contains("integ_only: execute"), "{text}");
    assert!(!text.contains("pub_only:"), "{text}");

    // Zero side effects: no gate ran, no preparation ran, no events appended, no refs written.
    assert!(!gate_poison.exists(), "dry-run must not execute gates");
    assert!(!prep_poison.exists(), "dry-run must not run preparation");
    assert_eq!(event_count(&repo, &change_id), events_before);
    assert_eq!(
        git_out(&repo.root, &["for-each-ref", "refs/arc"]),
        refs_before
    );

    // 3. Replace gate commands with clean no-op passes, run publication verify, then check reuse vs --rerun.
    fs::write(
        wt.join(".arc/gates.toml"),
        concat!(
            "[gates.all_events]\n",
            "command = \"true\"\n\n",
            "[gates.integ_only]\n",
            "events = [\"integration\"]\n",
            "command = \"true\"\n\n",
            "[gates.pub_only]\n",
            "events = [\"publication\"]\n",
            "command = \"true\"\n",
        ),
    )
    .unwrap();
    git(&wt, &["add", ".arc/gates.toml"]);
    git(&wt, &["commit", "-m", "chore: simplify gates"]);
    // Also update master so target declarations match.
    fs::write(
        repo.root.join(".arc/gates.toml"),
        concat!(
            "[gates.all_events]\n",
            "command = \"true\"\n\n",
            "[gates.integ_only]\n",
            "events = [\"integration\"]\n",
            "command = \"true\"\n\n",
            "[gates.pub_only]\n",
            "events = [\"publication\"]\n",
            "command = \"true\"\n",
        ),
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/gates.toml"]);
    git(
        &repo.root,
        &["commit", "-m", "chore: simplify gates on master"],
    );
    stdout(repo.arc(&wt).args(["snapshot", &change_id]));

    // Run publication gates once at head.
    repo.arc(&wt)
        .args(["verify", &change_id, "--all", "--event", "publication"])
        .assert()
        .success();
    let _ = fs::remove_file(&prep_poison);
    let after_pub_events = event_count(&repo, &change_id);

    // Dry-run now sees reuse for publication gates, and forced-rerun with --rerun!
    let reuse_preview = json_stdout(repo.arc(&wt).args([
        "verify",
        &change_id,
        "--all",
        "--event",
        "publication",
        "--dry-run",
        "--json",
    ]));
    assert_eq!(reuse_preview["gates"][0]["disposition"], "reuse");
    assert_eq!(reuse_preview["gates"][0]["reuse_kind"], "exact-tree");
    assert!(reuse_preview["gates"][0]["reused_event_id"].is_string());
    assert_eq!(reuse_preview["gates"][1]["disposition"], "reuse");

    let rerun_preview = json_stdout(repo.arc(&wt).args([
        "verify",
        &change_id,
        "--all",
        "--event",
        "publication",
        "--rerun",
        "--dry-run",
        "--json",
    ]));
    assert_eq!(rerun_preview["rerun"], true);
    assert_eq!(rerun_preview["gates"][0]["disposition"], "forced-rerun");
    assert!(rerun_preview["gates"][0]["reused_event_id"].is_string());
    assert_eq!(rerun_preview["gates"][1]["disposition"], "forced-rerun");
    assert!(!prep_poison.exists());
    assert_eq!(event_count(&repo, &change_id), after_pub_events);

    // 4. --against prospective merged tree and target movement.
    repo.arc(&wt)
        .args(["verify", &change_id, "--against", "master"])
        .assert()
        .success();
    let _ = fs::remove_file(&prep_poison);
    let after_against_events = event_count(&repo, &change_id);

    let against_reuse = json_stdout(repo.arc(&wt).args([
        "verify",
        &change_id,
        "--against",
        "master",
        "--dry-run",
        "--json",
    ]));
    assert_eq!(against_reuse["selector"], "against");
    assert_eq!(against_reuse["evaluated_tree_kind"], "merged-tree");
    assert!(against_reuse["evaluated_revision"].is_null());
    let tree_before_move = against_reuse["evaluated_tree"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(against_reuse["gates"][0]["disposition"], "reuse");
    assert_eq!(against_reuse["gates"][1]["disposition"], "reuse");

    // Advance master with a non-conflicting commit -> merged tree changes -> execute!
    repo.commit(
        &repo.root,
        "target_moved.txt",
        "moved\n",
        "feat: advance target",
    );
    let against_moved = json_stdout(repo.arc(&wt).args([
        "verify",
        &change_id,
        "--against",
        "master",
        "--dry-run",
        "--json",
    ]));
    let tree_after_move = against_moved["evaluated_tree"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(tree_before_move, tree_after_move);
    assert_eq!(against_moved["gates"][0]["disposition"], "execute");
    assert_eq!(against_moved["gates"][1]["disposition"], "execute");
    assert!(!prep_poison.exists());
    assert_eq!(event_count(&repo, &change_id), after_against_events);
}

#[test]
fn baseline_probe_pass_explains_non_discrimination_and_withdraw_command() {
    let repo = Repo::new();
    let change_id = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "probe-baseline-pass",
        "--no-worktree",
    ])));
    let base_rev = repo.head(&repo.root);
    stdout(repo.arc(&repo.root).args([
        "brief",
        &change_id,
        "--body",
        "Test baseline pass UX\n",
        "--base",
        &base_rev,
        "--probe",
        "lint=true",
    ]));
    repo.commit(&repo.root, "work.txt", "work\n", "feat: add work");
    stdout(repo.arc(&repo.root).args(["snapshot", &change_id]));

    let baseline = repo
        .arc(&repo.root)
        .args([
            "verify",
            &change_id,
            "--probe",
            "lint",
            "--probe-phase",
            "baseline",
        ])
        .output()
        .unwrap();
    assert!(!baseline.status.success());
    let baseline_stdout = String::from_utf8_lossy(&baseline.stdout);
    assert!(
        baseline_stdout.contains("baseline passed"),
        "{baseline_stdout}"
    );
    assert!(
        baseline_stdout.contains("cannot discriminate"),
        "{baseline_stdout}"
    );
    assert!(
        baseline_stdout.contains("arc verify --command"),
        "{baseline_stdout}"
    );
    assert!(
        baseline_stdout.contains(&format!(
            "arc brief {change_id} --withdraw-probe lint --cause-note <reason>"
        )),
        "{baseline_stdout}"
    );

    // Run final pass too and approve the patchset so the only blocker is the passing baseline probe.
    repo.arc(&repo.root)
        .args(["verify", &change_id, "--probe", "lint"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "--actor",
            "reviewer",
            "review",
            &change_id,
            "--verdict",
            "approved",
        ])
        .assert()
        .success();

    let check = repo
        .arc(&repo.root)
        .args(["check", &change_id])
        .output()
        .unwrap();
    assert_eq!(check.status.code(), Some(12));
    let check_text = String::from_utf8_lossy(&check.stdout);
    assert!(check_text.contains("baseline passed"), "{check_text}");
    assert!(check_text.contains("cannot discriminate"), "{check_text}");
    assert!(check_text.contains("arc verify --command"), "{check_text}");
    assert!(
        check_text.contains(&format!(
            "arc brief {change_id} --withdraw-probe lint --cause-note <reason>"
        )),
        "{check_text}"
    );

    let show = stdout(repo.arc(&repo.root).args(["show", &change_id]));
    assert!(show.contains("baseline passed"), "{show}");
    assert!(show.contains("arc verify --command"), "{show}");
    assert!(
        show.contains(&format!(
            "arc brief {change_id} --withdraw-probe lint --cause-note <reason>"
        )),
        "{show}"
    );
}

#[test]
fn baseline_probe_overlay_explicit_and_project_test_paths_discriminate() {
    let repo = Repo::new();
    std::fs::create_dir_all(repo.root.join("src")).unwrap();
    std::fs::create_dir_all(repo.root.join(".arc")).unwrap();
    repo.commit(&repo.root, "src/val.txt", "old\n", "chore: seed base value");
    repo.commit(
        &repo.root,
        ".arc/gates.toml",
        "[probes]\ntest_paths = [\"tests/**\"]\n",
        "chore: configure probe test_paths",
    );

    let change_id = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "probe-overlay-discriminate",
        "--no-worktree",
    ])));
    let base_rev = repo.head(&repo.root);

    stdout(repo.arc(&repo.root).args([
        "brief",
        &change_id,
        "--body",
        "Overlay new test files onto base\n",
        "--base",
        &base_rev,
        "--probe",
        "explicit=sh tests/explicit_test.sh",
        "--probe",
        "globbed=sh tests/glob_test.sh",
        "--probe-overlay",
        "explicit=tests/explicit_test.sh",
    ]));

    // Running an overlay probe when HEAD == base is refused.
    let at_base = repo
        .arc(&repo.root)
        .args([
            "verify",
            &change_id,
            "--probe",
            "explicit",
            "--probe-phase",
            "baseline",
        ])
        .output()
        .unwrap();
    assert!(!at_base.status.success());

    // Commit the fix plus two brand-new test files absent at base.
    std::fs::create_dir_all(repo.root.join("tests")).unwrap();
    repo.commit(&repo.root, "src/val.txt", "fixed\n", "fix: update value");
    repo.commit(
        &repo.root,
        "tests/explicit_test.sh",
        "#!/bin/sh\ngrep -qx fixed src/val.txt\n",
        "test: add explicit regression test",
    );
    repo.commit(
        &repo.root,
        "tests/glob_test.sh",
        "#!/bin/sh\ngrep -qx fixed src/val.txt\n",
        "test: add globbed regression test",
    );
    stdout(repo.arc(&repo.root).args(["snapshot", &change_id]));

    // `--waive-dirty` remains refused for scratch baseline runs.
    repo.arc(&repo.root)
        .args([
            "verify",
            &change_id,
            "--probe",
            "explicit",
            "--probe-phase",
            "baseline",
            "--waive-dirty",
            "should refuse",
        ])
        .assert()
        .failure();

    // Explicit overlay baseline fails genuinely at base and records overlaid_paths.
    let explicit_base = stdout(repo.arc(&repo.root).args([
        "verify",
        &change_id,
        "--probe",
        "explicit",
        "--probe-phase",
        "baseline",
    ]));
    assert!(
        explicit_base.contains("overlay: tests/explicit_test.sh"),
        "{explicit_base}"
    );
    assert!(
        explicit_base.contains("verification: Fail"),
        "{explicit_base}"
    );

    // Project `[probes] test_paths` automatically overlays changed tests/** files.
    let glob_base = stdout(repo.arc(&repo.root).args([
        "verify",
        &change_id,
        "--probe",
        "globbed",
        "--probe-phase",
        "baseline",
    ]));
    assert!(
        glob_base.contains("tests/glob_test.sh"),
        "expected globbed test overlay in stdout: {glob_base}"
    );
    assert!(glob_base.contains("verification: Fail"), "{glob_base}");

    // Scratch checkouts are cleanly removed after baseline runs.
    let worktrees = git_out(&repo.root, &["worktree", "list", "--porcelain"]);
    assert_eq!(
        worktrees.matches("\nworktree ").count() + usize::from(worktrees.starts_with("worktree ")),
        1,
        "scratch checkout leaked:\n{worktrees}"
    );

    // Final probes pass at head.
    stdout(
        repo.arc(&repo.root)
            .args(["verify", &change_id, "--probe", "explicit"]),
    );
    stdout(
        repo.arc(&repo.root)
            .args(["verify", &change_id, "--probe", "globbed"]),
    );

    // Status reports discriminating_at_head: true and records overlaid paths.
    let status = json_stdout(repo.arc(&repo.root).args(["status", &change_id, "--json"]));
    let probes = status["probes"].as_array().unwrap();
    let explicit = probes.iter().find(|p| p["name"] == "explicit").unwrap();
    assert_eq!(explicit["discriminating_at_head"], true);
    assert_eq!(explicit["baseline_result"], "fail");
    assert_eq!(
        explicit["overlay_paths"],
        serde_json::json!(["tests/explicit_test.sh"])
    );
    assert_eq!(
        explicit["baseline_overlaid_paths"],
        serde_json::json!(["tests/explicit_test.sh"])
    );
    assert!(explicit.get("baseline_inconclusive_reason").is_none());

    let globbed = probes.iter().find(|p| p["name"] == "globbed").unwrap();
    assert_eq!(globbed["discriminating_at_head"], true);
    assert_eq!(globbed["baseline_result"], "fail");
    assert!(
        globbed["baseline_overlaid_paths"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "tests/glob_test.sh"),
        "{globbed}"
    );

    // Show JSON records overlaid_paths on baseline verification and text show mentions overlay.
    let show_text = stdout(repo.arc(&repo.root).args(["show", &change_id]));
    assert!(
        show_text.contains("[overlay: tests/explicit_test.sh]"),
        "{show_text}"
    );
    let show_json = json_stdout(repo.arc(&repo.root).args(["show", &change_id, "--json"]));
    assert!(
        show_json["verifications"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| {
                v["probe"]["name"] == "explicit"
                    && v["probe"]["phase"] == "baseline"
                    && v["probe"]["overlaid_paths"] == serde_json::json!(["tests/explicit_test.sh"])
            }),
        "{show_json}"
    );

    // Missing explicit overlay path at HEAD refuses cleanly without leaking a scratch checkout.
    stdout(repo.arc(&repo.root).args([
        "brief",
        &change_id,
        "--probe",
        "missing=true",
        "--probe-overlay",
        "missing=tests/nonexistent.sh",
        "--cause-note",
        "test missing overlay refusal",
    ]));
    let missing_out = repo
        .arc(&repo.root)
        .args([
            "verify",
            &change_id,
            "--probe",
            "missing",
            "--probe-phase",
            "baseline",
        ])
        .output()
        .unwrap();
    assert!(!missing_out.status.success());
    let missing_err = String::from_utf8_lossy(&missing_out.stderr);
    assert!(
        missing_err.contains("tests/nonexistent.sh"),
        "expected missing path name in error: {missing_err}"
    );
}

#[test]
fn baseline_probe_zero_tests_recorded_inconclusive_and_blocks_check() {
    let repo = Repo::new();
    let change_id = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "probe-zero-tests",
        "--no-worktree",
    ])));
    let base_rev = repo.head(&repo.root);
    stdout(repo.arc(&repo.root).args([
        "brief",
        &change_id,
        "--body",
        "Detect zero-test baseline\n",
        "--base",
        &base_rev,
        "--probe",
        "unit=sh -c 'if [ -f fixed.txt ]; then echo \"running 1 test\"; echo \"test works ... ok\"; echo \"test result: ok. 1 passed; 0 failed;\"; exit 0; else echo \"running 0 tests\"; echo \"test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 4 filtered out\"; exit 1; fi'",
    ]));
    repo.commit(&repo.root, "fixed.txt", "ok\n", "fix: add fixed marker");
    stdout(repo.arc(&repo.root).args(["snapshot", &change_id]));

    let baseline = repo
        .arc(&repo.root)
        .args([
            "verify",
            &change_id,
            "--probe",
            "unit",
            "--probe-phase",
            "baseline",
        ])
        .output()
        .unwrap();
    assert!(!baseline.status.success());
    let base_stdout = String::from_utf8_lossy(&baseline.stdout);
    assert!(
        base_stdout.contains("Inconclusive (zero-tests)"),
        "{base_stdout}"
    );
    assert!(base_stdout.contains("--probe-overlay"), "{base_stdout}");

    stdout(repo.arc(&repo.root).args([
        "progress", "start", "empty", "--title", "Empty", "--item", "Run",
    ]));
    stdout(
        repo.arc(&repo.root)
            .args(["progress", "link", "empty", "i1", &change_id]),
    );
    let doc =
        json_stdout(
            repo.arc(&repo.root)
                .args(["progress", "empty", "--settlement", "--json"]),
        );
    let observation = &doc["changes"][0]["observations"][0];
    assert_eq!(observation["cases"]["started"], 0);
    assert_eq!(observation["command_started"], true);
    assert_eq!(observation["result"], "not-admitted");
    assert_eq!(observation["probe"]["inconclusive_reason"], "zero-tests");

    // Pass at head and approve review so only the inconclusive baseline blocks check.
    stdout(
        repo.arc(&repo.root)
            .args(["verify", &change_id, "--probe", "unit"]),
    );
    stdout(repo.arc(&repo.root).args([
        "--actor",
        "reviewer",
        "review",
        &change_id,
        "--verdict",
        "approved",
    ]));

    let status = json_stdout(repo.arc(&repo.root).args(["status", &change_id, "--json"]));
    let probe = &status["probes"][0];
    assert_eq!(probe["baseline_result"], "inconclusive");
    assert_eq!(probe["baseline_inconclusive_reason"], "zero-tests");
    assert_eq!(probe["discriminating_at_head"], false);

    // Ledger stores fail-closed result (`not-admitted`) alongside `inconclusive_reason`.
    let show_json = json_stdout(repo.arc(&repo.root).args(["show", &change_id, "--json"]));
    let base_ev = show_json["verifications"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["probe"]["phase"] == "baseline")
        .unwrap();
    assert_eq!(base_ev["result"], "not-admitted");
    assert_eq!(base_ev["probe"]["inconclusive_reason"], "zero-tests");

    let check = repo
        .arc(&repo.root)
        .args(["check", &change_id])
        .output()
        .unwrap();
    assert_eq!(check.status.code(), Some(12));
    let check_stdout = String::from_utf8_lossy(&check.stdout);
    assert!(
        check_stdout.contains("inconclusive (zero-tests)"),
        "{check_stdout}"
    );
    assert!(check_stdout.contains("--probe-overlay"), "{check_stdout}");

    let show_text = stdout(repo.arc(&repo.root).args(["show", &change_id]));
    assert!(
        show_text.contains("inconclusive (zero-tests)"),
        "{show_text}"
    );
    assert!(show_text.contains("--probe-overlay"), "{show_text}");
}

#[test]
fn baseline_probe_overlaid_compile_error_recorded_inconclusive_not_discrimination() {
    let repo = Repo::new();
    let change_id = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "probe-base-compile-error",
        "--no-worktree",
    ])));
    let base_rev = repo.head(&repo.root);
    stdout(repo.arc(&repo.root).args([
        "brief",
        &change_id,
        "--body",
        "Detect base compile error under overlay\n",
        "--base",
        &base_rev,
        "--probe",
        "api=sh tests/api_test.sh",
        "--probe-overlay",
        "tests/api_test.sh",
    ]));
    std::fs::create_dir_all(repo.root.join("src")).unwrap();
    std::fs::create_dir_all(repo.root.join("tests")).unwrap();
    repo.commit(
        &repo.root,
        "src/new_api.txt",
        "present\n",
        "feat: add new api",
    );
    repo.commit(
        &repo.root,
        "tests/api_test.sh",
        "#!/bin/sh\nif [ -f src/new_api.txt ]; then\n  echo 'running 1 test'\n  echo 'test api_works ... ok'\n  echo 'test result: ok. 1 passed; 0 failed;'\n  exit 0\nelse\n  echo 'error[E0425]: cannot find function `new_api` in this scope' >&2\n  echo 'error: could not compile `demo` (test \"api_test\")' >&2\n  exit 101\nfi\n",
        "test: add api test referencing new api",
    );
    stdout(repo.arc(&repo.root).args(["snapshot", &change_id]));

    let baseline = repo
        .arc(&repo.root)
        .args([
            "verify",
            &change_id,
            "--probe",
            "api",
            "--probe-phase",
            "baseline",
        ])
        .output()
        .unwrap();
    assert!(!baseline.status.success());
    let base_stdout = String::from_utf8_lossy(&baseline.stdout);
    assert!(
        base_stdout.contains("overlay: tests/api_test.sh"),
        "{base_stdout}"
    );
    assert!(
        base_stdout.contains("Inconclusive (base-compile-error)"),
        "{base_stdout}"
    );
    assert!(base_stdout.contains("behavioral probe"), "{base_stdout}");

    // Final passes at head; approve review so check isolates the inconclusive baseline.
    stdout(
        repo.arc(&repo.root)
            .args(["verify", &change_id, "--probe", "api"]),
    );
    stdout(repo.arc(&repo.root).args([
        "--actor",
        "reviewer",
        "review",
        &change_id,
        "--verdict",
        "approved",
    ]));

    let status = json_stdout(repo.arc(&repo.root).args(["status", &change_id, "--json"]));
    let probe = &status["probes"][0];
    assert_eq!(probe["baseline_result"], "inconclusive");
    assert_eq!(probe["baseline_inconclusive_reason"], "base-compile-error");
    assert_eq!(
        probe["baseline_overlaid_paths"],
        serde_json::json!(["tests/api_test.sh"])
    );
    assert_eq!(probe["discriminating_at_head"], false);

    let check = repo
        .arc(&repo.root)
        .args(["check", &change_id])
        .output()
        .unwrap();
    assert_eq!(check.status.code(), Some(12));
    let check_stdout = String::from_utf8_lossy(&check.stdout);
    assert!(
        check_stdout.contains("inconclusive (base-compile-error)"),
        "{check_stdout}"
    );
    assert!(check_stdout.contains("behavioral probe"), "{check_stdout}");

    let show_text = stdout(repo.arc(&repo.root).args(["show", &change_id]));
    assert!(
        show_text.contains("inconclusive (base-compile-error)"),
        "{show_text}"
    );
    assert!(
        show_text.contains("[overlay: tests/api_test.sh]"),
        "{show_text}"
    );
}

/// Git waits for the hook to return. Its first preparation therefore fences
/// the nested writer between the gate completing and its evidence append.
fn verification_hook(repo: &Repo, change: &str, action: &str) {
    use std::os::unix::fs::PermissionsExt;
    let hook = repo.root.join(".git/hooks/reference-transaction");
    fs::write(
        &hook,
        format!(
            r#"#!/bin/bash
set -eu
[[ "$1" = prepared ]] || exit 0
while read -r old new ref; do
    [[ "$ref" = refs/arc/tree/{change}/* ]] || continue
    for lock in repository-events {change}; do
        if ! flock -n '.git/arc/locks/'"$lock".lock true; then
            echo "$ref $lock" >> "$HOME/held"
            exit 1
        fi
    done
    echo "$ref" >> "$HOME/observed"
    if mkdir "$HOME/entered" 2>/dev/null; then
        arc='{binary}'
        change='{change}'
        {action}
        touch "$HOME/finished"
    fi
done
"#,
            binary = arc_binary()
        ),
    )
    .unwrap();
    fs::set_permissions(hook, fs::Permissions::from_mode(0o755)).unwrap();
}

fn pin_fixture() -> (Repo, String) {
    let repo = Repo::new();
    commit_two_gates(&repo, "true", "true");
    let change = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "pinning",
        "--no-worktree",
    ])));
    repo.commit(&repo.root, "feature", "one", "feat: original");
    stdout(repo.arc(&repo.root).args(["snapshot", &change]));
    (repo, change)
}

/// Claim: every verification ref hook runs outside both ledger locks and a
/// new snapshot during preparation cannot acquire the older gate result.
#[test]
fn verification_pins_let_a_writer_supersede_the_snapshot() {
    let (repo, change) = pin_fixture();
    let tested = repo.head(&repo.root);
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "other", "--target", "master"]),
    );
    verification_hook(
        &repo,
        &change,
        r#"
        "$arc" hold other --reason concurrent
        echo two > feature
        git commit -am 'feat: successor'
        "$arc" snapshot "$change" --solo
    "#,
    );
    repo.arc(&repo.root)
        .args(["verify", &change, "--gate", "alpha"])
        .assert()
        .success();
    assert!(!repo.home.join("held").exists());
    assert!(repo.home.join("finished").exists());
    assert!(
        fs::read_to_string(repo.home.join("observed"))
            .unwrap()
            .lines()
            .count()
            >= 4
    );
    let other = json_stdout(repo.arc(&repo.root).args(["show", "other", "--json"]));
    assert_eq!(other["holds"].as_object().unwrap().len(), 1);
    let events = raw_events(&repo, &change);
    let result = events.last().unwrap();
    assert_eq!(result["event_type"], "verification-recorded");
    assert_eq!(result["revision"], tested);
    assert_eq!(
        result["tested_tree"],
        git_out(&repo.root, &["rev-parse", &format!("{tested}^{{tree}}")])
    );
    let status = json_stdout(repo.arc(&repo.root).args(["status", &change, "--json"]));
    assert_eq!(status["latest_patchset"]["head"], repo.head(&repo.root));
    assert_eq!(status["gates"][0]["green_at_head"], false);
}

/// Claim: closure cancels a verification preparing the same objects as a
/// successful sibling. Only the sibling's pins and terminal event survive.
#[test]
fn verification_pin_rollback_preserves_a_competing_record() {
    let (repo, change) = pin_fixture();
    verification_hook(
        &repo,
        &change,
        r#"
        "$arc" verify "$change" --gate beta
        "$arc" close "$change" --abandoned
    "#,
    );
    repo.arc(&repo.root)
        .args(["verify", &change, "--gate", "alpha"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("not recorded: gate alpha: Pass"))
        .stderr(predicates::str::contains("abandoned"));
    assert!(!repo.home.join("held").exists());
    assert!(repo.home.join("finished").exists());
    let events = raw_events(&repo, &change);
    let results = events
        .iter()
        .filter(|e| e["event_type"] == "verification-recorded")
        .collect::<Vec<_>>();
    assert_eq!(results.len(), 1);
    let event = results[0];
    assert_eq!(event["gate"], "beta");
    let pins = stdout_lines(&repo.root, "refs/arc/tree/");
    assert_eq!(pins.len(), 2, "{pins:?}");
    for (name, field) in [
        (
            event["event_id"].as_str().unwrap().to_string(),
            "tested_tree",
        ),
        (
            format!("target-{}", event["target_revision"].as_str().unwrap()),
            "target_revision",
        ),
    ] {
        assert_eq!(
            git_out(
                &repo.root,
                &["rev-parse", &format!("refs/arc/tree/{change}/{name}")]
            ),
            event[field]
        );
    }
}

/// Claim: a hook refusing both final names cannot strand published
/// evidence. Its dirty tree and rewound destination survive collection.
#[test]
fn verification_pin_transfer_failure_retains_published_objects() {
    use std::os::unix::fs::PermissionsExt;
    let (repo, change) = pin_fixture();
    let target = git_out(
        &repo.root,
        &[
            "commit-tree",
            "master^{tree}",
            "-p",
            "master",
            "-m",
            "test: destination",
        ],
    );
    git(&repo.root, &["update-ref", "refs/heads/master", &target]);
    fs::write(repo.root.join("dirty"), "untracked").unwrap();
    let hook = repo.root.join(".git/hooks/reference-transaction");
    fs::write(
        &hook,
        r#"#!/bin/bash
[[ "$1" = prepared ]] || exit 0
while read -r old new ref; do
    [[ $ref != refs/arc/tree/* || $ref = */prepare-* ]] || exit 1
done
"#,
    )
    .unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    repo.arc(&repo.root)
        .args(["verify", &change, "--gate", "alpha"])
        .assert()
        .success()
        .stderr(predicates::str::contains("could not transfer preparation pin").count(2));
    let events = raw_events(&repo, &change);
    let evidence = events.last().unwrap();
    assert_eq!(evidence["target_revision"], target);
    let tested = evidence["tested_tree"].as_str().unwrap();
    git(&repo.root, &["update-ref", "refs/heads/master", "HEAD^"]);
    git(&repo.root, &["reflog", "expire", "--expire=now", "--all"]);
    git(&repo.root, &["gc", "--prune=now", "--quiet"]);
    assert_eq!(git_out(&repo.root, &["cat-file", "-t", tested]), "tree");
    assert_eq!(git_out(&repo.root, &["cat-file", "-t", &target]), "commit");
    assert_eq!(stdout_lines(&repo.root, "refs/arc/tree/").len(), 2);
}

/// Claim: an advisory-mode 12s pass against a 10s target warns immediately,
/// lands with persisted `gate_budget_authorizations`, stamps store format 17,
/// and opens one active performance item; every refused route (failing 8s
/// check, actual timeout, stale tree, missing witness, newer failure after a
/// slow pass, and `hard` mode even with a valid busy-host proof) refuses
/// integration and leaves the destination branch head unchanged (D1, D2, D4, D5, D7).
#[test]
fn advisory_overrun_end_to_end_and_refused_routes_leave_destination_unchanged() {
    // 1. 12s pass against 10s advisory target -> warns immediately, lands, opens 1 active item.
    let repo = Repo::new();
    repo.redeclare_gates(
        "[gates.unit]\ncommand = 'true'\nbudget = '10s'\nbudget_mode = 'advisory'\n",
    );
    let (id, wt, _) = change_with_patchset(&repo, "adv-12s");
    let verify_out = repo
        .arc(&wt)
        .env("ARC_TEST_COMMAND_RUN_MS", "12000")
        .args(["verify", "--all"])
        .output()
        .unwrap();
    assert!(
        verify_out.status.success(),
        "advisory overrun verify must exit 0: {}{}",
        String::from_utf8_lossy(&verify_out.stdout),
        String::from_utf8_lossy(&verify_out.stderr)
    );
    let verify_err = String::from_utf8_lossy(&verify_out.stderr);
    assert!(
        verify_err.contains(
            "warning: gate unit: accepted over advisory budget, ran 12s of 10s (excess 2s)"
        ),
        "expected immediate slow-pass warning, got: {verify_err}"
    );
    let status = json_stdout(repo.arc(&wt).args(["status", &id]));
    assert_eq!(status["gates"][0]["green_at_head"], true, "{status}");
    assert_eq!(
        status["gates"][0]["budget"]["verdict"], "advisory-overrun",
        "{status}"
    );
    assert!(
        status["advisories"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["code"] == "gate-advisory-overrun"),
        "expected gate-advisory-overrun advisory: {status}"
    );
    // Before landing, late run alone opens ZERO performance items (D5).
    let before_gates = json_stdout(repo.arc(&repo.root).args(["gates", "--json"]));
    assert!(
        before_gates["overruns"]["performance_items"]
            .as_array()
            .is_none_or(|a| a.is_empty()),
        "unlanded slow run must not open performance item: {before_gates}"
    );
    repo.arc(&wt)
        .args(["review", "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["integrate", &id])
        .assert()
        .success();
    let cfg: serde_json::Value =
        serde_json::from_slice(&fs::read(repo.root.join(".git/arc/config.json")).unwrap()).unwrap();
    assert_eq!(cfg["schema_version"], 17, "expected store format 17: {cfg}");
    let integrated_events: Vec<serde_json::Value> = stdout(repo.arc(&repo.root).args([
        "events",
        "--change",
        &id,
        "--type",
        "change-integrated",
    ]))
    .lines()
    .map(|line| serde_json::from_str(line).unwrap())
    .collect();
    assert_eq!(integrated_events.len(), 1);
    let gba = &integrated_events[0]["authorization"]["gate_budget_authorizations"]["unit"];
    assert_eq!(gba["budget_mode"], "advisory", "{gba}");
    assert_eq!(gba["effective_mode"], "advisory", "{gba}");
    assert_eq!(gba["surface"], "integration", "{gba}");
    assert_eq!(gba["budget_acceptance_basis"], "advisory-overrun", "{gba}");
    assert_eq!(gba["effective_budget_ms"], 10000, "{gba}");
    assert_eq!(gba["run_ms"], 12000, "{gba}");
    assert_eq!(gba["excess_ms"], 2000, "{gba}");
    let after_gates = json_stdout(repo.arc(&repo.root).args(["gates", "--json"]));
    let items = after_gates["overruns"]["performance_items"]
        .as_array()
        .unwrap();
    assert_eq!(items.len(), 1, "{after_gates}");
    assert_eq!(items[0]["state"], "active");
    assert_eq!(items[0]["priority"], false);
    assert_eq!(items[0]["lifetime_advisory_overrun_trees"], 1);

    // 2. Failing 8s check under 10s advisory target -> refused, destination unchanged.
    let before = repo.head(&repo.root);
    repo.redeclare_gates(
        "[gates.unit]\ncommand = 'false'\nbudget = '10s'\nbudget_mode = 'advisory'\n",
    );
    let before_fail = repo.head(&repo.root);
    let (id_fail, wt_fail, _) = change_with_patchset(&repo, "fail-8s");
    repo.arc(&wt_fail)
        .env("ARC_TEST_COMMAND_RUN_MS", "8000")
        .args(["verify", "--all"])
        .assert()
        .code(1);
    repo.arc(&wt_fail)
        .args(["review", "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["integrate", &id_fail])
        .assert()
        .code(5);
    assert_eq!(repo.head(&repo.root), before_fail);
    assert_ne!(before_fail, before);

    // 3. Actual execution timeout under advisory target -> refused, destination unchanged.
    repo.redeclare_gates(
        "[gates.unit]\ncommand = 'sleep 5'\ntimeout = '1s'\nbudget = '10s'\nbudget_mode = 'advisory'\n",
    );
    let before_to = repo.head(&repo.root);
    let (id_to, wt_to, _) = change_with_patchset(&repo, "timeout-adv");
    repo.arc(&wt_to).args(["verify", "--all"]).assert().code(1);
    repo.arc(&wt_to)
        .args(["review", "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["integrate", &id_to])
        .assert()
        .code(5);
    assert_eq!(repo.head(&repo.root), before_to);

    // 4. Stale tree under advisory target -> refused, destination unchanged.
    repo.redeclare_gates(
        "[gates.unit]\ncommand = 'true'\nbudget = '10s'\nbudget_mode = 'advisory'\n",
    );
    let before_stale = repo.head(&repo.root);
    let (id_stale, wt_stale, _) = change_with_patchset(&repo, "stale-adv");
    repo.arc(&wt_stale)
        .env("ARC_TEST_COMMAND_RUN_MS", "12000")
        .args(["verify", "--all"])
        .assert()
        .success();
    // Advance branch head to a new tree without re-verifying!
    repo.commit(&wt_stale, "stale.txt", "moved tree", "test: move tree");
    repo.arc(&wt_stale)
        .args(["snapshot", &id_stale])
        .assert()
        .success();
    repo.arc(&wt_stale)
        .args(["review", "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["integrate", &id_stale])
        .assert()
        .code(5);
    assert_eq!(repo.head(&repo.root), before_stale);

    // 5. Missing required witness under advisory target -> refused, destination unchanged.
    repo.commit(
        &repo.root,
        ".arc/invariants.tsv",
        "invariant\ttarget\ttest\tclaim\tboundary\nI1\tunit\talpha\tclaim\tbound\n",
        "test: add invariants manifest",
    );
    repo.redeclare_gates(
        "[gates.unit]\ncommand = 'test -n \"$ARC_WITNESSES\" && grep -q \"$ARC_WITNESSES\" .arc/invariants.tsv'\nbudget = '10s'\nbudget_mode = 'advisory'\ninvariants = '.arc/invariants.tsv'\n",
    );
    let before_wit = repo.head(&repo.root);
    let (id_wit, wt_wit, _) = change_with_patchset(&repo, "missing-witness");
    repo.arc(&wt_wit)
        .env("ARC_TEST_COMMAND_RUN_MS", "12000")
        .args(["verify", "--all"])
        .assert()
        .code(1);
    repo.arc(&wt_wit)
        .args(["review", "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["integrate", &id_wit])
        .assert()
        .code(5);
    assert_eq!(repo.head(&repo.root), before_wit);

    // 6. Newer failure is NEVER hidden by an earlier slow pass -> refused, destination unchanged.
    let flag = repo.home.join("fail-now");
    repo.redeclare_gates(&format!(
        "[gates.unit]\ncommand = 'test ! -e \"{}\"' \nbudget = '10s'\nbudget_mode = 'advisory'\n",
        flag.display()
    ));
    let before_newer = repo.head(&repo.root);
    let (id_newer, wt_newer, _) = change_with_patchset(&repo, "newer-failure");
    repo.arc(&wt_newer)
        .env("ARC_TEST_COMMAND_RUN_MS", "12000")
        .args(["verify", "--all"])
        .assert()
        .success();
    fs::write(&flag, "fail").unwrap();
    repo.arc(&wt_newer)
        .env("ARC_TEST_COMMAND_RUN_MS", "8000")
        .args(["verify", "--all", "--rerun"])
        .assert()
        .code(1);
    repo.arc(&wt_newer)
        .args(["review", "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["integrate", &id_newer])
        .assert()
        .code(5);
    assert_eq!(repo.head(&repo.root), before_newer);

    // 7. `hard` mode refused EVEN on a busy host with valid work proof -> destination unchanged.
    let hard_repo = Repo::new();
    hard_repo.redeclare_gates(
        "[gates.unit]\ncommand = 'true'\nbudget = '1000ms'\nbudget_mode = 'hard'\n",
    );
    // Seed a valid in-budget work reference first on a clean change.
    let (ref_id, ref_wt, _) = change_with_patchset(&hard_repo, "hard-ref");
    hard_repo
        .arc(&ref_wt)
        .env("ARC_TEST_COMMAND_RUN_MS", "800")
        .env(
            "ARC_TEST_GATE_WORK",
            crate::gate_work::readings(Some(1000), 100),
        )
        .args(["verify", "--all"])
        .assert()
        .success();
    hard_repo
        .arc(&ref_wt)
        .args(["review", "--verdict", "approved"])
        .assert()
        .success();
    hard_repo
        .arc(&hard_repo.root)
        .args(["integrate", &ref_id])
        .assert()
        .success();
    let before_hard = hard_repo.head(&hard_repo.root);
    let (hard_id, hard_wt, _) = change_with_patchset(&hard_repo, "hard-busy");
    let hard_out = hard_repo
        .arc(&hard_wt)
        .env("ARC_TEST_COMMAND_RUN_MS", "1200")
        .env(
            "ARC_TEST_GATE_WORK",
            crate::gate_work::readings(Some(1000), 5000),
        )
        .args(["verify", "--all"])
        .output()
        .unwrap();
    assert_eq!(hard_out.status.code(), Some(1));
    let hard_text = format!(
        "{}{}",
        String::from_utf8_lossy(&hard_out.stdout),
        String::from_utf8_lossy(&hard_out.stderr)
    );
    assert!(
        hard_text.contains("budget mode hard"),
        "expected hard-mode refusal message: {hard_text}"
    );
    hard_repo
        .arc(&hard_wt)
        .args(["review", "--verdict", "approved"])
        .assert()
        .success();
    hard_repo
        .arc(&hard_repo.root)
        .args(["integrate", &hard_id])
        .assert()
        .code(5);
    assert_eq!(hard_repo.head(&hard_repo.root), before_hard);
}

/// Claim: verification on a bare dotfiles repository with an external fake home
/// work tree and on its linked/parallel checkouts never traverses or stores
/// unrelated untracked sentinels, preserves the real index and unrelated
/// staged/unstaged edits, isolates linked worktree administrative GIT_DIR from
/// the common bare GIT_DIR, and explicitly distinguishes executed from attested
/// verification proof.
#[test]
fn bare_dotfiles_worktree_verification_bounds_snapshots_and_distinguishes_proof() {
    let fx = BareDotfilesFixture::new();

    // 1. Opening an in-place change on the bare home work tree succeeds and
    // exposes supported bare-repository integration routes before work begins.
    let opened = stdout(
        fx.arc_bare()
            .args(["begin", "codex-colour", "--no-worktree"]),
    );
    assert!(
        opened.contains("integration-route: bare repository")
            && opened.contains("arc integrate")
            && opened.contains("arc close")
            && opened.contains("--assert-integrated"),
        "begin must surface bare-repository integration routes:\n{opened}"
    );
    let change_id = opened_change_id(&opened);

    fs::write(
        fx.fake_home.join(".config/codex/config.toml"),
        "theme = \"light\"\n",
    )
    .unwrap();
    fx.git_bare(&["add", ".config/codex/config.toml"]);
    fx.git_bare(&["commit", "-qm", "feat: switch codex theme"]);
    stdout(fx.arc_bare().args(["snapshot", &change_id]));

    // Stage an unrelated edit and a new file, plus an unrelated unstaged edit
    // in fake home while both readable and 0o000 untracked sentinels sit beside them.
    fs::write(fx.fake_home.join(".bashrc"), "export A=staged\n").unwrap();
    fx.git_bare(&["add", ".bashrc"]);
    fs::write(fx.fake_home.join(".bashrc"), "export A=unstaged\n").unwrap();
    fs::write(fx.fake_home.join(".profile"), "export P=staged\n").unwrap();
    fx.git_bare(&["add", ".profile"]);

    let index_before = fs::read(fx.bare.join("index")).unwrap();
    let executed_out = stdout(fx.arc_bare().args([
        "verify",
        &change_id,
        "--command",
        "test -f .config/codex/config.toml",
    ]));
    assert!(
        executed_out.contains("verification: Pass (executed)"),
        "executed verification must be explicitly labeled:\n{executed_out}"
    );
    assert_eq!(
        index_before,
        fs::read(fx.bare.join("index")).unwrap(),
        "real bare index must be preserved byte-for-byte"
    );
    assert_eq!(
        fx.git_bare(&["show", ":.bashrc"]),
        "export A=staged",
        "unrelated staged edit must stay intact"
    );
    assert_eq!(
        fx.git_bare(&["show", ":.profile"]),
        "export P=staged",
        "unrelated staged addition must stay intact"
    );
    assert_eq!(
        fs::read_to_string(fx.fake_home.join(".bashrc")).unwrap(),
        "export A=unstaged\n",
        "unrelated unstaged edit must stay intact"
    );
    assert!(
        !fx.has_object(&fx.sentinel_oid),
        "untracked sentinel in fake home must never be stored in ODB"
    );

    // 2. Attested verification records explicit attested provenance distinct
    // from executed verification in both text and JSON.
    let head = fx.git_bare(&["rev-parse", "HEAD"]);
    let attested_out = stdout(fx.arc_bare().args([
        "verify",
        &change_id,
        "--command",
        "test -f .config/codex/config.toml",
        "--attest",
        "--result",
        "pass",
        "--tested-revision",
        &head,
        "--execution-host",
        "workstation",
        "--runner",
        "manual-probe",
    ]));
    assert!(
        attested_out.contains("verification: Pass (attested)"),
        "attested verification must be explicitly labeled:\n{attested_out}"
    );
    let shown_text = stdout(fx.arc_bare().args(["show", &change_id]));
    assert!(
        shown_text.contains("→ Pass (executed)") && shown_text.contains("→ Pass (attested)"),
        "arc show must distinguish executed from attested proof:\n{shown_text}"
    );
    let shown = json_stdout(fx.arc_bare().args(["show", &change_id, "--json"]));
    let verifications = shown["verifications"].as_array().unwrap();
    assert_eq!(verifications.len(), 2, "{shown}");
    assert_eq!(verifications[0]["attested"], false);
    assert!(verifications[0]["tested_tree"].is_string());
    assert_eq!(verifications[0]["worktree_dirty"], true);
    assert_eq!(verifications[0]["worktree_dirty_tracked"], true);
    assert_eq!(verifications[0]["worktree_dirty_untracked"], false);
    assert!(verifications[0]["duration_ms"].is_u64());
    assert_eq!(verifications[1]["attested"], true);
    assert!(verifications[1]["tested_tree"].is_null());
    assert!(verifications[1]["worktree_dirty"].is_null());
    assert!(verifications[1]["duration_ms"].is_null());
    assert_eq!(verifications[1]["runner"], "manual-probe");

    // Raw ledger events carry exit_code=0 for executed vs null for attested.
    let events_out = stdout(fx.arc_bare().args([
        "events",
        "--change",
        &change_id,
        "--type",
        "verification-recorded",
    ]));
    let verify_events: Vec<serde_json::Value> = events_out
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(verify_events.len(), 2, "{verify_events:?}");
    assert!(!verify_events[0]["attested"].as_bool().unwrap_or(false));
    assert_eq!(verify_events[0]["exit_code"], 0);
    assert_eq!(verify_events[1]["attested"], true);
    assert!(verify_events[1]["exit_code"].is_null());

    // 3. Linked worktree created inside fake-home uses its own administrative
    // GIT_DIR and index, and parallel verification exercises worktree_tree_at_fd
    // without importing untracked sentinels into the ODB.
    fx.git_bare(&["reset", "--hard", "HEAD"]);
    let _ = fs::remove_file(fx.fake_home.join(".profile"));
    fx.git_bare(&["checkout", "arch-linux"]);

    // Declare two gates so `--all --parallel` exercises `worktree_tree_at_fd`.
    fs::create_dir_all(fx.fake_home.join(".arc")).unwrap();
    fs::write(
        fx.fake_home.join(".arc/gates.toml"),
        "[gates.alpha]\ncommand = 'printf PARALLEL-SENTINEL-ALPHA > alpha-untracked.txt'\n\
         [gates.beta]\ncommand = 'test -f .config/codex/config.toml'\n",
    )
    .unwrap();
    fx.git_bare(&["add", ".arc/gates.toml"]);
    fx.git_bare(&["commit", "-qm", "chore: declare dotfiles gates"]);

    // Leave an unrelated staged edit in bare.git/index to verify linked worktree
    // administrative GIT_DIR isolation.
    fs::write(fx.fake_home.join(".bashrc"), "export A=bare-staged\n").unwrap();
    fx.git_bare(&["add", ".bashrc"]);

    let linked_wt = fx.fake_home.join(".worktrees/dotfiles-linked");
    let linked_open = stdout(fx.arc_bare().args([
        "begin",
        "linked-parallel",
        "--worktree",
        linked_wt.to_str().unwrap(),
    ]));
    let linked_id = opened_change_id(&linked_open);
    fs::write(
        linked_wt.join(".config/codex/config.toml"),
        "theme = \"solarized\"\n",
    )
    .unwrap();
    git(&linked_wt, &["add", ".config/codex/config.toml"]);
    git(&linked_wt, &["commit", "-qm", "feat: solarized theme"]);
    stdout(fx.arc_in(&linked_wt).args(["snapshot", &linked_id]));

    // Untracked sentinel inside the linked worktree must not block --parallel
    // or enter the object database when status.showUntrackedFiles=no.
    fs::write(
        linked_wt.join("linked-sentinel.txt"),
        "LINKED-SENTINEL-CLI-PAYLOAD\n",
    )
    .unwrap();
    let linked_sentinel_oid = git_out(
        &fx.fake_home,
        &[
            "--git-dir",
            fx.bare.to_str().unwrap(),
            "hash-object",
            linked_wt.join("linked-sentinel.txt").to_str().unwrap(),
        ],
    );
    let alpha_sentinel_oid = {
        let tmp_file = fx.fake_home.join("sentinel/alpha-expected.txt");
        fs::write(&tmp_file, "PARALLEL-SENTINEL-ALPHA").unwrap();
        let oid = git_out(
            &fx.fake_home,
            &[
                "--git-dir",
                fx.bare.to_str().unwrap(),
                "hash-object",
                tmp_file.to_str().unwrap(),
            ],
        );
        let _ = fs::remove_file(tmp_file);
        oid
    };

    let parallel_out =
        stdout(
            fx.arc_in(&linked_wt)
                .args(["verify", &linked_id, "--all", "--parallel"]),
        );
    assert!(
        parallel_out.contains("verification: Pass (executed)"),
        "parallel verification in bare repo linked worktree must succeed:\n{parallel_out}"
    );
    assert!(
        !fx.has_object(&linked_sentinel_oid),
        "linked worktree untracked sentinel must never enter ODB"
    );
    assert!(
        !fx.has_object(&alpha_sentinel_oid),
        "parallel scratch untracked file must never enter ODB via worktree_tree_at_fd"
    );
    assert!(
        !fx.has_object(&fx.sentinel_oid),
        "fake-home sentinel must never enter ODB"
    );
    assert_eq!(
        fx.git_bare(&["show", ":.bashrc"]),
        "export A=bare-staged",
        "bare repository index must remain untouched by linked worktree operations"
    );
}
