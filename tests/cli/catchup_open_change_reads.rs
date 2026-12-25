//! The status reads `catchup` makes for each open change (branch heads,
//! merge outcomes, ancestry, commit ranges, worktree cleanliness and touched
//! paths) are answered by Git commands batched across the listing, so the
//! number of Git commands arc runs does not grow with the number of open
//! changes. Cleanliness is per worktree in Git itself: its batch runs one
//! `git status` child per worktree, and that is the only Git process that
//! grows with them.

use super::catchup_reads::counted;
use super::common::*;
use std::collections::BTreeMap;

/// A ledger of `count` open changes, each with a snapshotted worktree, the
/// first of them carrying an untracked file, beside one integrated change
/// with an owed debt that moved the target past every open change's base.
fn open_changes(count: usize) -> Repo {
    let repo = Repo::new();
    for index in 0..count {
        change_with_patchset(&repo, &format!("open-{index}"));
    }
    let dirty = repo.home.join(".worktrees/repo-open-0/scratch.txt");
    fs::write(dirty, "not added\n").unwrap();
    change_with_patchset(&repo, "owed");
    repo.arc(&repo.root)
        .args([
            "debt",
            "owed",
            "--reason",
            "no reviewer reachable",
            "--kind",
            "nothing-read",
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["land", "owed"])
        .assert()
        .success();
    repo
}

/// Claim: `catchup`, in text and JSON, runs as many Git commands for one
/// open change as for four, each with its own worktree. Rejects a listing
/// that builds each open change's status report with its own Git commands,
/// such as a `merge-tree`, two `merge-base --is-ancestor`, a `rev-list` of
/// its range and a `status --porcelain` per change.
#[test]
fn catchup_git_processes_do_not_grow_with_open_changes() {
    for args in [&[][..], &["--json"][..]] {
        let processes = |count: usize| {
            let repo = open_changes(count);
            let (counts, output) = counted(&repo, args);
            for index in 0..count {
                assert!(output.contains(&format!("open-{index}-")), "{output}");
            }
            counts["git_processes"].as_u64().unwrap()
        };
        let (one, four) = (processes(1), processes(4));
        assert_eq!(
            one, four,
            "catchup {args:?}: {one} Git processes for 1 open change, {four} for 4"
        );
    }
}

/// `count` open changes, each cut from its own target revision, their heads
/// moved past their patchsets when `later`.
fn distinct_bases(count: usize, later: bool) -> Repo {
    let repo = Repo::new();
    for index in 0..count {
        let (_, worktree, _) = change_with_patchset(&repo, &format!("open-{index}"));
        if later {
            repo.commit(&worktree, "later.txt", "later\n", "feat: later");
        }
        let moved = format!("target-{index}.txt");
        repo.commit(&repo.root, &moved, "moved\n", "feat: move the target");
    }
    repo
}

/// Claim: open changes cut from different target revisions cost `catchup` no
/// more Git commands than ones cut from the same revision, and a head past
/// its patchset adds no diff. Rejects counting and diffing the target's drift
/// once per base, and diffing each such head on its own.
#[test]
fn catchup_git_processes_do_not_grow_with_distinct_bases() {
    let processes = |count: usize| {
        let (counts, output) = counted(&distinct_bases(count, false), &["--json"]);
        let report: serde_json::Value = serde_json::from_str(&output).unwrap();
        let rows = report["disposition"]["changes"].as_array().unwrap();
        assert_eq!(rows.len(), count, "{output}");
        counts["git_processes"].as_u64().unwrap()
    };
    let (two, five) = (processes(2), processes(5));
    assert_eq!(two, five, "{two} for 2 bases, {five} for 5");

    let diffs = |count: usize| {
        let names = git_processes_by_name(&distinct_bases(count, true), &["--json"]);
        names.get("diff").copied().unwrap_or(0)
    };
    assert_eq!(diffs(2), diffs(5));
}

/// Every Git process `catchup` with `args` starts, children of the commands
/// arc runs included, counted by the command name Git's trace2 records.
fn git_processes_by_name(repo: &Repo, args: &[&str]) -> BTreeMap<String, usize> {
    let events = repo.home.join("catchup-trace2.jsonl");
    let _ = fs::remove_file(&events);
    stdout(
        repo.arc(&repo.root)
            .env("GIT_TRACE2_EVENT", &events)
            .arg("catchup")
            .args(args),
    );
    let mut names = BTreeMap::new();
    for line in fs::read_to_string(&events).unwrap().lines() {
        let event: serde_json::Value = serde_json::from_str(line).unwrap();
        if event["event"] == "cmd_name" {
            *names
                .entry(event["name"].as_str().unwrap().to_string())
                .or_insert(0) += 1;
        }
    }
    names
}

/// Opting into closed source roots must not add a diff per change to catchup.
#[test]
fn catchup_skips_the_single_change_classification_scan() {
    let repo = open_changes(3);
    let before = git_processes_by_name(&repo, &["--json"]);
    repo.declare_gates_locally("[danger]\nsource_roots = ['src/']\n");
    assert_eq!(git_processes_by_name(&repo, &["--json"]), before);
}

/// Claim: of every Git process `catchup` starts, in text and JSON, children
/// of its batched commands included, three more open worktrees add exactly
/// three `git status`, one per worktree's cleanliness. Rejects per-change Git
/// work hidden beneath one batched command, which a count of the commands
/// arc runs cannot see.
#[test]
fn catchup_git_children_grow_only_by_one_status_per_worktree() {
    for args in [&[][..], &["--json"][..]] {
        let (one, four) = (
            git_processes_by_name(&open_changes(1), args),
            git_processes_by_name(&open_changes(4), args),
        );
        let mut expected = one.clone();
        *expected.entry("status".to_string()).or_insert(0) += 3;
        assert_eq!(
            four, expected,
            "catchup {args:?}: one open change {one:?}, four {four:?}"
        );
    }
}

/// Claim: with the reserved-identity guard in force, `catchup`, in text and
/// JSON, answers readiness's reading of every open change's shipped commit
/// identities from its batched reads: as many Git launches for one open change
/// as for four. Rejects a listing that runs the reserved-identity `git log`
/// per open change, which the fixture identity exception hides from every
/// other count here.
#[test]
fn catchup_reads_shipped_identities_without_a_git_command_per_change() {
    for args in [&[][..], &["--json"][..]] {
        let launches = |count: usize| {
            let repo = open_changes(count);
            let output = repo
                .arc(&repo.root)
                .env_remove("ARC_TEST_FIXTURE_IDENTITY")
                .env("ARC_TRACE", "1")
                .arg("catchup")
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            let stderr = String::from_utf8(output.stderr).unwrap();
            let record: serde_json::Value = stderr
                .lines()
                .rev()
                .find_map(|line| serde_json::from_str(line).ok())
                .unwrap();
            let sites = record["children"]["git_by_site"].as_object().unwrap();
            sites
                .values()
                .map(|runs| runs.as_u64().unwrap())
                .sum::<u64>()
        };
        let (one, four) = (launches(1), launches(4));
        assert_eq!(
            one, four,
            "catchup {args:?}: {one} Git launches for 1 open change, {four} for 4"
        );
    }
}

/// Claim: under active Git replacement refs and a moved target (`base != target`),
/// `catchup` agrees with `check` and integration on `reserved-identity` in both
/// directions: a raw reserved commit hidden behind a clean replacement stays
/// blocked, and a raw clean commit hidden behind a reserved replacement stays
/// unblocked.
/// Rejects batched listing reads that follow Git replacement refs.
#[test]
fn catchup_batched_reserved_identity_reads_raw_objects_and_diverged_targets() {
    let repo = Repo::new();
    git(&repo.root, &["config", "user.name", "Real Person"]);
    git(&repo.root, &["config", "user.email", "person@company.org"]);
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/policy.toml"),
        "[defaults.integration]\nshape = \"no-ff\"\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/policy.toml"]);
    git(
        &repo.root,
        &["commit", "-q", "-m", "chore: allow no-ff merges"],
    );

    // Open change 1: raw commit carries a reserved domain, hidden behind a clean replacement ref.
    let bad_change = opened_change_id(&stdout(repo.arc(&repo.root).args(["begin", "masked-bad"])));
    let bad_wt = repo.home.join(".worktrees/repo-masked-bad");
    fs::write(bad_wt.join("bad.txt"), "bad\n").unwrap();
    git(&bad_wt, &["add", "bad.txt"]);
    git(
        &bad_wt,
        &[
            "-c",
            "user.email=raw@example.invalid",
            "commit",
            "-q",
            "-m",
            "feat: raw reserved",
        ],
    );
    let bad_raw = repo.head(&bad_wt);
    stdout(repo.arc(&bad_wt).args(["snapshot", &bad_change]));
    stdout(repo.arc(&repo.root).args([
        "review",
        &bad_change,
        "--verdict",
        "approved",
        "--actor",
        "reviewer",
    ]));
    let bad_clean_replacement = git_out(
        &repo.root,
        &[
            "-c",
            "user.email=clean@company.org",
            "commit-tree",
            &format!("{bad_raw}^{{tree}}"),
            "-p",
            &format!("{bad_raw}^"),
            "-m",
            "feat: clean replacement",
        ],
    );
    git(
        &repo.root,
        &["replace", &bad_raw, bad_clean_replacement.trim()],
    );

    // Open change 2: raw commit carries a clean domain, hidden behind a reserved replacement ref.
    let good_change =
        opened_change_id(&stdout(repo.arc(&repo.root).args(["begin", "masked-good"])));
    let good_wt = repo.home.join(".worktrees/repo-masked-good");
    fs::write(good_wt.join("good.txt"), "good\n").unwrap();
    git(&good_wt, &["add", "good.txt"]);
    git(
        &good_wt,
        &[
            "-c",
            "user.email=person@company.org",
            "commit",
            "-q",
            "-m",
            "feat: raw clean",
        ],
    );
    let good_raw = repo.head(&good_wt);
    stdout(repo.arc(&good_wt).args(["snapshot", &good_change]));
    stdout(repo.arc(&repo.root).args([
        "review",
        &good_change,
        "--verdict",
        "approved",
        "--actor",
        "reviewer",
    ]));
    let good_bad_replacement = git_out(
        &repo.root,
        &[
            "-c",
            "user.email=masked@example.invalid",
            "commit-tree",
            &format!("{good_raw}^{{tree}}"),
            "-p",
            &format!("{good_raw}^"),
            "-m",
            "feat: reserved replacement",
        ],
    );
    git(
        &repo.root,
        &["replace", &good_raw, good_bad_replacement.trim()],
    );

    // Advance master so base != target for both open changes.
    fs::write(repo.root.join("advance.txt"), "advance\n").unwrap();
    git(&repo.root, &["add", "advance.txt"]);
    git(&repo.root, &["commit", "-q", "-m", "chore: advance master"]);

    let run_guarded = |args: &[&str]| -> serde_json::Value {
        let output = repo
            .arc(&repo.root)
            .env_remove("ARC_TEST_FIXTURE_IDENTITY")
            .args(args)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout).to_string();
        serde_json::from_str(&text).unwrap_or_else(|err| {
            panic!(
                "invalid JSON for {args:?}: {err}\n{text}\n{}",
                String::from_utf8_lossy(&output.stderr)
            )
        })
    };

    let bad_check = run_guarded(&["check", &bad_change, "--json"]);
    assert!(
        bad_check["blockers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b["blocker"] == "reserved-identity"),
        "check must flag raw reserved commit behind clean replacement: {bad_check}"
    );
    let good_check = run_guarded(&["check", &good_change, "--json"]);
    assert_eq!(
        good_check["ready"], true,
        "check must find raw clean commit ready despite reserved replacement: {good_check}"
    );

    let catchup = run_guarded(&["catchup", "--json"]);
    let ready = catchup["ledger"]["ready-to-integrate"].as_array().unwrap();
    let unclassified = catchup["ledger"]["unclassified"].as_array().unwrap();
    assert!(
        ready.iter().any(|row| row["change_id"] == good_change),
        "catchup must list raw clean commit ready despite reserved replacement: {catchup}"
    );
    assert!(
        !ready.iter().any(|row| row["change_id"] == bad_change),
        "catchup must not list raw reserved commit ready behind clean replacement: {catchup}"
    );
    let bad_row = unclassified
        .iter()
        .find(|row| row["change_id"] == bad_change)
        .unwrap_or_else(|| panic!("expected {bad_change} in unclassified: {catchup}"));
    assert!(
        bad_row["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("reserved-identity")),
        "catchup must match check on raw reserved commit: {bad_row}"
    );
}
