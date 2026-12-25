use super::*;

// The unit-test executable has no holder entry point. These tests exercise
// process-group cleanup; CLI tests exercise the command holder and receipts.
fn run_gate(
    cmd: &str,
    cwd: &Path,
    timeout_seconds: Option<u64>,
    output_root: &Path,
    producing_store: &str,
) -> Result<GateRun> {
    let _confinement = crate::confinement::Scope::new(&None);
    run_gate_in_shell(
        crate::slots::shell(cwd)?,
        0,
        None,
        cmd,
        cwd,
        timeout_seconds.map(Duration::from_secs),
        None,
        None,
        &crate::gate_trailers::GateCommandEnv::default(),
        || crate::verification_output::Capture::new(output_root, producing_store),
    )
}

#[test]
fn escaped_gate_descendant_cannot_extend_pipe_cleanup() {
    use crate::process_group::test_support::{HANG_BOUND, OUTLIVING_SECS};
    let cwd = tempfile::tempdir().unwrap();
    let pid_file = cwd.path().join("descendant.pid");
    let started = Instant::now();
    let run = run_gate(
        &format!("setsid sh -c 'echo $$ > descendant.pid; sleep {OUTLIVING_SECS}' & exit 0"),
        cwd.path(),
        Some(1),
        cwd.path(),
        "fixture",
    )
    .unwrap();
    let elapsed = started.elapsed();
    // Terminate the fixture-owned escaped group before asserting the bound.
    if let Ok(pid) = std::fs::read_to_string(&pid_file) {
        crate::process_group::kill_process_group(pid.trim().parse().unwrap()).unwrap();
    }
    assert!(elapsed < HANG_BOUND);
    assert!(run.status.success());
    assert!(run.timed_out);
    assert!(run.output_artifact.is_none());
}

/// A gate that passes must not leave a descendant running: arc stops the
/// whole group it started before it returns the result. Rejects returning
/// as soon as the shell exits and its pipe closes while a redirected
/// background process lives on.
#[test]
fn a_passing_gate_leaves_no_descendant_running() {
    use crate::process_group::test_support::{ends_within, kill, read_pid, HANG_BOUND};
    let cwd = tempfile::tempdir().unwrap();
    let run = run_gate(
        &format!(
            "sleep {} >/dev/null 2>&1 & echo $! > descendant.pid",
            crate::process_group::test_support::OUTLIVING_SECS
        ),
        cwd.path(),
        Some(HANG_BOUND.as_secs()),
        cwd.path(),
        "fixture",
    )
    .unwrap();
    let descendant = read_pid(cwd.path(), "descendant.pid");
    let ended = ends_within(descendant, HANG_BOUND);
    if !ended {
        kill(descendant);
    }
    assert!(run.status.success());
    assert!(!run.timed_out);
    assert!(ended, "gate descendant {descendant} outlived the gate");
}

/// The gate's group ID stays reserved by its unreaped leader until arc
/// has signalled the group. Rejects reaping the leader as soon as it
/// exits: with the group's only other member escaped into its own
/// session, the reaped ID is free for reuse, and a later kill of the
/// group would reach whatever process group next takes that number.
#[test]
fn the_gate_leader_stays_reserved_until_its_group_is_stopped() {
    use crate::process_group::test_support::{leader_script, LeaderObservation, HANG_BOUND};
    let cwd = tempfile::tempdir().unwrap();
    let path = cwd.path().to_owned();
    let gate = thread::spawn(move || {
        run_gate(
            &leader_script(),
            &path,
            Some(HANG_BOUND.as_secs()),
            &path,
            "fixture",
        )
    });
    let observation = LeaderObservation::new(cwd.path());
    let reserved = observation.reserved_after_exit();
    observation.kill_escaped();
    let run = gate.join().unwrap().unwrap();
    assert!(
        reserved,
        "gate leader was reaped while its group could still be signalled"
    );
    assert!(run.status.success());
    assert!(!run.timed_out);
}

#[test]
fn parallel_scratch_head_lock_excludes_branch_switch_and_drop_respects_lock_and_branches() {
    use std::os::fd::AsRawFd;

    for use_relative in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let run_git = |cwd: &Path, args: &[&str]| {
            let output = gitio::git_command()
                .args(args)
                .current_dir(cwd)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&output.stderr)
            );
        };
        run_git(&repo, &["init", "-q"]);
        run_git(&repo, &["config", "user.email", "test@example.invalid"]);
        run_git(&repo, &["config", "user.name", "Tester"]);
        if use_relative {
            run_git(&repo, &["config", "worktree.useRelativePaths", "true"]);
        }
        std::fs::write(repo.join("file.txt"), "hello\n").unwrap();
        run_git(&repo, &["add", "file.txt"]);
        run_git(&repo, &["commit", "-qm", "init"]);
        let revision = gitio::head(&repo).unwrap();
        let common_dir = std::fs::canonicalize(gitio::common_dir(&repo).unwrap()).unwrap();

        // Helper creating an owned ParallelScratchWorktree directly.
        let make_scratch = |name: &str| {
            let wt = normalize_scratch_path(&temp.path().join(name));
            let wt_str = wt.display().to_string();
            run_git(
                &repo,
                &[
                    "worktree",
                    "add",
                    "--detach",
                    "--no-checkout",
                    &wt_str,
                    &revision,
                ],
            );
            let dir_fd = open_dir_nofollow(&wt).unwrap();
            let (dev, ino) = fstat_fd(dir_fd.as_raw_fd()).unwrap();
            let admin = resolve_admin_from_dir_fd(dir_fd.as_raw_fd(), &wt).unwrap();
            let token = ulid::Ulid::new().to_string();
            write_file_atomic_exclusive_in_dir(
                &admin,
                PARALLEL_SCRATCH_OWNER_FILE,
                parallel_scratch_owner_marker(&common_dir, &wt, &token).as_bytes(),
            )
            .unwrap();
            let raw_fd = dir_fd.as_raw_fd();
            let lock = try_acquire_parallel_slot_lock(&temp.path().join(format!("{name}.lock")))
                .unwrap()
                .unwrap();
            let scratch = ParallelScratchWorktree {
                common_dir: common_dir.clone(),
                path: wt.clone(),
                storage_key: wt.clone(),
                ownership: ParallelScratchOwnership::OwnedWorktree {
                    admin: admin.clone(),
                    dir_fd,
                    dev,
                    ino,
                    token,
                },
                _lock: lock,
            };
            run_interruptible_git_at_fd(raw_fd, &["checkout", "HEAD"]).unwrap();
            scratch.verify_live_ownership(Some(&revision)).unwrap();
            (scratch, wt, admin)
        };

        // 1. Holding `<admin>/HEAD.lock` prevents `git switch -c` from
        // repurposing the detached scratch onto a branch.
        {
            let (scratch, wt, admin) = make_scratch("wt-lock-excludes");
            let admin_fd = open_dir_nofollow(&admin).unwrap();
            let lock = acquire_admin_head_lock(admin_fd.as_raw_fd()).unwrap();
            let switch = gitio::git_command()
                .args(["switch", "-c", "raced-branch"])
                .current_dir(&wt)
                .output()
                .unwrap();
            assert!(
                !switch.status.success(),
                "git switch -c unexpectedly succeeded while HEAD.lock was held"
            );
            assert!(is_detached_oid(
                &std::fs::read_to_string(admin.join("HEAD")).unwrap()
            ));
            drop(lock);
            assert!(!admin.join("HEAD.lock").exists());
            drop(admin_fd);
            drop(scratch);
            assert!(!wt.exists(), "normal owned scratch was not cleaned up");
            assert!(!admin.exists(), "normal owned admin dir was not cleaned up");
        }

        // 2. If `<admin>/HEAD.lock` is already held externally, Drop
        // refuses cleanup and leaves the worktree and sentinel intact.
        {
            let (scratch, wt, admin) = make_scratch("wt-busy-lock");
            std::fs::write(wt.join("sentinel.txt"), "keep-locked\n").unwrap();
            std::fs::write(admin.join("HEAD.lock"), "external-git\n").unwrap();
            drop(scratch);
            assert_eq!(
                std::fs::read_to_string(wt.join("sentinel.txt")).unwrap(),
                "keep-locked\n"
            );
            assert!(admin.exists());
            std::fs::remove_file(admin.join("HEAD.lock")).unwrap();
            run_git(
                &repo,
                &["worktree", "remove", "--force", wt.to_str().unwrap()],
            );
        }

        // 3. If the checkout was switched onto a branch before Drop, Drop
        // acquires HEAD.lock, sees `ref:`, releases HEAD.lock without
        // leaking it, and preserves the branch checkout and sentinel.
        {
            let (scratch, wt, admin) = make_scratch("wt-switched-branch");
            run_git(&wt, &["switch", "-c", "kept-branch"]);
            std::fs::write(wt.join("sentinel.txt"), "keep-branch\n").unwrap();
            drop(scratch);
            assert!(
                !admin.join("HEAD.lock").exists(),
                "Drop leaked HEAD.lock after refusing branch cleanup"
            );
            assert_eq!(
                std::fs::read_to_string(wt.join("sentinel.txt")).unwrap(),
                "keep-branch\n"
            );
            assert!(std::fs::read_to_string(admin.join("HEAD"))
                .unwrap()
                .starts_with("ref: refs/heads/kept-branch"));
            run_git(
                &repo,
                &["worktree", "remove", "--force", wt.to_str().unwrap()],
            );
        }
    }
}

#[test]
fn baseline_inconclusive_classifier_handles_runners_overlays_and_custom_probes() {
    // Custom shell probes without runner markers are never misclassified.
    assert_eq!(
        classify_baseline_inconclusive("", VerifyResult::Fail, false),
        None
    );
    assert_eq!(
        classify_baseline_inconclusive(
            "expected file feature.txt to exist\n",
            VerifyResult::Fail,
            false
        ),
        None
    );
    assert_eq!(
        classify_baseline_inconclusive("expected 42, got 0\n", VerifyResult::Fail, true),
        None
    );

    // Zero-test outcomes across runners (with or without ANSI codes).
    for sample in [
            "running 0 tests\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 5 filtered out\n",
            "\x1b[1mrunning 0 tests\x1b[0m\n",
            "error: no test target named `new_test`\n",
            "collected 0 items\nno tests ran in 0.01s\n",
            "collected 8 items / 8 deselected / 0 selected\nno tests ran in 0.02s\n",
            "?   \tgithub.com/org/pkg\t[no test files]\n",
            "testing: warning: no tests to run\nPASS\n",
            "No tests found, exiting with code 1\n",
            "Summary [0.01s] 0 tests run: 0 passed, 0 skipped\n",
            "matched no tests\n",
        ] {
            assert_eq!(
                classify_baseline_inconclusive(sample, VerifyResult::Fail, false),
                Some("zero-tests"),
                "sample failed to classify as zero-tests: {sample:?}"
            );
            assert_eq!(
                classify_baseline_inconclusive(sample, VerifyResult::Pass, false),
                Some("zero-tests"),
                "passing zero-test sample failed to classify as zero-tests: {sample:?}"
            );
        }

    // Multi-target cargo test with 0 tests in lib and 1 genuine failing test in integration
    // binary must NOT false-positive as zero-tests.
    let multi_target_fail = "\
running 0 tests
test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 12 filtered out

running 1 test
test new_regression ... FAILED

test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out
";
    assert_eq!(
        classify_baseline_inconclusive(multi_target_fail, VerifyResult::Fail, true),
        None
    );

    // Compile/import failures under active overlay classify as base-compile-error.
    for sample in [
            "\x1b[31merror[E0425]\x1b[0m: cannot find function `new_api`\nerror: could not compile `demo` (test \"new_test\")\n",
            "ERROR collecting tests/test_new.py\nImportError: cannot import name 'new_api'\nno tests ran in 0.05s\n",
            "ModuleNotFoundError: No module named 'new_mod'\n",
            "src/new.test.ts(4,10): error TS2305: Module has no exported member 'newApi'.\n",
            "Cannot find module './new_api'\n",
            "# pkg [pkg.test]\n./new_test.go:12:5: undefined: NewApi\nFAIL\tpkg [build failed]\n",
        ] {
            assert_eq!(
                classify_baseline_inconclusive(sample, VerifyResult::Fail, true),
                Some("base-compile-error"),
                "overlaid compile error failed to classify: {sample:?}"
            );
        }

    // Compile markers without overlay do NOT classify as base-compile-error.
    assert_eq!(
        classify_baseline_inconclusive(
            "error[E0425]: cannot find value\nerror: could not compile `demo`\n",
            VerifyResult::Fail,
            false
        ),
        None
    );

    // Overlaid test that actually runs and fails an assertion mentioning an error code
    // counts as genuine Fail, not base-compile-error.
    let assertion_mentions_error = "\
running 1 test
test checks_error_code ... FAILED
assertion failed: output did not contain error[E0425]
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out
";
    assert_eq!(
        classify_baseline_inconclusive(assertion_mentions_error, VerifyResult::Fail, true),
        None
    );
}

#[test]
fn worktree_tree_at_fd_respects_tracked_only_and_preserves_index_and_sentinels() {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::PermissionsExt;

    struct RestorePerm(PathBuf);
    impl Drop for RestorePerm {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
        }
    }

    let temp = tempfile::tempdir().unwrap();
    let bare = temp.path().join("bare.git");
    let seed = temp.path().join("seed-home");
    std::fs::create_dir_all(seed.join(".config/codex")).unwrap();
    let run_git = |args: &[&str]| {
        let out = gitio::git_command().args(args).output().unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    let bare_str = bare.to_str().unwrap();
    let seed_str = seed.to_str().unwrap();
    run_git(&["init", "--bare", "-q", bare_str]);
    run_git(&["--git-dir", bare_str, "config", "user.name", "Tester"]);
    run_git(&[
        "--git-dir",
        bare_str,
        "config",
        "user.email",
        "tester@example.dev",
    ]);
    run_git(&[
        "--git-dir",
        bare_str,
        "config",
        "status.showUntrackedFiles",
        "no",
    ]);
    std::fs::write(seed.join(".config/codex/config.toml"), "theme = \"dark\"\n").unwrap();
    std::fs::write(seed.join(".bashrc"), "export A=base\n").unwrap();
    run_git(&[
        "--git-dir",
        bare_str,
        "--work-tree",
        seed_str,
        "add",
        ".config/codex/config.toml",
        ".bashrc",
    ]);
    run_git(&[
        "--git-dir",
        bare_str,
        "--work-tree",
        seed_str,
        "commit",
        "-qm",
        "init",
    ]);

    let wt = temp.path().join("linked-scratch");
    run_git(&[
        "--git-dir",
        bare_str,
        "worktree",
        "add",
        "--detach",
        "-q",
        wt.to_str().unwrap(),
        "HEAD",
    ]);
    let dir_fd = open_dir_nofollow(&wt).unwrap();
    let admin = resolve_admin_from_dir_fd(dir_fd.as_raw_fd(), &wt).unwrap();

    // Untracked readable sentinel + unreadable 0o000 directory.
    std::fs::create_dir_all(wt.join("sentinel")).unwrap();
    std::fs::write(wt.join("sentinel/secret.txt"), "FD-SENTINEL-SECRET\n").unwrap();
    let sentinel_oid = run_git(&[
        "--git-dir",
        bare_str,
        "hash-object",
        wt.join("sentinel/secret.txt").to_str().unwrap(),
    ]);
    let locked = wt.join("locked");
    std::fs::create_dir_all(&locked).unwrap();
    std::fs::write(locked.join("nope.txt"), "LOCKED-FD\n").unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    let _restore = RestorePerm(locked);

    // Clean tracked state with untracked sentinels present.
    let clean_tree = worktree_tree_at_fd(dir_fd.as_raw_fd(), &admin).unwrap();
    assert_eq!(
        clean_tree,
        commit_tree_at_fd(dir_fd.as_raw_fd(), "HEAD").unwrap()
    );
    let clean_dirt = dirt_at_fd(dir_fd.as_raw_fd()).unwrap();
    assert!(!clean_dirt.tracked && !clean_dirt.untracked);

    // Add unrelated staged edit, staged new file, and unstaged edit.
    std::fs::write(wt.join(".bashrc"), "export A=staged\n").unwrap();
    run_git(&["-C", wt.to_str().unwrap(), "add", ".bashrc"]);
    std::fs::write(wt.join(".bashrc"), "export A=unstaged\n").unwrap();
    std::fs::write(wt.join(".profile"), "export P=staged\n").unwrap();
    run_git(&["-C", wt.to_str().unwrap(), "add", ".profile"]);

    let index_before = std::fs::read(admin.join("index")).unwrap();
    let dirty_tree = worktree_tree_at_fd(dir_fd.as_raw_fd(), &admin).unwrap();
    assert_eq!(index_before, std::fs::read(admin.join("index")).unwrap());
    let dirty_dirt = dirt_at_fd(dir_fd.as_raw_fd()).unwrap();
    assert!(dirty_dirt.tracked && !dirty_dirt.untracked);

    assert!(
        !gitio::git_command()
            .args(["--git-dir", bare_str, "cat-file", "-e", &sentinel_oid])
            .output()
            .unwrap()
            .status
            .success(),
        "worktree_tree_at_fd must never store untracked sentinel in ODB"
    );
    let listed = run_git(&[
        "--git-dir",
        bare_str,
        "ls-tree",
        "-r",
        "--name-only",
        &dirty_tree,
    ]);
    let paths: Vec<&str> = listed.lines().collect();
    assert_eq!(
        paths,
        vec![".bashrc", ".config/codex/config.toml", ".profile"]
    );
    assert_eq!(
        run_git(&[
            "--git-dir",
            bare_str,
            "show",
            &format!("{dirty_tree}:.bashrc")
        ]),
        "export A=unstaged"
    );
    assert_eq!(
        run_git(&["-C", wt.to_str().unwrap(), "show", ":.bashrc"]),
        "export A=staged"
    );
    assert_eq!(
        std::fs::read_to_string(wt.join(".bashrc")).unwrap(),
        "export A=unstaged\n"
    );
}
