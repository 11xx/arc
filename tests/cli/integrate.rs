//! Integration edges: what a target checkout may carry, what an
//! already-contained head closes as, and where a merge may run.

use crate::common::*;

fn repo_with_gates() -> Repo {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/gates.toml"),
        "[gates.smoke]\ncommand = \"test -f README.md\"\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/gates.toml"]);
    git(&repo.root, &["commit", "-m", "test: declare gates"]);
    repo
}

/// A change with one commit, a recorded patchset, green gates, and an
/// approving verdict: nothing but the merge is left.
///
/// The commit force-adds its path, so a change can carry a file that ignore
/// rules in the shared repository would otherwise keep out of the index.
fn approved_change(repo: &Repo, slug: &str, file: &str, content: &str) -> (String, PathBuf) {
    approved_change_blocked_by(repo, slug, file, content, &[])
}

fn approved_change_blocked_by(
    repo: &Repo,
    slug: &str,
    file: &str,
    content: &str,
    blocked_by: &[&str],
) -> (String, PathBuf) {
    approved_change_based_on(repo, slug, file, content, blocked_by, None)
}

fn approved_change_based_on(
    repo: &Repo,
    slug: &str,
    file: &str,
    content: &str,
    blocked_by: &[&str],
    base: Option<&str>,
) -> (String, PathBuf) {
    let mut args = vec!["begin", slug, "--tag", "series"];
    if let Some(base) = base {
        args.extend(["--base", base]);
    }
    for blocker in blocked_by {
        args.push("--blocked-by");
        args.push(blocker);
    }
    let change_id = opened_change_id(&stdout(repo.arc(&repo.root).args(&args)));
    let worktree = repo.home.join(".worktrees").join(format!("repo-{slug}"));
    if let Some(parent) = Path::new(file).parent() {
        fs::create_dir_all(worktree.join(parent)).unwrap();
    }
    fs::write(worktree.join(file), content).unwrap();
    git(&worktree, &["add", "-f", "--", file]);
    git(&worktree, &["commit", "-m", &format!("feat: {slug}")]);
    stdout(repo.arc(&worktree).args(["snapshot", slug]));
    repo.arc(&worktree)
        .args(["verify", slug, "--gate", "smoke"])
        .assert()
        .success();
    repo.arc(&worktree)
        .args(["review", slug, "--verdict", "approved"])
        .assert()
        .success();
    (change_id, worktree)
}

/// A verification-only change: its branch is `base` itself, it commits
/// nothing, and it records a patchset, gate evidence at that head, and an
/// approving verdict.
fn verification_only(
    repo: &Repo,
    slug: &str,
    base: &str,
    blocked_by: &[&str],
) -> (String, PathBuf) {
    let mut args = vec!["begin", slug, "--tag", "series", "--base", base];
    for blocker in blocked_by {
        args.push("--blocked-by");
        args.push(blocker);
    }
    let change_id = opened_change_id(&stdout(repo.arc(&repo.root).args(&args)));
    let worktree = repo.home.join(".worktrees").join(format!("repo-{slug}"));
    stdout(repo.arc(&worktree).args(["snapshot", slug]));
    repo.arc(&worktree)
        .args(["verify", slug, "--gate", "smoke"])
        .assert()
        .success();
    repo.arc(&worktree)
        .args(["review", slug, "--verdict", "approved"])
        .assert()
        .success();
    (change_id, worktree)
}

#[test]
fn a_queue_closes_an_already_contained_slice_and_its_successor_proceeds() {
    let repo = repo_with_gates();
    // A verification-only slice shares its predecessor's head and is ordered
    // directly behind it, so the predecessor's merge is what contains it.
    let (first_id, first_wt) = approved_change(&repo, "contained-first", "first.txt", "first\n");
    let first_head = repo.head(&first_wt);
    let (verify_id, _) = verification_only(&repo, "contained-verify", &first_head, &[&first_id]);
    let (second_id, _) = approved_change_blocked_by(
        &repo,
        "contained-second",
        "second.txt",
        "second\n",
        &[&first_id],
    );
    let (tail_id, _) =
        approved_change_blocked_by(&repo, "contained-tail", "tail.txt", "tail\n", &[&verify_id]);

    let out =
        stdout(
            repo.arc(&repo.root)
                .args(["integrate", "--shape", "no-ff", "--tag", "series"]),
        );
    assert!(
        out.contains("queue: 4 changes in dependency order"),
        "{out}"
    );
    for id in [&first_id, &verify_id, &second_id, &tail_id] {
        assert!(out.contains(&format!("landed: {id}")), "{out}");
    }

    let status: serde_json::Value = serde_json::from_str(&stdout(repo.arc(&repo.root).args([
        "status",
        "contained-verify",
        "--json",
    ])))
    .unwrap();
    assert_eq!(status["state"], "closed");
    assert_eq!(status["closure"]["outcome"], "integrated");
    assert_eq!(status["closure"]["integration"], "guarded");

    // The containment is recorded, not invented: the closure names the
    // revision that already held the head, and no merge commit was made for
    // it.
    let event = events(&repo, &verify_id)
        .into_iter()
        .find(|event| event["event_type"] == "change-integrated")
        .expect("the verification-only slice records an integration");
    assert_eq!(event["already_contained"], true, "{event}");
    assert_eq!(event["shape"], "already-contained");
    assert_eq!(event["source_head"], first_head.as_str());
    assert_eq!(event["target_before"], event["integrated_commit"]);
    let merges = git_out(
        &repo.root,
        &["log", "--first-parent", "--merges", "--format=%s"],
    );
    assert_eq!(merges.lines().count(), 3, "{merges}");
    assert!(
        !merges
            .lines()
            .any(|subject| subject.contains("contained-verify")),
        "the contained slice created no merge: {merges}"
    );
}

#[test]
fn a_head_equal_to_the_target_closes_at_that_revision() {
    let repo = repo_with_gates();
    let (first_id, _) = approved_change(&repo, "equal-first", "first.txt", "first\n");
    repo.arc(&repo.root)
        .args(["integrate", "equal-first"])
        .assert()
        .success();
    let target = repo.head(&repo.root);

    let (verify_id, _) = verification_only(&repo, "equal-verify", &target, &[&first_id]);
    let (tail_id, _) =
        approved_change_blocked_by(&repo, "equal-tail", "tail.txt", "tail\n", &[&verify_id]);

    let plan = stdout(
        repo.arc(&repo.root)
            .args(["integrate", "equal-verify", "--dry-run"]),
    );
    assert!(
        plan.contains("merge: none") && plan.contains("already contains"),
        "the plan names the containment instead of a merge it cannot make:\n{plan}"
    );

    repo.arc(&repo.root)
        .args(["integrate", "--tag", "series"])
        .assert()
        .success();

    let event = events(&repo, &verify_id)
        .into_iter()
        .find(|event| event["event_type"] == "change-integrated")
        .expect("the equal-head slice records an integration");
    assert_eq!(event["already_contained"], true, "{event}");
    assert_eq!(event["shape"], "already-contained");
    assert_eq!(event["integrated_commit"], target.as_str());
    assert_eq!(event["target_before"], target.as_str());
    let tail_event = events(&repo, &tail_id)
        .into_iter()
        .find(|event| event["event_type"] == "change-integrated")
        .expect("the successor integrates after the contained closure");
    assert_ne!(tail_event["integrated_commit"], target.as_str());
}

#[test]
fn an_already_contained_head_still_owes_merged_tree_evidence() {
    let repo = repo_with_gates();
    let (first_id, first_wt) = approved_change(&repo, "ancestor-first", "first.txt", "first\n");
    let head = repo.head(&first_wt);
    let (mover_id, _) = approved_change_blocked_by(
        &repo,
        "ancestor-mover",
        "mover.txt",
        "mover\n",
        &[&first_id],
    );
    let (verify_id, _) = verification_only(&repo, "ancestor-verify", &head, &[&first_id]);

    // A target that moved past the approved head needs evidence at the tree a
    // merge would ship; being already contained does not answer that.
    repo.arc(&repo.root)
        .args(["integrate", "--shape", "no-ff", &first_id, &mover_id])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["integrate", "--shape", "no-ff", &verify_id])
        .assert()
        .code(14)
        .stderr(predicates::str::contains("merged tree"));
    let status: serde_json::Value = serde_json::from_str(&stdout(
        repo.arc(&repo.root).args(["status", &verify_id, "--json"]),
    ))
    .unwrap();
    assert_eq!(status["state"], "open");

    repo.arc(&repo.root)
        .args(["verify", &verify_id, "--against", "master"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["integrate", "--shape", "no-ff", &verify_id])
        .assert()
        .success();
    let event = events(&repo, &verify_id)
        .into_iter()
        .find(|event| event["event_type"] == "change-integrated")
        .expect("the contained slice records an integration");
    assert_eq!(event["already_contained"], true, "{event}");
    assert_eq!(event["shape"], "already-contained");
}

fn events(repo: &Repo, change_id: &str) -> Vec<serde_json::Value> {
    stdout(repo.arc(&repo.root).args(["events", "--change", change_id]))
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn an_already_contained_head_with_a_refusing_verdict_does_not_close() {
    let repo = repo_with_gates();
    let (first_id, _) = approved_change(&repo, "refused-first", "first.txt", "first\n");
    repo.arc(&repo.root)
        .args(["integrate", "refused-first"])
        .assert()
        .success();
    let target = repo.head(&repo.root);

    let mut args = vec![
        "begin",
        "refused-verify",
        "--tag",
        "series",
        "--base",
        &target,
        "--blocked-by",
        &first_id,
    ];
    let change_id = opened_change_id(&stdout(repo.arc(&repo.root).args(&args)));
    let worktree = repo.home.join(".worktrees").join("repo-refused-verify");
    stdout(repo.arc(&worktree).args(["snapshot", "refused-verify"]));
    repo.arc(&worktree)
        .args(["verify", "refused-verify", "--gate", "smoke"])
        .assert()
        .success();
    repo.arc(&worktree)
        .args([
            "review",
            "refused-verify",
            "--verdict",
            "changes-requested",
            "--cause",
            "brief",
        ])
        .assert()
        .success();
    args.clear();

    repo.arc(&repo.root)
        .args(["integrate", &change_id])
        .assert()
        .code(3)
        .stderr(predicates::str::contains("approval"));
    let status: serde_json::Value = serde_json::from_str(&stdout(
        repo.arc(&repo.root).args(["status", &change_id, "--json"]),
    ))
    .unwrap();
    assert_eq!(status["state"], "open");
    assert!(!events(&repo, &change_id)
        .iter()
        .any(|event| event["event_type"] == "change-integrated"));
}

#[test]
fn unrelated_untracked_and_ignored_files_survive_integration() {
    let repo = repo_with_gates();
    fs::write(repo.root.join(".gitignore"), "build/\n").unwrap();
    git(&repo.root, &["add", ".gitignore"]);
    git(&repo.root, &["commit", "-m", "test: ignore build output"]);
    let (_change, _wt) = approved_change(&repo, "archive-beside", "feature.txt", "feature\n");

    // The observed case: a deliberate local archive at the checkout root,
    // plus ignored build output. Neither is part of the change.
    let archive = repo.root.join("local-packages.zip");
    fs::write(&archive, b"archive bytes nobody committed\n").unwrap();
    fs::create_dir_all(repo.root.join("build")).unwrap();
    let ignored = repo.root.join("build/output.bin");
    fs::write(&ignored, b"ignored build output\n").unwrap();
    let old_master = repo.head(&repo.root);

    let out = stdout(repo.arc(&repo.root).args(["integrate", "archive-beside"]));
    assert!(
        out.contains("local-packages.zip") && out.contains("build/"),
        "the preflight names the untracked paths it leaves:\n{out}"
    );

    assert_eq!(
        fs::read(&archive).unwrap(),
        b"archive bytes nobody committed\n",
        "the archive keeps its bytes"
    );
    assert_eq!(
        fs::read(&ignored).unwrap(),
        b"ignored build output\n",
        "the ignored file keeps its bytes"
    );
    assert_eq!(
        git_out(&repo.root, &["status", "--porcelain", "local-packages.zip"]),
        "?? local-packages.zip"
    );
    let merged = repo.head(&repo.root);
    assert_ne!(merged, old_master);
    assert_eq!(
        git_out(&repo.root, &["rev-list", "--parents", "-n", "1", &merged])
            .split_whitespace()
            .count(),
        2
    );
}

/// Claim: integrate and its dry run refuse a merge that would write over an
/// untracked file in the target checkout, naming the path, and leave the target
/// and the file's bytes unchanged. Rejects a merge overwriting local work.
#[test]
fn merge_writing_an_untracked_target_path_is_refused_by_name() {
    let repo = repo_with_gates();
    let (_change, _wt) = approved_change(&repo, "takes-name", "collide.txt", "from the change\n");
    let collide = repo.root.join("collide.txt");
    fs::write(&collide, b"precious local bytes\n").unwrap();
    let old_master = repo.head(&repo.root);

    repo.arc(&repo.root)
        .args(["integrate", "takes-name", "--dry-run"])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "untracked or ignored: collide.txt",
        ));

    repo.arc(&repo.root)
        .args(["integrate", "takes-name"])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "untracked or ignored: collide.txt",
        ));

    assert_eq!(repo.head(&repo.root), old_master, "nothing merged");
    assert_eq!(fs::read(&collide).unwrap(), b"precious local bytes\n");
}

#[test]
fn an_ignored_file_the_merge_writes_is_refused_by_name() {
    let repo = repo_with_gates();
    fs::write(repo.root.join(".gitignore"), "build/\n").unwrap();
    git(&repo.root, &["add", ".gitignore"]);
    git(&repo.root, &["commit", "-m", "test: ignore build output"]);
    let (_change, _wt) = approved_change(
        &repo,
        "takes-ignored",
        "build/output.bin",
        "from the change\n",
    );
    fs::create_dir_all(repo.root.join("build")).unwrap();
    let ignored = repo.root.join("build/output.bin");
    fs::write(&ignored, b"ignored bytes\n").unwrap();
    let old_master = repo.head(&repo.root);

    repo.arc(&repo.root)
        .args(["integrate", "takes-ignored", "--dry-run"])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "untracked or ignored: build/output.bin",
        ));

    assert_eq!(repo.head(&repo.root), old_master, "nothing merged");
    assert_eq!(fs::read(&ignored).unwrap(), b"ignored bytes\n");
}

#[test]
fn merge_through_an_untracked_parent_is_refused_by_name() {
    let repo = repo_with_gates();
    let (_change, _wt) = approved_change(&repo, "nested-write", "a/b.txt", "nested\n");
    let blocker = repo.root.join("a");
    fs::write(&blocker, b"a file where the merge needs a directory\n").unwrap();

    repo.arc(&repo.root)
        .args(["integrate", "nested-write"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("untracked or ignored: a"));

    assert_eq!(
        fs::read(&blocker).unwrap(),
        b"a file where the merge needs a directory\n"
    );
    assert!(!repo.root.join("a/b.txt").exists());
}

#[test]
fn tracked_modifications_refuse_by_their_own_reason() {
    let repo = repo_with_gates();
    let (_change, _wt) = approved_change(&repo, "dirty-target", "feature.txt", "feature\n");
    let old_master = repo.head(&repo.root);

    // An unstaged edit to a tracked file.
    fs::write(repo.root.join("README.md"), "edited\n").unwrap();
    repo.arc(&repo.root)
        .args(["integrate", "dirty-target"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("tracked modifications"))
        .stderr(predicates::str::contains("stash").not());
    git(&repo.root, &["checkout", "--", "README.md"]);
    // A staged addition is tracked dirt too.
    fs::write(repo.root.join("staged.txt"), "staged\n").unwrap();
    git(&repo.root, &["add", "staged.txt"]);
    repo.arc(&repo.root)
        .args(["integrate", "dirty-target", "--dry-run"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("tracked modifications"));

    assert_eq!(repo.head(&repo.root), old_master, "nothing merged");
}

/// A change opened with `begin --no-worktree` from a clean checkout on its
/// target: the checkout itself is the change's worktree.
fn in_place_change(repo: &Repo, slug: &str) -> String {
    let change_id = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        slug,
        "--no-worktree",
    ])));
    repo.commit(&repo.root, &format!("{slug}.txt"), "in place\n", "feat");
    stdout(repo.arc(&repo.root).args(["snapshot", slug]));
    repo.arc(&repo.root)
        .args(["verify", slug, "--gate", "smoke"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["review", slug, "--verdict", "approved"])
        .assert()
        .success();
    change_id
}

#[test]
fn a_no_worktree_change_merges_in_its_own_checkout() {
    let repo = repo_with_gates();
    fs::write(repo.root.join(".gitignore"), "ignored.bin\n").unwrap();
    git(&repo.root, &["add", ".gitignore"]);
    git(&repo.root, &["commit", "-m", "test: ignore local output"]);
    let change_id = in_place_change(&repo, "stranded-in-place");
    assert_eq!(
        git_out(&repo.root, &["rev-parse", "--abbrev-ref", "HEAD"]),
        "arc/stranded-in-place"
    );
    let old_master = git_out(&repo.root, &["rev-parse", "master"]);
    let approved_head = repo.head(&repo.root);
    fs::write(repo.root.join("untracked.bin"), "untracked bytes\n").unwrap();
    fs::write(repo.root.join("ignored.bin"), "ignored bytes\n").unwrap();

    let plan = stdout(
        repo.arc(&repo.root)
            .args(["integrate", "stranded-in-place", "--dry-run"]),
    );
    assert!(
        plan.contains("would check out master in")
            && plan.contains(&repo.root.display().to_string()),
        "the plan reports the checkout it would take over:\n{plan}"
    );

    repo.arc(&repo.root)
        .args(["integrate", "stranded-in-place"])
        .assert()
        .success();
    assert_eq!(
        git_out(&repo.root, &["rev-parse", "--abbrev-ref", "HEAD"]),
        "master",
        "the checkout is left on the target, as it stood before begin"
    );
    assert_eq!(
        fs::read_to_string(repo.root.join("untracked.bin")).unwrap(),
        "untracked bytes\n"
    );
    assert_eq!(
        fs::read_to_string(repo.root.join("ignored.bin")).unwrap(),
        "ignored bytes\n"
    );
    let merged = repo.head(&repo.root);
    assert_eq!(merged, approved_head);
    let parents = git_out(&repo.root, &["rev-list", "--parents", "-n", "1", &merged])
        .split_whitespace()
        .map(str::to_string)
        .collect::<Vec<_>>();
    assert_eq!(parents.len(), 2);
    assert_eq!(parents[1], old_master);
    let status: serde_json::Value = serde_json::from_str(&stdout(
        repo.arc(&repo.root).args(["status", &change_id, "--json"]),
    ))
    .unwrap();
    assert_eq!(status["state"], "closed");
}

#[test]
fn a_dirty_no_worktree_checkout_keeps_the_refusal() {
    let repo = repo_with_gates();
    let _change_id = in_place_change(&repo, "stranded-dirty");
    let old_master = git_out(&repo.root, &["rev-parse", "master"]);
    fs::write(repo.root.join("README.md"), "edited in place\n").unwrap();

    repo.arc(&repo.root)
        .args(["integrate", "stranded-dirty"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("tracked modifications"));
    assert_eq!(
        git_out(&repo.root, &["rev-parse", "--abbrev-ref", "HEAD"]),
        "arc/stranded-dirty",
        "the refused checkout is left alone"
    );
    assert_eq!(git_out(&repo.root, &["rev-parse", "master"]), old_master);
}

#[test]
fn a_change_with_no_checkout_keeps_the_missing_worktree_refusal() {
    let repo = Repo::new();
    git(
        &repo.root,
        &["checkout", "-q", "-b", "arc/stranded-nowhere"],
    );
    repo.commit(&repo.root, "nowhere.txt", "nowhere\n", "feat: nowhere");
    git(&repo.root, &["checkout", "-q", "master"]);
    let change_id = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "stranded-nowhere",
        "--adopt",
        "arc/stranded-nowhere",
    ])));
    stdout(repo.arc(&repo.root).args(["snapshot", &change_id]));
    repo.arc(&repo.root)
        .args(["review", &change_id, "--verdict", "approved"])
        .assert()
        .success();
    // With nobody on master and no recorded checkout, there is nowhere to
    // merge, and the refusal is the one that says so.
    git(&repo.root, &["checkout", "-q", "--detach", "master"]);

    repo.arc(&repo.root)
        .args(["integrate", &change_id])
        .assert()
        .failure()
        .stderr(predicates::str::contains("no worktree has"));
}

/// Invariant I10: integrating when no worktree holds the target branch must
/// refuse rather than switching a linked worktree Arc did not create, or a
/// linked worktree at a recorded path whose owner marker is absent, onto the
/// target branch.
/// Bad state rejected: (1) a change adopted on an externally created linked
/// worktree, or (2) an Arc-created worktree removed and recreated externally
/// at the same path without Arc's owner marker, while the primary checkout
/// stands on a different non-target branch, having that linked worktree taken
/// over and switched onto the target branch.
#[test]
fn integrate_refuses_in_place_takeover_of_linked_worktree_not_created_by_arc() {
    let repo = Repo::new();
    let master_before = git_out(&repo.root, &["rev-parse", "master"]);
    let linked = repo.home.join("linked-external");
    git(
        &repo.root,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "external-topic",
            linked.to_str().unwrap(),
            "master",
        ],
    );
    repo.commit(&linked, "topic.txt", "topic\n", "feat: external topic");
    let linked_head_before = repo.head(&linked);
    // Primary checkout stands on a non-target branch so no worktree holds master.
    git(&repo.root, &["checkout", "-q", "-b", "other"]);

    let change_id = opened_change_id(&stdout(repo.arc(&linked).args([
        "begin",
        "external-adopt",
        "--adopt",
        "external-topic",
        "--target",
        "master",
        "--no-worktree",
    ])));
    stdout(repo.arc(&linked).args(["snapshot", &change_id]));
    repo.arc(&linked)
        .args(["review", &change_id, "--verdict", "approved"])
        .assert()
        .success();

    repo.arc(&repo.root)
        .args(["integrate", &change_id])
        .assert()
        .failure()
        .stderr(predicates::str::contains("no worktree has"));
    assert_eq!(
        git_out(&linked, &["rev-parse", "--abbrev-ref", "HEAD"]),
        "external-topic",
        "external linked worktree must stay on its branch"
    );
    assert_eq!(
        repo.head(&linked),
        linked_head_before,
        "external linked worktree HEAD must stay unchanged"
    );
    assert_eq!(
        git_out(&repo.root, &["rev-parse", "master"]),
        master_before,
        "target branch must stay unchanged"
    );

    // Case 2: an Arc-created worktree removed and recreated externally at the
    // same path loses its owner marker and must also refuse takeover.
    let recreated_repo = repo_with_gates();
    let recreated_master_before = git_out(&recreated_repo.root, &["rev-parse", "master"]);
    let (arc_change_id, arc_wt) = approved_change(
        &recreated_repo,
        "recreated-path",
        "recreated.txt",
        "recreated\n",
    );
    let arc_branch = git_out(&arc_wt, &["rev-parse", "--abbrev-ref", "HEAD"]);
    let arc_head_before = recreated_repo.head(&arc_wt);
    git(&recreated_repo.root, &["checkout", "-q", "-b", "parking"]);
    git(
        &recreated_repo.root,
        &["worktree", "remove", "--force", arc_wt.to_str().unwrap()],
    );
    git(
        &recreated_repo.root,
        &[
            "worktree",
            "add",
            "-q",
            arc_wt.to_str().unwrap(),
            &arc_branch,
        ],
    );

    recreated_repo
        .arc(&recreated_repo.root)
        .args(["integrate", &arc_change_id])
        .assert()
        .failure()
        .stderr(predicates::str::contains("no worktree has"));
    assert_eq!(
        git_out(&arc_wt, &["rev-parse", "--abbrev-ref", "HEAD"]),
        arc_branch,
        "externally recreated linked worktree must stay on its branch"
    );
    assert_eq!(
        recreated_repo.head(&arc_wt),
        arc_head_before,
        "externally recreated linked worktree HEAD must stay unchanged"
    );
    assert_eq!(
        git_out(&recreated_repo.root, &["rev-parse", "master"]),
        recreated_master_before,
        "target branch must stay unchanged when owner marker is missing"
    );
}

#[test]
fn the_switch_onto_the_target_does_not_overwrite_an_ignored_file() {
    let repo = repo_with_gates();
    repo.commit(
        &repo.root,
        "kept.txt",
        "tracked on the target\n",
        "test: add kept.txt",
    );
    let change_id = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "stranded-guard",
        "--no-worktree",
    ])));
    git(&repo.root, &["rm", "-q", "kept.txt"]);
    git(&repo.root, &["commit", "-qm", "feat: drop kept"]);
    stdout(repo.arc(&repo.root).args(["snapshot", "stranded-guard"]));
    repo.arc(&repo.root)
        .args(["verify", "stranded-guard", "--gate", "smoke"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["review", "stranded-guard", "--verdict", "approved"])
        .assert()
        .success();
    // The checkout ignores a local file exactly where the switch onto the
    // target would write the target's copy. Git checkout would overwrite it
    // without a word.
    let exclude = repo.root.join(".git/info/exclude");
    let mut text = fs::read_to_string(&exclude).unwrap_or_default();
    text.push_str("kept.txt\n");
    fs::write(&exclude, text).unwrap();
    fs::write(repo.root.join("kept.txt"), b"local ignored bytes\n").unwrap();
    let before = git_out(&repo.root, &["rev-parse", "master"]);

    repo.arc(&repo.root)
        .args(["integrate", "stranded-guard", "--dry-run"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("kept.txt"));
    repo.arc(&repo.root)
        .args(["integrate", "stranded-guard"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("kept.txt"));
    assert_eq!(
        fs::read(repo.root.join("kept.txt")).unwrap(),
        b"local ignored bytes\n"
    );
    assert_eq!(git_out(&repo.root, &["rev-parse", "master"]), before);
    assert_eq!(
        git_out(&repo.root, &["rev-parse", "--abbrev-ref", "HEAD"]),
        "arc/stranded-guard"
    );
    assert!(!events(&repo, &change_id)
        .iter()
        .any(|event| event["event_type"] == "change-integrated"));
}

/// A change in a repository that declares no gate: approval is the only
/// evidence its profile can carry, because nothing was ever evaluated.
fn ungated_change(repo: &Repo, slug: &str) -> String {
    let change_id = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        slug,
        "--no-worktree",
    ])));
    repo.commit(&repo.root, &format!("{slug}.txt"), "content\n", "feat");
    stdout(repo.arc(&repo.root).args(["snapshot", slug]));
    change_id
}

fn approve(repo: &Repo, change_id: &str) {
    repo.arc(&repo.root)
        .args(["review", change_id, "--verdict", "approved"])
        .assert()
        .success();
}

fn output_of(assertion: &assert_cmd::assert::Assert) -> String {
    String::from_utf8_lossy(&assertion.get_output().stdout).into_owned()
}

#[test]
fn done_without_declared_gates_reports_the_check_state() {
    let repo = Repo::new();
    let change_id = ungated_change(&repo, "ungated-done");

    // The first `done` snapshots and prints where the change actually
    // stands, rather than dying on the missing declaration.
    let assertion = repo
        .arc(&repo.root)
        .args(["done", "ungated-done"])
        .assert()
        .code(3);
    let out = output_of(&assertion);
    assert!(
        out.contains("no gates declared for profile local; nothing was run"),
        "{out}"
    );
    assert!(out.contains("missing or stale approval"), "{out}");

    approve(&repo, &change_id);
    let assertion = repo
        .arc(&repo.root)
        .args(["done", "ungated-done"])
        .assert()
        .success();
    let out = output_of(&assertion);
    assert!(
        out.contains("no gates declared for profile local"),
        "done says no gate exists:\n{out}"
    );
    assert!(
        !out.contains("all integration gates pass"),
        "done must not report gates passing where none exist:\n{out}"
    );
}

#[test]
fn check_and_show_name_the_missing_gate_rather_than_gates_passing() {
    let repo = Repo::new();
    let change_id = ungated_change(&repo, "ungated-check");
    approve(&repo, &change_id);

    let assertion = repo
        .arc(&repo.root)
        .args(["check", "ungated-check"])
        .assert()
        .success();
    let out = output_of(&assertion);
    assert!(
        out.contains("ready: no gates declared for profile local"),
        "{out}"
    );
    assert!(!out.contains("all integration gates pass"), "{out}");
    let status: serde_json::Value = serde_json::from_str(&stdout(
        repo.arc(&repo.root).args(["status", "ungated-check"]),
    ))
    .unwrap();
    assert_eq!(
        status["ready_reason"],
        "no gates declared for profile local"
    );

    let assertion = repo
        .arc(&repo.root)
        .args(["check", "ungated-check", "--explain"])
        .assert()
        .success();
    let out = output_of(&assertion);
    assert!(out.contains("no gates declared for profile local"), "{out}");
    assert!(!out.contains("required gates green"), "{out}");

    let assertion = repo
        .arc(&repo.root)
        .args(["show", &change_id])
        .assert()
        .success();
    let out = output_of(&assertion);
    assert!(out.contains("none declared for profile local"), "{out}");
}

#[test]
fn verify_against_without_declared_gates_still_refuses_and_integrate_lands() {
    let repo = Repo::new();
    let change_id = ungated_change(&repo, "ungated-keep");
    approve(&repo, &change_id);
    let old_master = git_out(&repo.root, &["rev-parse", "master"]);
    let before = events(&repo, &change_id).len();

    repo.arc(&repo.root)
        .args(["verify", "ungated-keep", "--against", "master"])
        .assert()
        .success()
        .stdout(predicates::str::contains(
            "no gates declared for profile local; nothing was run (use `arc verify --command <cmd>` to record ad hoc verification)",
        ));
    assert_eq!(events(&repo, &change_id).len(), before);

    repo.arc(&repo.root)
        .args(["integrate", "ungated-keep"])
        .assert()
        .success();
    let merged = repo.head(&repo.root);
    let parents = git_out(&repo.root, &["rev-list", "--parents", "-n", "1", &merged])
        .split_whitespace()
        .map(str::to_string)
        .collect::<Vec<_>>();
    assert_eq!(parents.len(), 2);
    assert_eq!(parents[1], old_master);
}

#[test]
fn rebase_without_declared_gates_names_the_missing_gate() {
    let repo = Repo::new();
    ungated_change(&repo, "ungated-rebase");

    // A second change moves the target under the first.
    let mover = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "ungated-mover",
        "--target",
        "master",
    ])));
    let mover_wt = repo.home.join(".worktrees").join("repo-ungated-mover");
    repo.commit(&mover_wt, "mover.txt", "mover\n", "feat: mover");
    stdout(repo.arc(&mover_wt).args(["snapshot", "ungated-mover"]));
    repo.arc(&mover_wt)
        .args(["review", "ungated-mover", "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["integrate", &mover])
        .assert()
        .success();

    let assertion = repo
        .arc(&repo.root)
        .args(["rebase", "ungated-rebase"])
        .assert()
        .success();
    let out = output_of(&assertion);
    assert!(out.contains("no gates declared for profile local"), "{out}");
    assert!(
        !out.contains("every required gate is green at head"),
        "a rebase must not report gates passing where none exist:\n{out}"
    );
}

#[test]
fn a_merged_file_over_an_ignored_directory_is_refused_by_name() {
    let repo = repo_with_gates();
    fs::write(repo.root.join(".gitignore"), "packed/\n").unwrap();
    git(&repo.root, &["add", ".gitignore"]);
    git(&repo.root, &["commit", "-m", "test: ignore packed/"]);
    let (_change, _wt) = approved_change(&repo, "file-over-dir", "packed", "now a file\n");
    fs::create_dir_all(repo.root.join("packed")).unwrap();
    fs::write(repo.root.join("packed/local.bin"), b"local ignored bytes\n").unwrap();

    repo.arc(&repo.root)
        .args(["integrate", "file-over-dir"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("untracked or ignored: packed"));
    assert_eq!(
        fs::read(repo.root.join("packed/local.bin")).unwrap(),
        b"local ignored bytes\n"
    );
}

#[test]
fn cleanup_after_an_already_contained_closure_removes_the_change_checkout() {
    let repo = repo_with_gates();
    let (first_id, _) = approved_change(&repo, "cleanup-first", "first.txt", "first\n");
    repo.arc(&repo.root)
        .args(["integrate", "cleanup-first"])
        .assert()
        .success();
    let target = repo.head(&repo.root);
    let (verify_id, verify_wt) = verification_only(&repo, "cleanup-verify", &target, &[&first_id]);

    let state = json_stdout(repo.arc(&repo.root).args(["show", &verify_id, "--json"]));
    assert_eq!(state["worktree_created"], true);
    repo.arc(&repo.root)
        .args(["integrate", &verify_id, "--cleanup"])
        .assert()
        .success();
    assert!(
        !verify_wt.exists(),
        "the contained change's checkout is removed"
    );
    assert!(git_out(&repo.root, &["branch", "--list", "arc/cleanup-verify"]).is_empty());
}

#[test]
fn cleanup_after_a_take_over_keeps_the_checkout_and_drops_the_branch() {
    let repo = repo_with_gates();
    let _change = in_place_change(&repo, "stranded-cleanup");
    let state = json_stdout(
        repo.arc(&repo.root)
            .args(["show", "stranded-cleanup", "--json"]),
    );
    assert_eq!(state["worktree_created"], false);

    repo.arc(&repo.root)
        .args(["integrate", "stranded-cleanup", "--cleanup"])
        .assert()
        .success();
    assert!(
        repo.root.exists(),
        "the repository checkout is never removed"
    );
    assert_eq!(
        git_out(&repo.root, &["rev-parse", "--abbrev-ref", "HEAD"]),
        "master"
    );
    assert!(git_out(&repo.root, &["branch", "--list", "arc/stranded-cleanup"]).is_empty());
    assert!(repo.root.join("stranded-cleanup.txt").exists());
}

/// A closed change answers for the head its closure recorded. Neither a
/// branch deleted on integration nor a target that moved on afterwards
/// changes what shipped or the evidence it shipped on.
#[test]
fn a_closed_change_reports_the_head_it_shipped_after_its_branch_is_deleted() {
    let repo = repo_with_gates();
    let (change_id, worktree) = approved_change(&repo, "shipped-head", "shipped.txt", "shipped\n");
    let shipped = repo.head(&worktree);
    repo.arc(&repo.root)
        .args(["integrate", "shipped-head", "--cleanup"])
        .assert()
        .success();
    assert!(git_out(&repo.root, &["branch", "--list", "arc/shipped-head"]).is_empty());
    fs::write(repo.root.join("later.txt"), "later\n").unwrap();
    git(&repo.root, &["add", "later.txt"]);
    git(
        &repo.root,
        &["commit", "-m", "feat: later work on the target"],
    );

    let show = stdout(repo.arc(&repo.root).args(["show", "shipped-head"]));
    assert!(
        show.contains("Worktree state: head matches shipped patchset ps-01"),
        "{show}"
    );
    assert!(show.contains("green at head"), "{show}");
    assert!(!show.contains("NOT green at head"), "{show}");

    let status: serde_json::Value = serde_json::from_str(&stdout(
        repo.arc(&repo.root).args(["status", &change_id, "--json"]),
    ))
    .unwrap();
    assert_eq!(status["state"], "closed", "{status}");
    assert_eq!(status["current_head"], shipped.as_str(), "{status}");
    assert_eq!(status["head_matches_latest_patchset"], true, "{status}");
    assert_eq!(status["gates"][0]["green_at_head"], true, "{status}");
    assert_eq!(
        status["blockers"],
        serde_json::json!(["closed"]),
        "{status}"
    );
}

/// A closed change answers to the declarations it closed under. A gate the
/// target declares afterwards is not owed by work that already shipped, and
/// declarations the target breaks afterwards cannot make its report fail.
#[test]
fn a_closed_change_reports_the_declarations_it_closed_under() {
    let repo = repo_with_gates();
    let (change_id, worktree) = approved_change(&repo, "shipped-gates", "gated.txt", "gated\n");
    repo.arc(&repo.root)
        .args(["integrate", "shipped-gates"])
        .assert()
        .success();
    fs::write(
        repo.root.join(".arc/gates.toml"),
        "[gates.smoke]\ncommand = \"test -f README.md\"\n\n[gates.later]\ncommand = \"true\"\n",
    )
    .unwrap();
    git(&repo.root, &["commit", "-am", "test: require a later gate"]);

    let status = json_stdout(repo.arc(&repo.root).args(["status", &change_id, "--json"]));
    let recorded: Vec<&String> = status["closure"]["authorization"]["gates"]
        .as_object()
        .expect("a guarded closure records the gates it consumed")
        .keys()
        .collect();
    let reported: Vec<&str> = status["gates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|gate| gate["name"].as_str().unwrap())
        .collect();
    assert_eq!(recorded, ["smoke"], "{status}");
    assert_eq!(reported, ["smoke"], "{status}");
    assert_eq!(status["gates"][0]["green_at_head"], true, "{status}");
    assert_eq!(
        status["blockers"],
        serde_json::json!(["closed"]),
        "{status}"
    );
    let show = stdout(repo.arc(&repo.root).args(["show", "shipped-gates"]));
    assert!(!show.contains("later"), "{show}");

    fs::write(repo.root.join(".arc/gates.toml"), "[gates.smoke\n").unwrap();
    fs::write(repo.root.join(".arc/policy.toml"), "[policy\n").unwrap();
    git(&repo.root, &["add", ".arc"]);
    git(
        &repo.root,
        &["commit", "-m", "test: break the declarations"],
    );
    let status = json_stdout(repo.arc(&worktree).args(["status", &change_id, "--json"]));
    assert_eq!(status["gates"][0]["green_at_head"], true, "{status}");
    repo.arc(&worktree)
        .args(["show", "shipped-gates"])
        .assert()
        .success();
}

/// The target checkout's own broken policy cannot fail a closed change's
/// report run from that checkout, because reporting never parses the append
/// policy. Recording anything there still parses it, and refuses.
#[test]
fn a_closed_change_reports_from_a_target_whose_policy_is_broken() {
    let repo = repo_with_gates();
    let (change_id, worktree) = approved_change(&repo, "shipped-policy", "policy.txt", "p\n");
    repo.arc(&worktree)
        .args([
            "debt",
            "shipped-policy",
            "--reason",
            "no second actor reachable",
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["integrate", "shipped-policy"])
        .assert()
        .success();
    fs::write(repo.root.join(".arc/policy.toml"), "[policy\n").unwrap();
    git(&repo.root, &["add", ".arc/policy.toml"]);
    git(&repo.root, &["commit", "-m", "test: break the policy"]);

    let status = json_stdout(repo.arc(&repo.root).args(["status", &change_id, "--json"]));
    assert_eq!(status["state"], "closed", "{status}");
    assert_eq!(status["gates"][0]["green_at_head"], true, "{status}");
    repo.arc(&repo.root)
        .args(["show", "shipped-policy"])
        .assert()
        .success();
    let check = json_stdout_any_status(repo.arc(&repo.root).args(["check", &change_id, "--json"]));
    assert_eq!(check["ready"], false, "{check}");
    assert_eq!(check["blockers"][0]["blocker"], "closed", "{check}");
    let advisories = check["advisories"].to_string();
    assert!(advisories.contains("debt-summary"), "{check}");
    for report in ["explain", "findings", "log"] {
        repo.arc(&repo.root)
            .args([report, "shipped-policy"])
            .assert()
            .success();
    }

    let refused = repo
        .arc(&repo.root)
        .args(["begin", "after-broken-policy", "--no-worktree"])
        .output()
        .unwrap();
    assert!(!refused.status.success());
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("policy.toml"), "{stderr}");
    let listed = stdout(repo.arc(&worktree).args(["list"]));
    assert!(!listed.contains("after-broken-policy"), "{listed}");
}

/// Every command that records nothing reads the ledger without the append
/// policy, so the target checkout's broken policy fails none of them: the
/// tagged and aggregate views as much as a single change's report.
#[test]
fn reports_over_many_changes_read_past_a_broken_policy() {
    let repo = repo_with_gates();
    let (change_id, _worktree) = approved_change(&repo, "tagged-shipped", "tagged.txt", "t\n");
    repo.arc(&repo.root)
        .args(["integrate", "tagged-shipped"])
        .assert()
        .success();
    fs::write(repo.root.join(".arc/policy.toml"), "[policy\n").unwrap();
    git(&repo.root, &["add", ".arc/policy.toml"]);
    git(&repo.root, &["commit", "-m", "test: break the policy"]);

    let shown = stdout(repo.arc(&repo.root).args(["show", "--tag", "series"]));
    assert!(shown.contains(&change_id), "{shown}");
    let checked = stdout(repo.arc(&repo.root).args(["check", "--tag", "series"]));
    assert!(
        checked.contains(&format!("{change_id}: integrated")),
        "{checked}"
    );
    let listed = stdout(repo.arc(&repo.root).args(["list"]));
    assert!(listed.contains(&change_id), "{listed}");
    let queried = stdout(repo.arc(&repo.root).args(["query", "--tag", "series"]));
    assert!(queried.contains(&change_id), "{queried}");
    let blockers = json_stdout(repo.arc(&repo.root).args(["blocker-status", &change_id]));
    assert_eq!(blockers["blocked"], false, "{blockers}");
    repo.arc(&repo.root)
        .args(["is-blocked", &change_id])
        .assert()
        .success();
    repo.arc(&repo.root).args(["inbox"]).assert().success();
}

fn closed_earlier_patchset_fixture() -> (Repo, String) {
    let repo = repo_with_gates();
    stdout(repo.arc(&repo.root).args(["begin", "earlier-shipped"]));
    let worktree = repo.home.join(".worktrees").join("repo-earlier-shipped");
    repo.commit(&worktree, "first.txt", "first\n", "feat: first");
    stdout(repo.arc(&worktree).args(["snapshot", "earlier-shipped"]));
    let shipped = repo.head(&worktree);
    repo.commit(&worktree, "second.txt", "second\n", "feat: second");
    stdout(repo.arc(&worktree).args(["snapshot", "earlier-shipped"]));
    git(
        &repo.root,
        &[
            "merge",
            "--no-ff",
            "--no-edit",
            "-m",
            "external merge",
            &shipped,
        ],
    );
    let merge = repo.head(&repo.root);
    repo.arc(&repo.root)
        .args([
            "close",
            "earlier-shipped",
            "--assert-integrated",
            &merge,
            "--patchset",
            "ps-01",
        ])
        .assert()
        .success();

    (repo, shipped)
}

#[test]
fn closed_earlier_patchset_show_names_the_shipped_patchset() {
    let (repo, _) = closed_earlier_patchset_fixture();
    let show = stdout(repo.arc(&repo.root).args(["show", "earlier-shipped"]));
    assert!(
        show.contains("Worktree state: head matches shipped patchset ps-01"),
        "{show}"
    );
}

/// Replaying a closed change answers for the head its closure recorded, as
/// the live report does: an asserted integration that shipped an earlier
/// patchset is judged at that patchset's head, not at a later one.
#[test]
fn a_replayed_closure_reports_the_head_it_recorded() {
    let (repo, shipped) = closed_earlier_patchset_fixture();

    let live = json_stdout(
        repo.arc(&repo.root)
            .args(["status", "earlier-shipped", "--json"]),
    );
    assert_eq!(live["current_head"], shipped.as_str(), "{live}");
    assert_eq!(live["latest_patchset"]["id"], "ps-02", "{live}");
    assert_eq!(live["head_matches_latest_patchset"], false, "{live}");
    assert_eq!(live["comparison_patchset"], "ps-01", "{live}");
    assert_eq!(live["head_matches_comparison_patchset"], true, "{live}");
    let closure = live["closure"]["event_id"].as_str().unwrap().to_string();
    let replayed = json_stdout(repo.arc(&repo.root).args([
        "status",
        "earlier-shipped",
        "--at",
        &closure,
        "--json",
    ]));
    assert_eq!(replayed["current_head"], shipped.as_str(), "{replayed}");
    assert_eq!(
        replayed["head_matches_latest_patchset"], live["head_matches_latest_patchset"],
        "{replayed}"
    );

    let worktree_state = |show: &str| {
        show.lines()
            .find(|line| line.starts_with("- Worktree state:"))
            .map(str::to_owned)
    };
    let live_show = stdout(repo.arc(&repo.root).args(["show", "earlier-shipped"]));
    let replayed_show =
        stdout(
            repo.arc(&repo.root)
                .args(["show", "earlier-shipped", "--at", &closure]),
        );
    assert!(
        live_show.contains("Worktree state: head matches shipped patchset ps-01"),
        "{live_show}"
    );
    assert_eq!(replayed["comparison_patchset"], "ps-01", "{replayed}");
    assert_eq!(
        replayed["head_matches_comparison_patchset"], true,
        "{replayed}"
    );
    assert_eq!(
        worktree_state(&replayed_show),
        worktree_state(&live_show),
        "{replayed_show}"
    );
}

/// The plan the dry run prints is the one the merge carries out: the basis
/// the integration event records, at the target revision the plan names.
#[test]
fn dry_run_json_prints_the_integration_plan() {
    let repo = repo_with_gates();
    let (change_id, worktree) = approved_change(&repo, "plan-json", "plan.txt", "plan\n");
    let target = repo.head(&repo.root);
    let head = repo.head(&worktree);

    let out = stdout(
        repo.arc(&repo.root)
            .args(["integrate", "plan-json", "--dry-run", "--json"]),
    );
    let plan: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(plan["schema"], "arc-integration-plan/1", "{plan}");
    assert_eq!(plan["change_id"], change_id.as_str());
    assert_eq!(plan["records"], "change-integrated");
    assert_eq!(plan["target"], "master");
    assert_eq!(plan["target_revision"], target.as_str());
    assert_eq!(plan["approved_head"], head.as_str());
    assert_eq!(plan["merge_commit"], false);
    assert_eq!(plan["shape"], "fast-forward");
    assert!(plan["evaluated_tree"].is_string(), "{plan}");
    assert!(plan["authorization"]["gate_evidence"]["smoke"].is_string());
    assert_eq!(repo.head(&repo.root), target, "a dry run merges nothing");

    // A queue has no single plan to print.
    repo.arc(&repo.root)
        .args(["integrate", "plan-json", "plan-json", "--dry-run", "--json"])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "only valid when integrating one change",
        ));

    stdout(repo.arc(&repo.root).args(["integrate", "plan-json"]));
    let event = events(&repo, &change_id)
        .into_iter()
        .find(|event| event["event_type"] == "change-integrated")
        .expect("the change integrates");
    assert_eq!(event["authorization"], plan["authorization"]);
    assert_eq!(event["target_before"], plan["target_revision"]);
    assert_eq!(event["source_head"], plan["approved_head"]);
    assert_eq!(event["source_patchset_id"], plan["approved_patchset_id"]);
}

/// A target moved after the dry run is named beside the fresh decision and
/// never changes it: a change it leaves ready still lands, with a warning,
/// and one it makes unready is refused by its ordinary blocker.
#[test]
fn expected_basis_names_what_moved() {
    let repo = repo_with_gates();
    approved_change(&repo, "moves-steady", "steady.txt", "steady\n");
    let dry_run = |slug: &str| {
        let path = repo.root.join(format!("../{slug}-plan.json"));
        fs::write(
            &path,
            stdout(repo.arc(&repo.root).args([
                "integrate",
                "--shape",
                "no-ff",
                slug,
                "--dry-run",
                "--json",
            ])),
        )
        .unwrap();
        path
    };

    // An unchanged basis adds nothing.
    let steady_plan = dry_run("moves-steady");
    let steady = repo
        .arc(&repo.root)
        .args([
            "integrate",
            "--shape",
            "no-ff",
            "moves-steady",
            "--expect-basis",
        ])
        .arg(&steady_plan)
        .assert()
        .success();
    let stderr = String::from_utf8_lossy(&steady.get_output().stderr).to_string();
    assert!(!stderr.contains("you checked"), "{stderr}");

    approved_change(&repo, "moves-ready", "ready.txt", "ready\n");
    approved_change(&repo, "moves-unready", "unready.txt", "unready\n");
    let ready_plan = dry_run("moves-ready");
    let unready_plan = dry_run("moves-unready");
    let checked = repo.head(&repo.root);

    // An empty commit moves the target without moving the tree any merge
    // would ship, so the ready change stays ready.
    git(
        &repo.root,
        &["commit", "--allow-empty", "-m", "chore: move the target"],
    );
    let moved = repo.head(&repo.root);
    let landed = repo
        .arc(&repo.root)
        .args([
            "integrate",
            "--shape",
            "no-ff",
            "moves-ready",
            "--expect-basis",
        ])
        .arg(&ready_plan)
        .assert()
        .success();
    let stderr = String::from_utf8_lossy(&landed.get_output().stderr).to_string();
    assert!(
        stderr.contains(&format!(
            "warning: the target you checked moved from {checked} to {moved}"
        )),
        "{stderr}"
    );
    assert!(output_of(&landed).contains("integrated: "));

    // The merge moved the target again, onto a tree the other change's gates
    // never ran against: the fresh decision refuses, and the refusal names
    // the move beside its blocker.
    let now = repo.head(&repo.root);
    let refused = repo
        .arc(&repo.root)
        .args([
            "integrate",
            "--shape",
            "no-ff",
            "moves-unready",
            "--expect-basis",
        ])
        .arg(&unready_plan)
        .assert()
        .code(14);
    let stderr = String::from_utf8_lossy(&refused.get_output().stderr).to_string();
    assert!(stderr.contains("merged tree"), "{stderr}");
    assert!(
        stderr.contains(&format!(
            "the target you checked moved from {checked} to {now}"
        )),
        "{stderr}"
    );
    assert!(!stderr.contains("warning:"), "{stderr}");
    assert_eq!(repo.head(&repo.root), now, "nothing merged");

    // A plan for another change is refused rather than compared.
    repo.arc(&repo.root)
        .args([
            "integrate",
            "--shape",
            "no-ff",
            "moves-unready",
            "--expect-basis",
        ])
        .arg(&ready_plan)
        .assert()
        .failure()
        .stderr(predicates::str::contains("the expected basis describes"));
}

/// Claim: a gate's `binds` is part of the declaration basis a dry-run plan
/// records, so `--expect-basis` names a binding changed since the plan, and
/// the plan carries `binds` only for a commit-bound gate.
/// Rejects: a basis that leaves `binds` out, which lets the binding change
/// between the dry run and the integration without anything naming it.
#[test]
fn expected_basis_names_a_changed_gate_binding() {
    let repo = repo_with_gates();
    let operator = |binds: &str| {
        repo.declare_gates_locally(&format!(
            "[gates.smoke]\ncommand = \"test -f README.md\"\n{binds}"
        ))
    };
    operator("");
    approved_change(&repo, "rebinds", "rebinds.txt", "rebinds\n");
    let plan_path = repo.root.join("../rebinds-plan.json");
    let plan_text = stdout(repo.arc(&repo.root).args([
        "integrate",
        "--shape",
        "no-ff",
        "rebinds",
        "--dry-run",
        "--json",
    ]));
    let plan: serde_json::Value = serde_json::from_str(&plan_text).unwrap();
    assert_eq!(plan["schema"], "arc-integration-plan/1");
    assert!(
        plan["authorization"]["gates"]["smoke"]
            .get("binds")
            .is_none(),
        "a tree-bound gate carries no binding: {plan}"
    );
    fs::write(&plan_path, plan_text).unwrap();

    operator("binds = \"commit\"\n");
    let rebound: serde_json::Value = json_stdout(repo.arc(&repo.root).args([
        "integrate",
        "--shape",
        "no-ff",
        "rebinds",
        "--dry-run",
        "--json",
    ]));
    let landed = repo
        .arc(&repo.root)
        .args(["integrate", "--shape", "no-ff", "rebinds", "--expect-basis"])
        .arg(&plan_path)
        .assert()
        .success();
    let stderr = String::from_utf8_lossy(&landed.get_output().stderr).to_string();
    assert!(
        stderr.contains("warning: the gate declarations you checked changed: smoke"),
        "a changed binding went unnamed: {stderr}"
    );
    assert_eq!(
        rebound["authorization"]["gates"]["smoke"]["binds"], "commit",
        "{rebound}"
    );
}

/// A change whose only reviewer left a comment-only verdict: green, and
/// refused for want of an approval.
fn comment_only_change(repo: &Repo, slug: &str) -> PathBuf {
    stdout(repo.arc(&repo.root).args(["begin", slug]));
    let worktree = repo.home.join(".worktrees").join(format!("repo-{slug}"));
    repo.commit(&worktree, "work.txt", "work\n", "feat: work");
    stdout(repo.arc(&worktree).args(["snapshot", slug]));
    repo.arc(&worktree)
        .args(["verify", slug, "--gate", "smoke"])
        .assert()
        .success();
    repo.arc(&worktree)
        .env("ARC_ACTOR", "Reviewer")
        .args(["review", slug, "--verdict", "comment-only"])
        .assert()
        .success();
    worktree
}

/// A refusal says why on its first line, and every blocker precedes the next
/// step: a reader who keeps only the headline, or filters for the next step,
/// still learns what stands in the way.
#[test]
fn a_refused_integration_leads_with_its_blocker() {
    let repo = repo_with_gates();
    comment_only_change(&repo, "refused");

    let out = repo
        .arc(&repo.root)
        .args(["integrate", "refused"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    let refusal = String::from_utf8_lossy(&out.stderr);
    let headline = refusal.lines().next().unwrap_or_default();
    assert!(
        headline.starts_with("Cannot integrate refused-"),
        "{refusal}"
    );
    assert!(
        headline.ends_with(": missing or stale approval"),
        "{refusal}"
    );
    let blocker = refusal.find("Blocker 1: missing or stale approval");
    let next_step = refusal.find("Next step:");
    assert!(
        blocker.is_some() && next_step.is_some() && blocker < next_step,
        "{refusal}"
    );
}

/// `check` reports what blocks before anything that never blocks, however
/// many lines the advisories run to.
#[test]
fn check_prints_its_blockers_before_its_advisories() {
    let repo = repo_with_gates();
    stdout(repo.arc(&repo.root).args(["begin", "owed"]));
    let owed = repo.home.join(".worktrees").join("repo-owed");
    repo.commit(&owed, "work.txt", "owed\n", "feat: owed");
    stdout(repo.arc(&owed).args(["snapshot", "owed"]));
    repo.arc(&owed)
        .args(["verify", "owed", "--gate", "smoke"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["integrate", "owed", "--debt", "nobody read it"])
        .assert()
        .success();
    let worktree = comment_only_change(&repo, "touching");

    let out = repo
        .arc(&worktree)
        .args(["check", "touching"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    let report = String::from_utf8_lossy(&out.stdout);
    assert!(report.starts_with("Cannot integrate touching-"), "{report}");
    let blocker = report.find("Blocker 1: missing or stale approval");
    let advisory = report.find("debt-touched:");
    assert!(
        blocker.is_some() && advisory.is_some() && blocker < advisory,
        "{report}"
    );
}

/// What `check` and a refused `integrate` print as the next step for `change`,
/// after asserting that `status --json` still carries the bare code.
fn printed_next_step(repo: &Repo, change: &str, code: &str) -> (String, String) {
    let status = json_stdout(repo.arc(&repo.root).args(["status", change]));
    assert_eq!(status["next_action"], code, "{status}");
    let next_step = |text: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix("Next step: "))
            .unwrap_or_else(|| panic!("no next step in:\n{text}"))
            .to_string()
    };
    let check = repo
        .arc(&repo.root)
        .args(["check", change])
        .output()
        .unwrap();
    assert!(!check.status.success());
    let integrate = repo
        .arc(&repo.root)
        .args(["integrate", change])
        .output()
        .unwrap();
    assert!(!integrate.status.success());
    (
        next_step(&String::from_utf8_lossy(&check.stdout)),
        next_step(&String::from_utf8_lossy(&integrate.stderr)),
    )
}

/// `Next step:` is a command the reader can run with the change filled in,
/// followed by the code it renders; `check` and a refused `integrate` print
/// the same line.
#[test]
fn next_step_prints_a_command_the_reader_can_run() {
    let repo = repo_with_gates();
    let change = opened_change_id(&stdout(repo.arc(&repo.root).args(["begin", "steps"])));
    let worktree = repo.home.join(".worktrees").join("repo-steps");
    repo.commit(&worktree, "work.txt", "work\n", "feat: work");
    stdout(repo.arc(&worktree).args(["snapshot", "steps"]));

    let (check, refusal) = printed_next_step(&repo, &change, "run_gate:smoke");
    assert_eq!(
        check,
        format!("arc verify {change} --gate smoke (run_gate:smoke)")
    );
    assert_eq!(refusal, check);

    repo.arc(&worktree)
        .args(["verify", "steps", "--gate", "smoke"])
        .assert()
        .success();
    let (check, refusal) = printed_next_step(&repo, &change, "declare_debt");
    assert_eq!(
        check,
        format!(
            "arc debt {change} --reason \"<what was read and what review is owed>\" (declare_debt)"
        )
    );
    assert_eq!(refusal, check);

    repo.arc(&worktree)
        .env("ARC_ACTOR", "Reviewer")
        .args(["review", "steps", "--verdict", "comment-only"])
        .assert()
        .success();
    let (check, refusal) = printed_next_step(&repo, &change, "comment-only");
    assert_eq!(
        check,
        format!(
            "address the comment-only verdict, record any new commits with arc snapshot {change}, then ask for a fresh verdict: arc review {change} --verdict <verdict> (comment-only)"
        )
    );
    assert_eq!(refusal, check);
}

/// A change policy will not let its author approve names the review it owes
/// and who must give it.
#[test]
fn next_step_names_the_review_a_required_review_owes() {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/policy.toml"),
        "[policy]\nforbid_self_approval = true\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/policy.toml"]);
    git(&repo.root, &["commit", "-m", "policy"]);
    let change = opened_change_id(&stdout(repo.arc(&repo.root).args(["begin", "owed"])));
    let worktree = repo.home.join(".worktrees").join("repo-owed");
    repo.commit(&worktree, "work.txt", "work\n", "feat: work");
    stdout(repo.arc(&worktree).args(["snapshot", "owed"]));

    let (check, refusal) = printed_next_step(&repo, &change, "request_review");
    assert_eq!(
        check,
        format!(
            "ask a reviewer independent of the contributors to run: arc review {change} --verdict <verdict> (request_review)"
        )
    );
    assert_eq!(refusal, check);
    let status = stdout(repo.arc(&repo.root).args(["show", &change]));
    assert!(
        status.contains(&format!("- Next step: {check}")),
        "{status}"
    );
}

fn retention_read_failure_after_merge(operation: &str, queue: bool) {
    use std::os::unix::fs::PermissionsExt;

    let repo = repo_with_gates();
    let (id, _) = approved_change(&repo, "retention-read", "feature.txt", "feature\n");
    if queue {
        approved_change(&repo, "retention-next", "next.txt", "next\n");
    }
    let before = repo.head(&repo.root);
    let pins = git_out(&repo.root, &["for-each-ref", "refs/arc/"]);
    let real_git =
        String::from_utf8(Command::new("which").arg("git").output().unwrap().stdout).unwrap();
    let bin = repo.home.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let wrapper = bin.join("git");
    fs::write(
        &wrapper,
        format!(
            r#"#!/bin/sh
if [ "$('{git}' rev-parse master)" != '{before}' ]; then
    case "$*" in
        {operation}) echo 'injected retention read failure' >&2; exit 1 ;;
    esac
fi
exec '{git}' "$@"
"#,
            git = real_git.trim()
        ),
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let mut cmd = repo.arc(&repo.root);
    cmd.args(["integrate", "retention-read"]);
    if queue {
        cmd.args(["--shape", "no-ff", "retention-next"]);
    }
    cmd.env("PATH", path);
    let output = cmd.assert().success().get_output().clone();
    let out = String::from_utf8(output.stdout).unwrap();
    let err = String::from_utf8(output.stderr).unwrap();
    assert!(out.contains("integrated: "), "{out}");
    assert!(out.contains("event: "), "{out}");
    assert!(err.contains("warning:"), "{err}");
    assert!(err.contains(&format!("refs/arc/keep/{id}/")), "{err}");
    assert!(err.contains(&format!("refs/arc/tree/{id}/")), "{err}");
    assert!(err.contains("injected retention read failure"), "{err}");
    assert_ne!(before, repo.head(&repo.root));
    let state = json_stdout(
        repo.arc(&repo.root)
            .args(["status", "retention-read", "--json"]),
    );
    assert_eq!(state["state"], "closed");
    assert_eq!(state["closure"]["outcome"], "integrated");
    assert!(out.contains(state["closure"]["event_id"].as_str().unwrap()));
    if queue {
        let next = json_stdout(
            repo.arc(&repo.root)
                .args(["status", "retention-next", "--json"]),
        );
        assert_eq!(next["closure"]["outcome"], "integrated");
        assert_eq!(out.matches("integrated: ").count(), 2);
    }
    let remaining = git_out(&repo.root, &["for-each-ref", "refs/arc/"]);
    let retained_prefix = if operation.contains("rev-list") {
        format!("refs/arc/tree/{id}/")
    } else {
        format!("refs/arc/keep/{id}/")
    };
    let retained = pins
        .lines()
        .find(|line| line.contains(&retained_prefix))
        .unwrap();
    assert!(remaining.lines().any(|line| line == retained));
}

#[test]
fn integrate_warns_on_retention_listing_failure_after_closure() {
    retention_read_failure_after_merge("'for-each-ref '*", false);
}

#[test]
fn integrate_warns_on_retention_object_walk_failure_after_closure() {
    retention_read_failure_after_merge("'rev-list --objects '*", false);
}

#[test]
fn integrate_warns_on_retention_failure_and_continues_queue() {
    retention_read_failure_after_merge("'for-each-ref '*", true);
}

fn retention_deletion_failure_after_merge(tree: bool, lock: bool, queue: bool) {
    use std::os::unix::fs::PermissionsExt;

    let repo = repo_with_gates();
    let (id, _) = approved_change(&repo, "retention-delete", "feature.txt", "feature\n");
    if queue {
        approved_change(&repo, "retention-next", "next.txt", "next\n");
    }
    let prefix = if tree {
        format!("refs/arc/tree/{id}/")
    } else {
        format!("refs/arc/keep/{id}/")
    };
    let pins = git_out(
        &repo.root,
        &["for-each-ref", "--format=%(refname) %(objectname)", &prefix],
    );
    let (name, oid) = pins.lines().next().unwrap().split_once(' ').unwrap();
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
    let mut cmd = repo.arc(&repo.root);
    cmd.args(["integrate", "retention-delete"]);
    if queue {
        cmd.args(["--shape", "no-ff", "retention-next"]);
    }
    let output = cmd.assert().success().get_output().clone();
    let out = String::from_utf8(output.stdout).unwrap();
    let err = String::from_utf8(output.stderr).unwrap();
    assert!(
        err.contains("warning: integration recorded; retention cleanup failed:"),
        "{err}"
    );
    assert!(err.contains(name), "{err}");
    assert!(err.contains(&format!("refs/arc/keep/{id}/")), "{err}");
    assert!(err.contains(&format!("refs/arc/tree/{id}/")), "{err}");
    assert_eq!(git_out(&repo.root, &["rev-parse", name]).trim(), oid);
    let state = json_stdout(
        repo.arc(&repo.root)
            .args(["status", "retention-delete", "--json"]),
    );
    assert_eq!(state["closure"]["outcome"], "integrated");
    assert!(out.contains(state["closure"]["event_id"].as_str().unwrap()));
    if queue {
        let next = json_stdout(
            repo.arc(&repo.root)
                .args(["status", "retention-next", "--json"]),
        );
        assert_eq!(next["closure"]["outcome"], "integrated");
        assert_eq!(out.matches("integrated: ").count(), 2);
    }
}

#[test]
fn integrate_warns_on_retention_head_ref_lock_after_closure() {
    retention_deletion_failure_after_merge(false, true, false);
}

#[test]
fn integrate_warns_on_retention_tree_ref_lock_after_closure() {
    retention_deletion_failure_after_merge(true, true, false);
}

#[test]
fn integrate_warns_on_retention_head_deletion_hook_and_continues_queue() {
    retention_deletion_failure_after_merge(false, false, true);
}

#[test]
fn integrate_warns_on_retention_tree_deletion_hook_after_closure() {
    retention_deletion_failure_after_merge(true, false, false);
}

#[test]
fn default_fast_forward_records_guarded_shape() {
    let repo = repo_with_gates();
    let before = repo.head(&repo.root);
    let (id, wt) = approved_change(&repo, "ff-shape", "ff.txt", "ff\n");
    let head = repo.head(&wt);
    stdout(repo.arc(&repo.root).args(["integrate", &id]));
    assert_eq!(repo.head(&repo.root), head);
    let event = events(&repo, &id)
        .into_iter()
        .find(|e| e["event_type"] == "change-integrated")
        .unwrap();
    assert_eq!(event["shape"], "fast-forward");
    assert_eq!(event["target_before"], before);
    assert_eq!(event["integrated_commit"], head);
    assert_ne!(event["already_contained"], true);
    assert!(event["authorization"].is_object());
}

#[test]
fn default_fast_forward_refuses_divergence_without_writes() {
    let repo = repo_with_gates();
    let (id, _) = approved_change(&repo, "ff-diverged", "ff.txt", "ff\n");
    fs::write(repo.root.join("other.txt"), "target\n").unwrap();
    git(&repo.root, &["add", "other.txt"]);
    git(&repo.root, &["commit", "-m", "feat: target"]);
    let before = repo.head(&repo.root);
    let recorded = events(&repo, &id);
    repo.arc(&repo.root)
        .args(["integrate", &id])
        .assert()
        .failure()
        .stderr(predicates::str::contains(format!(
            "arc rebase {id} --verify"
        )))
        .stderr(predicates::str::contains("review"));
    assert_eq!(repo.head(&repo.root), before);
    assert_eq!(events(&repo, &id), recorded);
}

#[test]
fn fast_forward_message_refuses_before_debt_write() {
    let repo = repo_with_gates();
    let (id, _) = approved_change(&repo, "ff-message", "ff.txt", "ff\n");
    let recorded = events(&repo, &id);
    repo.arc(&repo.root)
        .args(["integrate", &id, "--message", "merge", "--debt", "owed"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("--shape no-ff"));
    assert_eq!(events(&repo, &id), recorded);
}

#[test]
fn explicit_no_ff_records_merge_shape() {
    let repo = repo_with_gates();
    let before = repo.head(&repo.root);
    let (id, wt) = approved_change(&repo, "merge-shape", "merge.txt", "merge\n");
    let head = repo.head(&wt);
    let plan = json_stdout(repo.arc(&repo.root).args([
        "integrate",
        &id,
        "--shape",
        "no-ff",
        "--dry-run",
        "--json",
    ]));
    assert_eq!(plan["shape"], "merge");
    assert_eq!(plan["merge_commit"], true);
    stdout(
        repo.arc(&repo.root)
            .args(["integrate", &id, "--shape", "no-ff"]),
    );
    let merged = repo.head(&repo.root);
    assert_ne!(merged, head);
    assert_eq!(
        git_out(&repo.root, &["rev-list", "--parents", "-n", "1", &merged]).trim(),
        format!("{merged} {before} {head}")
    );
    let event = events(&repo, &id)
        .into_iter()
        .find(|e| e["event_type"] == "change-integrated")
        .unwrap();
    assert_eq!(event["shape"], "merge");
}

#[test]
fn fast_forward_queue_stops_at_first_non_stacked_member() {
    let repo = repo_with_gates();
    let (first, first_wt) = approved_change(&repo, "ff-first", "first.txt", "first\n");
    let (second, _) =
        approved_change_blocked_by(&repo, "ff-second", "second.txt", "second\n", &[&first]);
    let (tail, _) = approved_change_blocked_by(&repo, "ff-tail", "tail.txt", "tail\n", &[&second]);
    let expected = repo.head(&first_wt);
    let second_events = events(&repo, &second);
    let tail_events = events(&repo, &tail);
    let out = stdout_any_status(
        repo.arc(&repo.root)
            .args(["integrate", &first, &second, &tail]),
    );
    assert!(out.contains(&format!("landed: {first}")), "{out}");
    assert!(out.contains(&format!("stopped: {second}")), "{out}");
    assert!(out.contains(&format!("not attempted: {tail}")), "{out}");
    assert_eq!(repo.head(&repo.root), expected);
    assert_eq!(events(&repo, &second), second_events);
    assert_eq!(events(&repo, &tail), tail_events);
}

#[test]
fn fast_forward_expected_old_refuses_target_race() {
    use std::os::unix::fs::PermissionsExt;
    let repo = repo_with_gates();
    let (id, wt) = approved_change(&repo, "ff-race", "ff.txt", "ff\n");
    let before = repo.head(&repo.root);
    let tree = git_out(&repo.root, &["rev-parse", "master^{tree}"]);
    let racer = git_out(
        &repo.root,
        &["commit-tree", &tree, "-p", &before, "-m", "race"],
    );
    let recorded = events(&repo, &id);
    let real_git =
        String::from_utf8(Command::new("which").arg("git").output().unwrap().stdout).unwrap();
    let bin = repo.home.join("race-bin");
    fs::create_dir_all(&bin).unwrap();
    let wrapper = bin.join("git");
    fs::write(
        &wrapper,
        format!(
            r#"#!/bin/sh
if [ "$1" = update-ref ] && [ "$2" = -m ]; then
    '{git}' update-ref refs/heads/master '{racer}' '{before}' || exit 1
fi
exec '{git}' "$@"
"#,
            git = real_git.trim()
        ),
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    repo.arc(&repo.root)
        .args(["integrate", &id])
        .env(
            "PATH",
            format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()),
        )
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "no integration event was recorded",
        ));
    assert_eq!(repo.head(&repo.root), racer);
    assert_ne!(repo.head(&repo.root), repo.head(&wt));
    assert_eq!(events(&repo, &id), recorded);
}

#[test]
fn fast_forward_checks_target_after_reference_transaction_hook() {
    use std::os::unix::fs::PermissionsExt;
    let repo = repo_with_gates();
    let (id, wt) = approved_change(&repo, "ff-hook-race", "ff.txt", "ff\n");
    let before = repo.head(&repo.root);
    let tree = git_out(&repo.root, &["rev-parse", "master^{tree}"]);
    let racer = git_out(
        &repo.root,
        &["commit-tree", &tree, "-p", &before, "-m", "race"],
    );
    let recorded = events(&repo, &id);
    let hook = repo.root.join(".git/hooks/reference-transaction");
    fs::write(
        &hook,
        format!(
            r#"#!/bin/sh
[ "$1" = committed ] || exit 0
while read old new ref; do
    if [ "$ref" = refs/heads/master ]; then
        printf '%s\n' '{racer}' > '{target}'
    fi
done
"#,
            target = repo.root.join(".git/refs/heads/master").display()
        ),
    )
    .unwrap();
    fs::set_permissions(hook, fs::Permissions::from_mode(0o755)).unwrap();
    repo.arc(&repo.root)
        .args(["integrate", &id])
        .assert()
        .failure()
        .stderr(predicates::str::contains("target moved during integration"))
        .stderr(predicates::str::contains(format!(
            "refs/heads/master={racer}"
        )))
        .stderr(predicates::str::contains(format!("checkout HEAD={racer}")))
        .stderr(predicates::str::contains(
            "no integration event was recorded",
        ))
        .stderr(predicates::str::contains(
            "git restore --source=refs/heads/master",
        ));
    assert_eq!(repo.head(&repo.root), racer);
    assert_eq!(
        git_out(&repo.root, &["write-tree"]),
        git_out(&wt, &["rev-parse", "HEAD^{tree}"])
    );
    assert_eq!(events(&repo, &id), recorded);
}

#[test]
fn fast_forward_queue_lands_stacked_prefix() {
    let repo = repo_with_gates();
    let (first, first_wt) = approved_change(&repo, "stack-first", "first.txt", "first\n");
    let first_head = repo.head(&first_wt);
    let (second, second_wt) = approved_change_based_on(
        &repo,
        "stack-second",
        "second.txt",
        "second\n",
        &[&first],
        Some(&first_head),
    );
    let second_head = repo.head(&second_wt);
    let (third, _) =
        approved_change_blocked_by(&repo, "stack-third", "third.txt", "third\n", &[&second]);
    repo.arc(&repo.root)
        .args(["integrate", &first, &second, &third, "--dry-run"])
        .assert()
        .code(11)
        .stdout(predicates::str::contains(format!("stopped: {third}")));
    repo.arc(&repo.root)
        .args(["integrate", &first, &second, &third])
        .assert()
        .code(11)
        .stderr(predicates::str::contains(format!(
            "arc rebase {third} --verify"
        )));
    assert_eq!(repo.head(&repo.root), second_head);
    for (id, head) in [(&first, &first_head), (&second, &second_head)] {
        let event = events(&repo, id)
            .into_iter()
            .find(|e| e["event_type"] == "change-integrated")
            .unwrap();
        assert_eq!(event["shape"], "fast-forward");
        assert_eq!(event["source_head"], head.as_str());
        assert_eq!(event["integrated_commit"], head.as_str());
    }
}

#[test]
fn already_contained_plan_and_state_report_shape() {
    let repo = repo_with_gates();
    let (id, _) = verification_only(&repo, "shape-contained", "master", &[]);
    let before = repo.head(&repo.root);
    let plan = json_stdout(
        repo.arc(&repo.root)
            .args(["integrate", &id, "--dry-run", "--json"]),
    );
    assert_eq!(plan["shape"], "already-contained");
    assert_eq!(plan["merge_commit"], false);
    stdout(repo.arc(&repo.root).args(["integrate", &id]));
    let state = json_stdout(repo.arc(&repo.root).args(["show", &id, "--json"]));
    assert_eq!(state["closure"]["shape"], "already-contained");
    assert_eq!(state["closure"]["target_before"], before);
    assert_eq!(state["closure"]["integrated_commit"], before);
    assert!(stdout(repo.arc(&repo.root).args(["log", &id])).contains("already contained"));
}

#[test]
fn fast_forward_unrelated_target_refuses_with_rebase_guidance() {
    let repo = repo_with_gates();
    let (id, _) = approved_change(&repo, "ff-unrelated", "ff.txt", "ff\n");
    let tree = git_out(&repo.root, &["rev-parse", "master^{tree}"]);
    let root = git_out(&repo.root, &["commit-tree", &tree, "-m", "unrelated root"]);
    git(&repo.root, &["update-ref", "refs/heads/master", &root]);
    let recorded = events(&repo, &id);
    for flags in [vec![], vec!["--dry-run"], vec!["--dry-run", "--json"]] {
        repo.arc(&repo.root)
            .args(["integrate", &id])
            .args(flags)
            .assert()
            .code(11)
            .stderr(predicates::str::contains(format!(
                "arc rebase {id} --verify"
            )));
        assert_eq!(repo.head(&repo.root), root);
        assert_eq!(events(&repo, &id), recorded);
    }
}

fn style_policy(repo: &Repo, text: &str) {
    fs::write(repo.root.join(".arc/policy.toml"), text).unwrap();
    git(&repo.root, &["add", ".arc/policy.toml"]);
    git(&repo.root, &["commit", "-m", "style policy"]);
}

#[test]
fn integration_style_uses_target_defaults_and_flag() {
    let repo = repo_with_gates();
    style_policy(&repo, "[defaults.integration]\nshape = 'no-ff'\n");
    let (id, wt) = approved_change(&repo, "target-style", "style.txt", "style\n");
    // The change's policy does not supply the target's style.
    fs::write(
        wt.join(".arc/policy.toml"),
        "[defaults.integration]\nshape = 'ff-only'\n",
    )
    .unwrap();
    git(&wt, &["add", ".arc/policy.toml"]);
    git(&wt, &["commit", "-m", "change policy"]);
    stdout(repo.arc(&wt).args(["snapshot", &id]));
    stdout(repo.arc(&wt).args(["verify", &id, "--gate", "smoke"]));
    stdout(repo.arc(&wt).args(["review", &id, "--verdict", "approved"]));
    let plan = json_stdout(
        repo.arc(&repo.root)
            .args(["integrate", &id, "--dry-run", "--json"]),
    );
    assert_eq!(plan["shape"], "merge");
    let flag = json_stdout(repo.arc(&repo.root).args([
        "integrate",
        &id,
        "--shape",
        "ff-only",
        "--dry-run",
        "--json",
    ]));
    assert_eq!(flag["shape"], "fast-forward");
    stdout(
        repo.arc(&repo.root)
            .args(["integrate", &id, "--message", "style merge"]),
    );
    assert_ne!(repo.head(&repo.root), repo.head(&wt));
}

#[test]
fn integration_style_queue_resolves_each_target() {
    let repo = repo_with_gates();
    style_policy(&repo, "[defaults.integration]\nshape = 'no-ff'\n");
    git(&repo.root, &["branch", "other"]);
    style_policy(&repo, "[defaults.integration]\nshape = 'ff-only'\n");
    let (first, _) = approved_change(&repo, "master-style", "first-style.txt", "first\n");
    let other = repo.home.join("other-target");
    git(
        &repo.root,
        &["worktree", "add", other.to_str().unwrap(), "other"],
    );
    let second = opened_change_id(&stdout(repo.arc(&other).args([
        "begin",
        "other-style",
        "--target",
        "other",
    ])));
    let state = json_stdout(repo.arc(&other).args(["show", &second, "--json"]));
    let wt = PathBuf::from(state["worktree"].as_str().unwrap());
    fs::write(wt.join("other-style.txt"), "other\n").unwrap();
    git(&wt, &["add", "other-style.txt"]);
    git(&wt, &["commit", "-m", "other"]);
    stdout(repo.arc(&wt).args(["snapshot", &second]));
    stdout(repo.arc(&wt).args(["verify", &second, "--gate", "smoke"]));
    stdout(
        repo.arc(&wt)
            .args(["review", &second, "--verdict", "approved"]),
    );
    stdout(
        repo.arc(&repo.root)
            .args(["integrate", &first, &second, "--dry-run"]),
    );
    stdout(repo.arc(&repo.root).args(["integrate", &first, &second]));
    for (id, shape) in [(&first, "fast-forward"), (&second, "merge")] {
        let integrated = events(&repo, id)
            .into_iter()
            .find(|e| e["event_type"] == "change-integrated")
            .unwrap();
        assert_eq!(integrated["shape"], shape);
    }
}

#[test]
fn integration_style_flag_outside_constraints_refuses() {
    let repo = repo_with_gates();
    style_policy(&repo, "[integration]\nshapes = ['ff-only']\n");
    let (id, _) = approved_change(&repo, "constraint-style", "constraint.txt", "constraint\n");
    fs::write(
        repo.root.join(".git/arc/operator-policy.toml"),
        "[integration]\nshapes = ['ff-only', 'no-ff']\n",
    )
    .unwrap();
    repo.arc(&repo.root)
        .args(["integrate", &id, "--shape", "no-ff", "--dry-run"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("integration.shape"))
        .stderr(predicates::str::contains("flag"))
        .stderr(predicates::str::contains("project:"))
        .stderr(predicates::str::contains("operator:"));
}

#[test]
fn integration_history_squash_refuses_multiple_commits_locally() {
    let repo = repo_with_gates();
    style_policy(&repo, "[integration]\nhistory = 'squash'\n");
    let (id, wt) = approved_change(&repo, "history-style", "history.txt", "one\n");
    fs::write(wt.join("history.txt"), "two\n").unwrap();
    git(&wt, &["add", "history.txt"]);
    git(&wt, &["commit", "-m", "second"]);
    stdout(repo.arc(&wt).args(["snapshot", &id]));
    stdout(repo.arc(&wt).args(["verify", &id, "--gate", "smoke"]));
    stdout(repo.arc(&wt).args(["review", &id, "--verdict", "approved"]));
    repo.arc(&repo.root)
        .args(["integrate", &id, "--dry-run"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("integration history is squash"));
}

#[test]
fn integration_history_one_commit_remains_local() {
    let repo = repo_with_gates();
    style_policy(&repo, "[integration]\nhistory='squash'\n");
    let (id, wt) = approved_change(&repo, "local-history", "local.txt", "local\n");
    let head = repo.head(&wt);
    stdout(repo.arc(&repo.root).args(["integrate", &id]));
    assert_eq!(repo.head(&repo.root), head);
    assert!(events(&repo, &id)
        .iter()
        .any(|e| e["event_type"] == "change-integrated"));
}

#[test]
fn integration_history_folds_operator_and_contribution_alias() {
    for (project, operator, expected) in [
        (
            "[integration]\nhistory='preserve'\n",
            "[integration]\nhistory='squash'\n",
            "integration history",
        ),
        (
            "[contribution]\nhistory='preserve'\n",
            "[integration]\nhistory='squash'\n",
            "contribution history",
        ),
        (
            "[integration]\nhistory='preserve'\n",
            "[contribution]\nhistory='squash'\n",
            "contribution history",
        ),
    ] {
        let repo = repo_with_gates();
        style_policy(&repo, project);
        fs::create_dir_all(repo.root.join(".git/arc")).unwrap();
        fs::write(repo.root.join(".git/arc/operator-policy.toml"), operator).unwrap();
        let (id, wt) = approved_change(&repo, "fold-history", "fold.txt", "one\n");
        fs::write(wt.join("fold.txt"), "two\n").unwrap();
        git(&wt, &["add", "fold.txt"]);
        git(&wt, &["commit", "-m", "second"]);
        stdout(repo.arc(&wt).args(["snapshot", &id]));
        stdout(repo.arc(&wt).args(["verify", &id, "--gate", "smoke"]));
        stdout(repo.arc(&wt).args(["review", &id, "--verdict", "approved"]));
        repo.arc(&repo.root)
            .args(["integrate", &id, "--dry-run"])
            .assert()
            .failure()
            .stderr(predicates::str::contains(expected));
    }
}

#[test]
fn cleanup_safety_ignored_content_keeps_worktree() {
    let repo = repo_with_gates();
    repo.commit(
        &repo.root,
        ".gitignore",
        ".env\n",
        "test: ignore local credentials",
    );
    let (id, wt) = approved_change(&repo, "ignored-cleanup", "change.txt", "change\n");
    fs::write(wt.join(".env"), "local bytes\n").unwrap();
    let out = stdout(repo.arc(&repo.root).args(["integrate", &id, "--cleanup"]));
    assert!(wt.exists(), "{out}");
    assert_eq!(
        fs::read_to_string(wt.join(".env")).unwrap(),
        "local bytes\n"
    );
    assert!(
        out.contains("holds local content not in the branch: .env"),
        "{out}"
    );
    assert!(out.contains("kept branch"), "{out}");
}

#[test]
fn cleanup_safety_replacement_worktree_is_kept() {
    let repo = repo_with_gates();
    let (id, wt) = approved_change(&repo, "replacement-cleanup", "change.txt", "change\n");
    let moved = repo.home.join("moved-checkout");
    git(
        &repo.root,
        &[
            "worktree",
            "move",
            wt.to_str().unwrap(),
            moved.to_str().unwrap(),
        ],
    );
    git(&moved, &["checkout", "--detach"]);
    git(
        &repo.root,
        &[
            "worktree",
            "add",
            wt.to_str().unwrap(),
            "arc/replacement-cleanup",
        ],
    );
    let out = stdout(repo.arc(&repo.root).args(["integrate", &id, "--cleanup"]));
    assert!(wt.exists(), "{out}");
    assert!(out.contains("ownership cannot be established"), "{out}");
    assert!(moved.exists());
    assert!(out.contains("kept branch"), "{out}");
}

#[test]
fn cleanup_safety_tracked_edits_keep_branch_and_closure() {
    dirty_cleanup("README.md", "tracked edit\n");
}

#[test]
fn cleanup_safety_untracked_content_keeps_branch_and_closure() {
    dirty_cleanup("untracked.txt", "untracked\n");
}

fn dirty_cleanup(file: &str, content: &str) {
    let repo = repo_with_gates();
    let (id, wt) = approved_change(&repo, "dirty-cleanup", "change.txt", "change\n");
    fs::write(wt.join(file), content).unwrap();
    let out = stdout(repo.arc(&repo.root).args(["integrate", &id, "--cleanup"]));
    assert!(
        out.contains("holds local content not in the branch"),
        "{out}"
    );
    assert!(out.contains("kept branch"), "{out}");
    assert!(wt.exists());
    assert!(!git_out(&repo.root, &["branch", "--list", "arc/dirty-cleanup"]).is_empty());
    let status = json_stdout(repo.arc(&repo.root).args(["status", &id]));
    assert_eq!(status["closure"]["outcome"], "integrated");
}

#[test]
fn cleanup_safety_adopted_worktree_is_kept() {
    let repo = repo_with_gates();
    let wt = repo.home.join("adopted");
    git(
        &repo.root,
        &["worktree", "add", "-b", "adopted", wt.to_str().unwrap()],
    );
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "adopted", "--adopt", "adopted"]),
    );
    repo.commit(&wt, "adopted.txt", "adopted\n", "fix: adopted");
    stdout(repo.arc(&wt).args(["snapshot", "adopted", "--verify"]));
    stdout(
        repo.arc(&wt)
            .args(["review", "adopted", "--verdict", "approved"]),
    );
    let out = stdout(
        repo.arc(&repo.root)
            .args(["integrate", "adopted", "--cleanup"]),
    );
    assert!(out.contains("not created by arc"), "{out}");
    assert!(out.contains("kept branch"), "{out}");
    assert!(wt.exists());
}

#[test]
fn cleanup_safety_branch_failure_warns_and_queue_continues() {
    let repo = repo_with_gates();
    let (first, _) = approved_change(&repo, "locked-first", "first.txt", "first\n");
    let (second, _) = approved_change_based_on(
        &repo,
        "locked-second",
        "second.txt",
        "second\n",
        &[&first],
        Some("arc/locked-first"),
    );
    let lock = repo.root.join(".git/refs/heads/arc/locked-first.lock");
    fs::write(&lock, "").unwrap();
    let output = repo
        .arc(&repo.root)
        .args(["integrate", "--tag", "series", "--cleanup"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(
        err.contains("warning: integration recorded; cleanup"),
        "{err}"
    );
    for id in [first, second] {
        let status = json_stdout(repo.arc(&repo.root).args(["status", &id]));
        assert_eq!(status["closure"]["outcome"], "integrated");
    }
}

#[test]
fn cleanup_safety_legacy_worktree_is_kept() {
    let repo = repo_with_gates();
    let (id, wt) = approved_change(&repo, "legacy-cleanup", "legacy.txt", "legacy\n");
    let dir = repo.root.join(".git/arc/changes").join(&id).join("events");
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let mut event: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        if event["event_type"] == "change-opened" {
            event.as_object_mut().unwrap().remove("worktree_created");
            fs::write(path, serde_json::to_vec(&event).unwrap()).unwrap();
        }
    }
    let out = stdout(repo.arc(&repo.root).args(["integrate", &id, "--cleanup"]));
    assert!(out.contains("not created by arc"), "{out}");
    assert!(wt.exists());
    let state = json_stdout(repo.arc(&repo.root).args(["show", &id, "--json"]));
    assert_eq!(state["worktree_created"], false);
}

#[test]
fn cleanup_safety_single_branch_failure_warns_after_closure() {
    let repo = repo_with_gates();
    let (id, wt) = approved_change(&repo, "locked-single", "single.txt", "single\n");
    fs::write(repo.root.join(".git/refs/heads/arc/locked-single.lock"), "").unwrap();
    let output = repo
        .arc(&repo.root)
        .args(["integrate", &id, "--cleanup"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(
        err.contains("warning: integration recorded; cleanup branch"),
        "{err}"
    );
    assert!(!wt.exists());
    let status = json_stdout(repo.arc(&repo.root).args(["status", &id]));
    assert_eq!(status["closure"]["outcome"], "integrated");
}

#[test]
fn cleanup_safety_outside_sandbox_keeps_worktree_and_branch() {
    let repo = repo_with_gates();
    let (id, wt) = approved_change(&repo, "outside-cleanup", "outside.txt", "outside\n");
    let out = stdout(repo.arc(&repo.root).env("ARC_SANDBOX", &repo.root).args([
        "integrate",
        &id,
        "--cleanup",
    ]));
    assert!(out.contains("outside the sandbox"), "{out}");
    assert!(out.contains("kept branch"), "{out}");
    assert!(wt.exists());
}

fn cleanup_default(repo: &Repo, source: &str, enabled: bool) {
    let user = format!("[change]\ncheckout='worktree'\n[integration]\ncleanup={enabled}\n");
    let defaults = format!("[defaults.integration]\ncleanup={enabled}\n");
    match source {
        "user" => fs::write(repo.home.join(".local/ai/arc/config.toml"), user).unwrap(),
        "project" => {
            fs::write(repo.root.join(".arc/policy.toml"), defaults).unwrap();
            git(&repo.root, &["add", ".arc/policy.toml"]);
            git(
                &repo.root,
                &["commit", "-m", "test: declare cleanup default"],
            );
        }
        "operator" => {
            fs::create_dir_all(repo.root.join(".git/arc")).unwrap();
            fs::write(repo.root.join(".git/arc/operator-policy.toml"), defaults).unwrap();
        }
        _ => panic!("unknown fixture source"),
    }
}

fn assert_cleanup_default(source: &str, enabled: bool, flag: Option<&str>, removed: bool) {
    let repo = repo_with_gates();
    cleanup_default(&repo, source, enabled);
    let (id, wt) = approved_change(&repo, "default-cleanup", "change.txt", "change\n");
    let mut command = repo.arc(&repo.root);
    command.args(["integrate", &id]);
    if let Some(flag) = flag {
        command.arg(flag);
    }
    stdout(&mut command);
    assert_eq!(!wt.exists(), removed);
    assert_eq!(
        git_out(&repo.root, &["branch", "--list", "arc/default-cleanup"]).is_empty(),
        removed
    );
}

#[test]
fn cleanup_default_user() {
    assert_cleanup_default("user", true, None, true);
}

#[test]
fn cleanup_default_project() {
    assert_cleanup_default("project", true, None, true);
}

#[test]
fn cleanup_default_operator() {
    assert_cleanup_default("operator", true, None, true);
}

#[test]
fn cleanup_default_no_cleanup_overrides_true() {
    assert_cleanup_default("operator", true, Some("--no-cleanup"), false);
}

#[test]
fn cleanup_default_cleanup_overrides_false() {
    assert_cleanup_default("operator", false, Some("--cleanup"), true);
}

#[test]
fn cleanup_default_queue_resolves_each_target() {
    let repo = repo_with_gates();
    cleanup_default(&repo, "project", true);
    git(&repo.root, &["branch", "clean-target"]);
    cleanup_default(&repo, "project", false);
    let (keep_id, keep) = approved_change(&repo, "queue-keep", "keep.txt", "keep\n");
    let target_checkout = repo.home.join("clean-target-checkout");
    git(
        &repo.root,
        &[
            "worktree",
            "add",
            target_checkout.to_str().unwrap(),
            "clean-target",
        ],
    );
    let clean_id = opened_change_id(&stdout(repo.arc(&target_checkout).args([
        "begin",
        "queue-clean",
        "--target",
        "clean-target",
    ])));
    let state = json_stdout(
        repo.arc(&target_checkout)
            .args(["show", &clean_id, "--json"]),
    );
    let clean = PathBuf::from(state["worktree"].as_str().unwrap());
    fs::write(clean.join("clean.txt"), "clean\n").unwrap();
    git(&clean, &["add", "clean.txt"]);
    git(&clean, &["commit", "-m", "test: clean target change"]);
    stdout(repo.arc(&clean).args(["snapshot", &clean_id]));
    stdout(
        repo.arc(&clean)
            .args(["verify", &clean_id, "--gate", "smoke"]),
    );
    stdout(
        repo.arc(&clean)
            .args(["review", &clean_id, "--verdict", "approved"]),
    );
    stdout(
        repo.arc(&repo.root)
            .args(["integrate", &keep_id, &clean_id]),
    );
    assert!(!clean.exists());
    assert!(keep.exists());
    assert!(git_out(&repo.root, &["branch", "--list", "arc/queue-clean"]).is_empty());
    assert!(!git_out(&repo.root, &["branch", "--list", "arc/queue-keep"]).is_empty());
}

#[test]
fn cleanup_default_flags_conflict() {
    let repo = repo_with_gates();
    repo.arc(&repo.root)
        .args(["integrate", "example", "--cleanup", "--no-cleanup"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("cannot be used with"));
}

#[test]
fn fast_forward_index_lock_preserves_target_and_checkout() {
    let repo = repo_with_gates();
    let (id, _) = approved_change(&repo, "ff-index-lock", "ff.txt", "ff\n");
    let before = repo.head(&repo.root);
    let index = fs::read(repo.root.join(".git/index")).unwrap();
    let recorded = events(&repo, &id);
    fs::write(repo.root.join(".git/index.lock"), "operator lock").unwrap();
    repo.arc(&repo.root)
        .args(["integrate", &id])
        .assert()
        .failure();
    assert_eq!(repo.head(&repo.root), before);
    assert_eq!(fs::read(repo.root.join(".git/index")).unwrap(), index);
    assert_eq!(events(&repo, &id), recorded);
    assert!(!repo.root.join("ff.txt").exists());
}

#[test]
fn fast_forward_preflights_agree_on_clean_divergence() {
    let repo = repo_with_gates();
    let (id, wt) = approved_change(&repo, "ff-entrypoints", "ff.txt", "ff\n");
    stdout(
        repo.arc(&wt)
            .args(["review", &id, "--verdict", "approved"])
            .env("ARC_ACTOR", "independent-reviewer")
            .env("ARC_SESSION", "review-session"),
    );
    let (second, _) =
        approved_change_blocked_by(&repo, "ff-entrypoints-tail", "tail.txt", "tail\n", &[&id]);
    fs::write(repo.root.join("sibling.txt"), "target\n").unwrap();
    git(&repo.root, &["add", "sibling.txt"]);
    git(&repo.root, &["commit", "-m", "feat: sibling"]);
    stdout(
        repo.arc(&repo.root)
            .args(["verify", &id, "--against", "master"]),
    );
    let before = repo.head(&repo.root);
    let recorded = events(&repo, &id);
    let status = json_stdout(repo.arc(&repo.root).args(["status", &id, "--json"]));
    assert_eq!(status["ready_to_integrate"], false);
    assert_eq!(status["needs_rebase"], true);
    assert_eq!(status["next_action"], "rebase");
    for args in [
        vec!["check", &id],
        vec!["integrate", &id, &second],
        vec!["integrate", &id, &second, "--dry-run"],
        vec!["integrate", &id],
        vec!["integrate", &id, "--dry-run"],
        vec!["integrate", &id, "--dry-run", "--json"],
        vec!["integrate", &id, "--debt", "owed"],
    ] {
        let output = repo.arc(&repo.root).args(args).output().unwrap();
        assert_eq!(output.status.code(), Some(11));
        let messages = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            messages.contains(&format!("arc rebase {id} --verify")),
            "{messages}"
        );
        assert_eq!(repo.head(&repo.root), before);
        assert_eq!(events(&repo, &id), recorded);
    }
    stdout(
        repo.arc(&repo.root)
            .args(["check", &id, "--shape", "no-ff"]),
    );
}

#[test]
fn fast_forward_queue_dry_run_stops_before_projecting_held_member() {
    let repo = repo_with_gates();
    let (first, _) = approved_change(&repo, "ff-held", "first.txt", "first\n");
    let (second, _) = approved_change_blocked_by(
        &repo,
        "ff-held-sibling",
        "second.txt",
        "second\n",
        &[&first],
    );
    stdout(
        repo.arc(&repo.root)
            .args(["hold", &first, "--reason", "wait"]),
    );
    let out =
        stdout_any_status(
            repo.arc(&repo.root)
                .args(["integrate", &first, &second, "--dry-run"]),
        );
    assert!(out.contains(&format!("stopped: {first}")), "{out}");
    assert!(!out.contains(&format!("would land: {first}")), "{out}");
    assert!(out.contains(&format!("not attempted: {second}")), "{out}");
}

#[test]
fn fast_forward_debt_expected_basis_names_moved_target() {
    let repo = repo_with_gates();
    let (id, _) = approved_change(&repo, "ff-debt-basis", "ff.txt", "ff\n");
    let plan = stdout(
        repo.arc(&repo.root)
            .args(["integrate", &id, "--dry-run", "--json"]),
    );
    let path = repo.home.join("plan.json");
    fs::write(&path, plan).unwrap();
    fs::write(repo.root.join("sibling.txt"), "target\n").unwrap();
    git(&repo.root, &["add", "sibling.txt"]);
    git(&repo.root, &["commit", "-m", "feat: sibling"]);
    let recorded = events(&repo, &id);
    repo.arc(&repo.root)
        .args([
            "integrate",
            &id,
            "--debt",
            "owed",
            "--expect-basis",
            path.to_str().unwrap(),
        ])
        .assert()
        .code(11)
        .stderr(predicates::str::contains("target you checked moved"));
    assert_eq!(events(&repo, &id), recorded);
}

#[test]
fn fast_forward_into_divergence_names_selected_destination() {
    let repo = repo_with_gates();
    let (id, _) = approved_change(&repo, "ff-into-guidance", "ff.txt", "ff\n");
    git(&repo.root, &["checkout", "-b", "release"]);
    fs::write(repo.root.join("sibling.txt"), "target\n").unwrap();
    git(&repo.root, &["add", "sibling.txt"]);
    git(&repo.root, &["commit", "-m", "feat: sibling"]);
    repo.arc(&repo.root)
        .args(["integrate", &id, "--into", "release"])
        .assert()
        .code(11)
        .stderr(predicates::str::contains("git rebase release"))
        .stderr(predicates::str::contains(format!(
            "arc snapshot {id} --verify"
        )));
}

/// Invariant I8. Claim: integration judges the target ref after waiting for its
/// lock. Rejects an earlier cached ref allowing debt or a merge attempt before
/// reporting the divergence introduced by the previous lock holder.
#[test]
fn fast_forward_debt_checks_divergence_after_waiting_for_target_lock() {
    let repo = repo_with_gates();
    let (id, _) = approved_change(&repo, "ff-debt-lock", "ff.txt", "ff\n");
    let recorded = events(&repo, &id);
    let lock = hold_target_lock(&repo, "master");
    let mut child = spawn_arc(&repo, &repo.root, &["integrate", &id, "--debt", "owed"]);
    assert_waiting_on_transition_lock(&mut [&mut child]);
    repo.commit(&repo.root, "sibling.txt", "target\n", "feat: sibling");
    let target = repo.head(&repo.root);
    lock.unlock().unwrap();
    assert_eq!(wait_for_exit(&mut child).code(), Some(11));
    assert_eq!(repo.head(&repo.root), target);
    assert_eq!(events(&repo, &id), recorded);
}

#[test]
fn audit_fix_stacked_squash_queue_dry_run() {
    for shape in ["ff-only", "no-ff"] {
        let repo = repo_with_gates();
        style_policy(
            &repo,
            &format!("[integration]\nhistory='squash'\n[defaults.integration]\nshape='{shape}'\n"),
        );
        let (first, wt) = approved_change(&repo, "squash-first", "first.txt", "first\n");
        let head = repo.head(&wt);
        let (second, _) = approved_change_based_on(
            &repo,
            "squash-second",
            "second.txt",
            "second\n",
            &[&first],
            Some(&head),
        );
        let out = stdout(
            repo.arc(&repo.root)
                .args(["integrate", &first, &second, "--dry-run"]),
        );
        assert!(out.contains(&format!("would land: {second}")), "{out}");
        assert_eq!(
            repo.head(&repo.root),
            git_out(&wt, &["rev-parse", "master"])
        );
        stdout(repo.arc(&repo.root).args(["integrate", &first, &second]));
    }
}

#[test]
fn audit_fix_queue_shape_refusal_reports_prefix_and_tail() {
    for dry in [false, true] {
        let repo = repo_with_gates();
        style_policy(&repo, "[integration]\nshapes=['ff-only']\n");
        let (first, _) = approved_change(
            &repo,
            "constraint-first",
            ".arc/policy.toml",
            "[integration]\nshapes=['no-ff']\n",
        );
        let (second, _) = approved_change_blocked_by(
            &repo,
            "constraint-second",
            "second.txt",
            "second\n",
            &[&first],
        );
        let (third, _) = approved_change_blocked_by(
            &repo,
            "constraint-third",
            "third.txt",
            "third\n",
            &[&second],
        );
        let mut cmd = repo.arc(&repo.root);
        cmd.args(["integrate", &first, &second, &third]);
        if dry {
            cmd.arg("--dry-run");
        }
        let out = stdout_any_status(&mut cmd);
        let prefix = if dry { "would land" } else { "landed" };
        assert!(out.contains(&format!("{prefix}: {first}")), "{out}");
        assert!(out.contains(&format!("stopped: {second}")), "{out}");
        assert!(out.contains(&format!("not attempted: {third}")), "{out}");
        assert!(out.contains("outside allowed values"), "{out}");
    }
}

#[test]
fn audit_fix_malformed_constraint_tables_refuse_config_and_integration() {
    for (text, key) in [
        ("[[integration]]\nshapes=['no-ff']\n", "integration"),
        ("integration=7\n", "integration"),
        ("contribution=[]\n", "contribution"),
        ("defaults=[]\n", "defaults"),
        ("[defaults]\nintegration=[]\n", "defaults.integration"),
        ("[defaults]\nchange=false\n", "defaults.change"),
        ("[integration]\nshapes='no-ff'\n", "integration.shapes"),
        ("[integration]\nhistory=7\n", "integration.history"),
    ] {
        let repo = repo_with_gates();
        let (id, _) = approved_change(&repo, "malformed-style", "work.txt", "work\n");
        fs::write(repo.root.join(".git/arc/operator-policy.toml"), text).unwrap();
        for args in [vec!["config"], vec!["integrate", &id, "--dry-run"]] {
            repo.arc(&repo.root)
                .args(args)
                .assert()
                .failure()
                .stderr(predicates::str::contains("operator-policy.toml"))
                .stderr(predicates::str::contains(format!("key {key}")));
        }
    }
}

#[test]
fn audit_fix_guarded_shape_revalidates_operator_snapshot() {
    let repo = repo_with_gates();
    let arm = repo.root.join("arm-policy-change");
    let policy = repo.root.join(".git/arc/operator-policy.toml");
    let command = format!("if test -f '{}'; then printf '[integration]\\nshapes=[\"no-ff\"]\\n' > '{}'; fi; printf stable", arm.display(), policy.display());
    fs::write(
        repo.root.join(".arc/gates.toml"),
        format!(
            "[gates.smoke]\ncommand = 'test -f README.md'\nenvironment = {}\n",
            serde_json::to_string(&command).unwrap(),
        ),
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/gates.toml"]);
    git(&repo.root, &["commit", "-m", "declare environment probe"]);
    let (id, _) = approved_change(&repo, "guarded-style", "work.txt", "work\n");
    let before = repo.head(&repo.root);
    fs::write(arm, "armed").unwrap();
    repo.arc(&repo.root)
        .args(["integrate", &id])
        .assert()
        .failure()
        .stderr(predicates::str::contains("configuration changed"));
    assert_eq!(repo.head(&repo.root), before);
    assert!(!events(&repo, &id)
        .iter()
        .any(|event| event["event_type"] == "change-integrated"));
}

/// Claim: integrate reads the integration-shape policy again after waiting on
/// the target lock: a policy moved to `no-ff` in the meantime, in either
/// declaration form, refuses the integration, which moves no branch and records
/// no event. Rejects merging under the shape read before the wait.
#[test]
#[cfg(debug_assertions)]
fn audit_fix_shape_revalidates_after_waiting_for_target_lock() {
    for policy in [
        "[integration]\nshapes=['no-ff']\n",
        "[defaults.integration]\nshape='no-ff'\n",
    ] {
        let repo = repo_with_gates();
        let (id, _) = approved_change(&repo, "locked-style", "work.txt", "work\n");
        let recorded = events(&repo, &id);
        let before = repo.head(&repo.root);
        let lock = hold_target_lock(&repo, "master");
        let mut child =
            spawn_arc_paused_on_target_lock(&repo, &repo.root, &["integrate", &id], "master");
        fs::write(repo.root.join(".git/arc/operator-policy.toml"), policy).unwrap();
        lock.unlock().unwrap();
        release_lock_wait(&mut child);
        assert_eq!(wait_for_exit(&mut child).code(), Some(1));
        let refusal = child_stderr(&mut child);
        assert!(refusal.contains("configuration changed"), "{refusal}");
        assert_eq!(repo.head(&repo.root), before);
        assert_eq!(events(&repo, &id), recorded);
    }
}

#[test]
fn audit_fix_original_shape_flag_overrides_changed_default_under_lock() {
    let repo = repo_with_gates();
    let (id, wt) = approved_change(&repo, "locked-flag", "work.txt", "work\n");
    let head = repo.head(&wt);
    let lock = hold_target_lock(&repo, "master");
    let mut child = spawn_arc(&repo, &repo.root, &["integrate", &id, "--shape", "ff-only"]);
    assert_waiting_on_transition_lock(&mut [&mut child]);
    fs::write(
        repo.root.join(".git/arc/operator-policy.toml"),
        "[defaults.integration]\nshape='no-ff'\n",
    )
    .unwrap();
    lock.unlock().unwrap();
    assert_eq!(wait_for_exit(&mut child).code(), Some(0));
    assert_eq!(repo.head(&repo.root), head);
}

#[test]
fn audit_fix_queue_history_refusal_reports_prefix_and_tail() {
    for dry in [false, true] {
        let repo = repo_with_gates();
        style_policy(&repo, "[integration]\nhistory='squash'\n");
        let (first, wt) = approved_change(&repo, "history-first", "first.txt", "first\n");
        let head = repo.head(&wt);
        let (second, wt) = approved_change_based_on(
            &repo,
            "history-second",
            "second.txt",
            "second\n",
            &[&first],
            Some(&head),
        );
        repo.commit(&wt, "extra.txt", "extra\n", "feat: extra");
        stdout(repo.arc(&wt).args(["snapshot", &second]));
        stdout(repo.arc(&wt).args(["verify", &second, "--gate", "smoke"]));
        stdout(
            repo.arc(&wt)
                .args(["review", &second, "--verdict", "approved"]),
        );
        let (third, _) =
            approved_change_blocked_by(&repo, "history-third", "third.txt", "third\n", &[&second]);
        let mut cmd = repo.arc(&repo.root);
        cmd.args(["integrate", &first, &second, &third]);
        if dry {
            cmd.arg("--dry-run");
        }
        let out = stdout_any_status(&mut cmd);
        let prefix = if dry { "would land" } else { "landed" };
        assert!(out.contains(&format!("{prefix}: {first}")), "{out}");
        assert!(out.contains(&format!("stopped: {second}")), "{out}");
        assert!(out.contains(&format!("not attempted: {third}")), "{out}");
        assert!(out.contains("integration history is squash"), "{out}");
    }
}

#[test]
fn cleanup_default_keeps_operator_in_place_checkout() {
    let repo = repo_with_gates();
    fs::write(
        repo.home.join(".local/ai/arc/config.toml"),
        "[integration]\ncleanup=true\n",
    )
    .unwrap();
    let wt = repo.home.join("operator-checkout");
    git(
        &repo.root,
        &["worktree", "add", "-b", "operator", wt.to_str().unwrap()],
    );
    let id = opened_change_id(&stdout(repo.arc(&wt).args([
        "begin",
        "operator-in-place",
        "--target",
        "master",
    ])));
    repo.commit(&wt, "change.txt", "change\n", "feat: change");
    stdout(repo.arc(&wt).args(["snapshot", &id]));
    stdout(repo.arc(&wt).args(["verify", &id, "--gate", "smoke"]));
    stdout(repo.arc(&wt).args(["review", &id, "--verdict", "approved"]));
    let out = stdout(repo.arc(&repo.root).args(["integrate", &id]));
    assert!(wt.exists(), "{out}");
    assert!(out.contains("not created by arc"), "{out}");
}

#[test]
fn cleanup_safety_unestablished_instance_ownership_is_kept() {
    for fault in ["missing", "token", "change", "malformed", "legacy"] {
        let repo = repo_with_gates();
        let (id, wt) = approved_change(&repo, "unowned", "change.txt", "change\n");
        let admin = PathBuf::from(git_out(&wt, &["rev-parse", "--absolute-git-dir"]));
        let path = admin.join("arc-owner");
        match fault {
            "missing" => fs::remove_file(&path).unwrap(),
            "malformed" => fs::write(&path, "invalid").unwrap(),
            "legacy" => {
                let events = repo.root.join(".git/arc/changes").join(&id).join("events");
                for entry in fs::read_dir(events).unwrap() {
                    let path = entry.unwrap().path();
                    let mut event: serde_json::Value =
                        serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                    if event["event_type"] == "change-opened" {
                        event
                            .as_object_mut()
                            .unwrap()
                            .remove("worktree_owner_token");
                        fs::write(path, serde_json::to_vec(&event).unwrap()).unwrap();
                    }
                }
            }
            _ => {
                let mut owner: serde_json::Value =
                    serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                let field = if fault == "token" {
                    "token"
                } else {
                    "change_id"
                };
                owner[field] = "other".into();
                fs::write(path, serde_json::to_vec(&owner).unwrap()).unwrap();
            }
        }
        let out = stdout(repo.arc(&repo.root).args(["integrate", &id, "--cleanup"]));
        assert!(wt.exists(), "{fault}: {out}");
        assert!(
            out.contains("ownership cannot be established"),
            "{fault}: {out}"
        );
        assert!(out.contains("kept branch"), "{fault}: {out}");
    }
}

#[test]
fn fast_forward_ignores_merge_shaping_configuration() {
    for (key, value) in [
        ("branch.master.mergeOptions", "-s ours"),
        ("merge.ff", "false"),
        ("branch.master.mergeOptions", "--squash"),
    ] {
        let repo = repo_with_gates();
        let before = repo.head(&repo.root);
        let (id, wt) = approved_change(&repo, "configured-ff", "ff.txt", "ff\n");
        let approved = repo.head(&wt);
        git(&repo.root, &["config", key, value]);
        stdout(repo.arc(&repo.root).args(["integrate", &id]));
        assert_eq!(repo.head(&repo.root), approved, "{key}={value}");
        assert_eq!(
            fs::read_to_string(repo.root.join("ff.txt")).unwrap(),
            "ff\n"
        );
        assert_eq!(
            git_out(&repo.root, &["write-tree"]),
            git_out(&wt, &["write-tree"])
        );
        let closure = events(&repo, &id)
            .into_iter()
            .find(|e| e["event_type"] == "change-integrated")
            .unwrap();
        assert_eq!(closure["target_before"], before);
    }
}

#[test]
fn no_ff_ignores_merge_shaping_configuration() {
    let repo = repo_with_gates();
    let before = repo.head(&repo.root);
    let (id, wt) = approved_change(&repo, "configured-merge", "ff.txt", "ff\n");
    let approved = repo.head(&wt);
    git(
        &repo.root,
        &["config", "branch.master.mergeOptions", "--squash -s ours"],
    );
    git(&repo.root, &["config", "merge.ff", "only"]);
    stdout(
        repo.arc(&repo.root)
            .args(["integrate", &id, "--shape", "no-ff"]),
    );
    assert_eq!(
        git_out(&repo.root, &["show", "-s", "--format=%P", "HEAD"]),
        format!("{before} {approved}")
    );
    assert_eq!(
        fs::read_to_string(repo.root.join("ff.txt")).unwrap(),
        "ff\n"
    );
}

#[test]
fn fast_forward_same_tree_intermediate_race_refuses() {
    use std::os::unix::fs::PermissionsExt;
    let repo = repo_with_gates();
    let before = repo.head(&repo.root);
    let (id, wt) = approved_change(&repo, "same-tree-race", "ff.txt", "ff\n");
    let approved = repo.head(&wt);
    let approved_tree = git_out(&wt, &["rev-parse", "HEAD^{tree}"]);
    let target_tree = git_out(&repo.root, &["rev-parse", "HEAD^{tree}"]);
    let intermediate = git_out(
        &wt,
        &[
            "commit-tree",
            &target_tree,
            "-p",
            &before,
            "-m",
            "intermediate",
        ],
    );
    let successor = git_out(
        &wt,
        &[
            "commit-tree",
            &approved_tree,
            "-p",
            &intermediate,
            "-m",
            "successor",
        ],
    );
    git(&wt, &["reset", "--hard", &successor]);
    stdout(repo.arc(&wt).args(["snapshot", &id, "--verify"]));
    approve(&repo, &id);
    assert_ne!(approved, successor);
    let recorded = events(&repo, &id);
    let real_git =
        String::from_utf8(Command::new("which").arg("git").output().unwrap().stdout).unwrap();
    let bin = repo.home.join("race-bin");
    fs::create_dir_all(&bin).unwrap();
    let wrapper = bin.join("git");
    fs::write(&wrapper, format!(r#"#!/bin/sh
if {{ [ "$1" = merge ] && [ "$2" = --ff-only ]; }} || {{ [ "$1" = update-ref ] && [ "$2" = -m ]; }}; then
    '{git}' update-ref refs/heads/master '{intermediate}' '{before}' || exit 1
fi
exec '{git}' "$@"
"#, git = real_git.trim())).unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    repo.arc(&repo.root)
        .args(["integrate", &id])
        .env(
            "PATH",
            format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()),
        )
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "no integration event was recorded",
        ));
    assert_eq!(repo.head(&repo.root), intermediate);
    assert_eq!(events(&repo, &id), recorded);
}

/// Claim: when a fast-forward lands but publishing its closure fails in an
/// unknown state, integrate fails naming the target ref it moved and the
/// publication state, and records no integration. Rejects reporting the
/// published fast-forward as success or as nothing having happened.
#[test]
fn fast_forward_closure_publication_failure_reports_recovery() {
    closure_publication_failure("unknown");
}

#[test]
fn fast_forward_closure_fsync_failure_reports_published_event() {
    closure_publication_failure("published");
}

#[test]
fn fast_forward_closure_append_failure_reports_absent_event() {
    closure_publication_failure("absent");
}

fn closure_publication_failure(publication: &str) {
    use std::os::unix::fs::PermissionsExt;
    let repo = repo_with_gates();
    let (id, wt) = approved_change(&repo, "publication-failure", "ff.txt", "ff\n");
    let approved = repo.head(&wt);
    let dir = repo.root.join(".git/arc/changes").join(&id).join("events");
    let backup = repo.home.join("saved-events");
    let real_git =
        String::from_utf8(Command::new("which").arg("git").output().unwrap().stdout).unwrap();
    let action = match publication {
        "unknown" => format!(
            "mv '{}' '{}' && printf blocked > '{}'",
            dir.display(),
            backup.display(),
            dir.display()
        ),
        "published" => format!("chmod 300 '{}'", dir.display()),
        "absent" => format!("chmod 500 '{}'", dir.display()),
        _ => unreachable!(),
    };
    let bin = repo.home.join("publication-bin");
    fs::create_dir_all(&bin).unwrap();
    let wrapper = bin.join("git");
    fs::write(
        &wrapper,
        format!(
            r#"#!/bin/sh
if {{ [ "$1" = merge ] && [ "$2" = --ff-only ]; }} || [ "$1" = read-tree ]; then
    '{git}' "$@" || exit $?
    {action} || exit 1
    exit 0
fi
exec '{git}' "$@"
"#,
            git = real_git.trim(),
            action = action
        ),
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    repo.arc(&repo.root)
        .args(["integrate", &id])
        .env(
            "PATH",
            format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()),
        )
        .assert()
        .failure()
        .stderr(predicates::str::contains("closure publication"))
        .stderr(predicates::str::contains(format!(
            "refs/heads/master={approved}"
        )))
        .stderr(predicates::str::contains(format!(
            "publication state={publication}"
        )));
    assert_eq!(repo.head(&repo.root), approved);
    if publication == "unknown" {
        fs::remove_file(&dir).unwrap();
        fs::rename(&backup, &dir).unwrap();
    } else {
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    }
    assert_eq!(
        events(&repo, &id)
            .iter()
            .any(|e| e["event_type"] == "change-integrated"),
        publication == "published"
    );
}

fn destination_policy(repo: &Repo, text: &str) {
    git(&repo.root, &["checkout", "-b", "destination"]);
    fs::write(repo.root.join(".arc/policy.toml"), text).unwrap();
    git(&repo.root, &["add", ".arc/policy.toml"]);
    git(&repo.root, &["commit", "-m", "declare destination policy"]);
    git(&repo.root, &["checkout", "master"]);
}

#[test]
fn into_enforces_destination_declared_actor() {
    let repo = repo_with_gates();
    destination_policy(&repo, "[policy]\nrequire_declared_actor=true\n");
    let destination = git_out(&repo.root, &["rev-parse", "destination"]);
    let (id, _) = approved_change_based_on(
        &repo,
        "destination-actor",
        "ff.txt",
        "ff\n",
        &[],
        Some(&destination),
    );
    let recorded = events(&repo, &id);
    repo.arc(&repo.root)
        .args(["integrate", &id, "--into", "destination"])
        .env_remove("ARC_ACTOR")
        .assert()
        .failure()
        .stderr(predicates::str::contains("declared actor"));
    assert_eq!(
        git_out(&repo.root, &["rev-parse", "destination"]),
        destination
    );
    assert_eq!(events(&repo, &id), recorded);
}

#[test]
fn into_uses_destination_contribution_and_basis() {
    let repo = repo_with_gates();
    destination_policy(
        &repo,
        "[contribution]\nhistory='preserve'\n[policy]\nrequire_declared_actor=true\n",
    );
    let destination = git_out(&repo.root, &["rev-parse", "destination"]);
    let (id, _) = approved_change_based_on(
        &repo,
        "destination-send",
        "ff.txt",
        "ff\n",
        &[],
        Some(&destination),
    );
    let plan = json_stdout(repo.arc(&repo.root).args([
        "integrate",
        &id,
        "--into",
        "destination",
        "--dry-run",
        "--json",
    ]));
    assert_eq!(
        plan["authorization"]["policy"]["require_declared_actor"],
        true
    );
    stdout(
        repo.arc(&repo.root)
            .args(["integrate", &id, "--into", "destination"]),
    );
    assert_eq!(
        git_out(&repo.root, &["rev-parse", "destination"]),
        destination
    );
    let send = events(&repo, &id)
        .into_iter()
        .find(|e| e["event_type"] == "ready-to-send")
        .unwrap();
    assert_eq!(
        send["authorization"]["policy"]["require_declared_actor"],
        true
    );
}

#[test]
fn queue_projects_supersession_successor_closure() {
    let repo = repo_with_gates();
    let (old, _) = approved_change(&repo, "superseded-base", "old.txt", "old\n");
    let (successor, wt) = approved_change(&repo, "successor-base", "first.txt", "first\n");
    stdout(
        repo.arc(&repo.root)
            .args(["close", &old, "--superseded", &successor]),
    );
    let head = repo.head(&wt);
    let (dependent, _) = approved_change_based_on(
        &repo,
        "supersession-dependent",
        "second.txt",
        "second\n",
        &[&old],
        Some(&head),
    );
    stdout(
        repo.arc(&repo.root)
            .args(["integrate", &successor, &dependent, "--dry-run"]),
    );
    stdout(
        repo.arc(&repo.root)
            .args(["integrate", &successor, &dependent]),
    );
}

#[test]
fn verify_against_uses_destination_gates_and_integration_basis() {
    let repo = repo_with_gates();
    git(&repo.root, &["checkout", "-b", "destination"]);
    fs::write(
        repo.root.join(".arc/gates.toml"),
        "[gates.destination]\ncommand='true'\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/gates.toml"]);
    git(&repo.root, &["commit", "-m", "declare destination gates"]);
    let destination = repo.head(&repo.root);
    git(&repo.root, &["checkout", "master"]);
    let (id, wt) = approved_change_based_on(
        &repo,
        "destination-gates",
        "ff.txt",
        "ff\n",
        &[],
        Some(&destination),
    );
    repo.arc(&repo.root)
        .args(["integrate", &id, "--into", "destination"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("destination"));
    stdout(
        repo.arc(&wt)
            .args(["verify", &id, "--against", "destination"]),
    );
    stdout(
        repo.arc(&repo.root)
            .args(["integrate", &id, "--into", "destination"]),
    );
    let closure = events(&repo, &id)
        .into_iter()
        .find(|e| e["event_type"] == "change-integrated")
        .unwrap();
    let gates = closure["authorization"]["gates"].as_object().unwrap();
    assert!(gates.contains_key("destination"), "{closure}");
    assert!(!gates.contains_key("smoke"), "{closure}");
}

#[test]
fn fast_forward_checkout_failure_preserves_competing_move() {
    use std::os::unix::fs::PermissionsExt;
    let repo = repo_with_gates();
    let before = repo.head(&repo.root);
    let index = git_out(&repo.root, &["write-tree"]);
    let (id, wt) = approved_change(&repo, "rollback-race", "ff.txt", "ff\n");
    let approved = repo.head(&wt);
    let competitor = git_out(
        &repo.root,
        &["commit-tree", &index, "-p", &before, "-m", "competing"],
    );
    let recorded = events(&repo, &id);
    let real_git =
        String::from_utf8(Command::new("which").arg("git").output().unwrap().stdout).unwrap();
    let bin = repo.home.join("rollback-bin");
    fs::create_dir_all(&bin).unwrap();
    let wrapper = bin.join("git");
    fs::write(
        &wrapper,
        format!(
            r#"#!/bin/sh
if [ "$1" = read-tree ]; then
    '{git}' update-ref refs/heads/master '{competitor}' '{approved}' || exit 1
    exit 1
fi
exec '{git}' "$@"
"#,
            git = real_git.trim()
        ),
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    repo.arc(&repo.root)
        .args(["integrate", &id])
        .env(
            "PATH",
            format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()),
        )
        .assert()
        .failure()
        .stderr(predicates::str::contains("guarded ref rollback failed"))
        .stderr(predicates::str::contains(format!(
            "refs/heads/master={competitor}"
        )))
        .stderr(predicates::str::contains(format!("index tree={index}")));
    assert_eq!(repo.head(&repo.root), competitor);
    assert_eq!(git_out(&repo.root, &["write-tree"]), index);
    assert!(!repo.root.join("ff.txt").exists());
    assert_eq!(events(&repo, &id), recorded);
}

#[test]
fn third_round_destination_tag_cannot_shadow_history() {
    let repo = repo_with_gates();
    style_policy(&repo, "[integration]\nhistory='squash'\n");
    let (id, wt) = approved_change(&repo, "shadow", "one.txt", "one\n");
    repo.commit(
        &wt,
        ".arc/policy.toml",
        "[integration]\nhistory='preserve'\nshapes=['no-ff']\n",
        "feat: two",
    );
    stdout(repo.arc(&wt).args(["snapshot", &id]));
    stdout(repo.arc(&wt).args(["verify", &id, "--gate", "smoke"]));
    stdout(repo.arc(&wt).args(["review", &id, "--verdict", "approved"]));
    let check = stdout_any_status(repo.arc(&repo.root).args(["check", &id, "--json"]));
    let target = repo.head(&repo.root);
    git(&repo.root, &["tag", "master", &repo.head(&wt)]);
    assert_eq!(
        check,
        stdout_any_status(repo.arc(&repo.root).args(["check", &id, "--json"]))
    );
    for args in [
        vec!["integrate", &id],
        vec!["integrate", &id, "--dry-run"],
        vec!["integrate", "--tag", "series"],
        vec!["integrate", "--tag", "series", "--dry-run"],
    ] {
        let out = repo.arc(&repo.root).args(args).output().unwrap();
        assert!(
            !out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(text.contains("integration history is squash"), "{text}");
        assert_eq!(repo.head(&repo.root), target);
    }
}

#[test]
fn third_round_queue_history_preflight_preserves_conflicting_checkout() {
    let repo = repo_with_gates();
    style_policy(
        &repo,
        "[integration]\nhistory='squash'\n[defaults.integration]\nshape='no-ff'\n",
    );
    let (id, wt) = approved_change(&repo, "preflight", "README.md", "change\n");
    repo.commit(&wt, "extra.txt", "extra\n", "feat: extra");
    stdout(repo.arc(&wt).args(["snapshot", &id]));
    stdout(repo.arc(&wt).args(["review", &id, "--verdict", "approved"]));
    repo.commit(&repo.root, "README.md", "target\n", "feat: target");
    let head = repo.head(&wt);
    let before = events(&repo, &id);
    let refs = git_out(&repo.root, &["show-ref"]);
    let out = stdout_any_status(repo.arc(&repo.root).args(["integrate", "--tag", "series"]));
    assert!(out.contains("integration history is squash"), "{out}");
    assert_eq!(repo.head(&wt), head);
    assert_eq!(events(&repo, &id), before);
    assert_eq!(git_out(&repo.root, &["show-ref"]), refs);
    assert!(git_out(&wt, &["status", "--porcelain"]).is_empty());
    assert!(git_out(&wt, &["rev-parse", "--git-path", "rebase-merge"])
        .lines()
        .all(|p| !Path::new(p).exists()));
}

#[test]
fn third_round_divergent_queue_projection_is_conditional() {
    let repo = repo_with_gates();
    style_policy(
        &repo,
        "[integration]\nhistory='squash'\n[defaults.integration]\nshape='no-ff'\n",
    );
    let (a, _) = approved_change(&repo, "project-a", "a.txt", "a\n");
    let (b, wt) = approved_change_blocked_by(&repo, "project-b", "b.txt", "b\n", &[&a]);
    let (c, _) = approved_change_based_on(
        &repo,
        "project-c",
        "c.txt",
        "c\n",
        &[&b],
        Some(&repo.head(&wt)),
    );
    let out = stdout(
        repo.arc(&repo.root)
            .args(["integrate", &a, &b, &c, "--dry-run"]),
    );
    assert!(out.contains(&format!("would land: {c}")), "{out}");
    assert!(out.contains("conditional"), "{out}");
    stdout(repo.arc(&repo.root).args(["integrate", &a, &b, &c]));
}

#[test]
fn third_round_queue_history_preflight_prevents_gate_synthesis() {
    let repo = repo_with_gates();
    style_policy(
        &repo,
        "[integration]\nhistory='squash'\n[defaults.integration]\nshape='no-ff'\n",
    );
    let (id, wt) = approved_change(&repo, "no-synthesis", "one.txt", "one\n");
    repo.commit(&wt, "two.txt", "two\n", "feat: two");
    stdout(repo.arc(&wt).args(["snapshot", &id]));
    stdout(repo.arc(&wt).args(["review", &id, "--verdict", "approved"]));
    let before = events(&repo, &id);
    let refs = git_out(&repo.root, &["show-ref"]);
    let out = stdout_any_status(repo.arc(&repo.root).args(["integrate", "--tag", "series"]));
    assert!(out.contains("integration history is squash"), "{out}");
    assert_eq!(events(&repo, &id), before);
    assert_eq!(git_out(&repo.root, &["show-ref"]), refs);
}

#[test]
fn third_round_queue_merged_policy_checks_are_conditional() {
    let repo = repo_with_gates();
    style_policy(
        &repo,
        "[integration]\nhistory='squash'\n[defaults.integration]\nshape='no-ff'\n",
    );
    let (a, _) = approved_change(&repo, "policy-a", "a.txt", "a\n");
    let (b, wt) = approved_change_blocked_by(
        &repo,
        "policy-b",
        ".arc/policy.toml",
        "[integration]\nhistory='preserve'\n[defaults.integration]\nshape='no-ff'\n",
        &[&a],
    );
    let (c, wt) = approved_change_based_on(
        &repo,
        "policy-c",
        "c.txt",
        "c\n",
        &[&b],
        Some(&repo.head(&wt)),
    );
    repo.commit(&wt, "extra.txt", "extra\n", "feat: extra");
    stdout(repo.arc(&wt).args(["snapshot", &c]));
    stdout(repo.arc(&wt).args(["verify", &c, "--gate", "smoke"]));
    stdout(repo.arc(&wt).args(["review", &c, "--verdict", "approved"]));
    let out = stdout(
        repo.arc(&repo.root)
            .args(["integrate", &a, &b, &c, "--dry-run"]),
    );
    assert!(out.contains("merged policy"), "{out}");
    assert!(out.contains(&format!("would land: {c}")), "{out}");
    stdout(repo.arc(&repo.root).args(["integrate", &a, &b, &c]));
}

#[test]
fn third_round_destination_tag_allows_valid_branch_integration() {
    for shape in ["ff-only", "no-ff"] {
        for queue in [false, true] {
            let repo = repo_with_gates();
            style_policy(&repo, "[integration]\nhistory='squash'\n");
            let (id, wt) = approved_change(&repo, "valid-shadow", "one.txt", "one\n");
            let target = repo.head(&repo.root);
            let head = repo.head(&wt);
            git(&repo.root, &["tag", "master", &head]);
            stdout(repo.arc(&repo.root).args(["check", &id, "--shape", shape]));
            let plan = json_stdout(repo.arc(&repo.root).args([
                "integrate",
                &id,
                "--shape",
                shape,
                "--dry-run",
                "--json",
            ]));
            assert_eq!(plan["target_revision"], target);
            let selected = if queue {
                vec!["--tag", "series"]
            } else {
                vec![id.as_str()]
            };
            let mut args = vec!["integrate", "--shape", shape];
            args.extend(selected);
            let mut dry = args.clone();
            dry.push("--dry-run");
            stdout(repo.arc(&repo.root).args(dry));
            stdout(repo.arc(&repo.root).args(args));
            assert_eq!(
                git_out(&repo.root, &["symbolic-ref", "HEAD"]),
                "refs/heads/master"
            );
            git(
                &repo.root,
                &["merge-base", "--is-ancestor", &head, "refs/heads/master"],
            );
        }
    }
}

#[test]
fn third_round_queue_known_lifecycle_blockers_precede_preparation() {
    for blocker in ["hold", "iterating"] {
        let repo = repo_with_gates();
        let (id, wt) = approved_change(&repo, "lifecycle-preflight", "one.txt", "one\n");
        repo.commit(&wt, "two.txt", "two\n", "feat: two");
        stdout(repo.arc(&wt).args(["snapshot", &id]));
        stdout(repo.arc(&wt).args(["review", &id, "--verdict", "approved"]));
        if blocker == "hold" {
            stdout(repo.arc(&wt).args(["hold", &id, "--reason", "waiting"]));
        } else {
            stdout(repo.arc(&wt).args(["iterating", &id]));
        }
        let before = events(&repo, &id);
        let refs = git_out(&repo.root, &["show-ref"]);
        let out = repo
            .arc(&repo.root)
            .args(["integrate", "--tag", "series", "--shape", "no-ff"])
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert_eq!(events(&repo, &id), before);
        assert_eq!(git_out(&repo.root, &["show-ref"]), refs);
    }
}

#[test]
fn cleanup_safety_post_checkout_replacement_is_unowned_and_kept() {
    use std::os::unix::fs::PermissionsExt;
    let repo = repo_with_gates();
    let hook = repo.root.join(".git/hooks/post-checkout");
    fs::write(
        &hook,
        r#"#!/bin/sh
set -eu
hook=$(git rev-parse --git-path hooks/post-checkout)
chmod -x "$hook"
original=$(pwd)
moved="${original}-moved"
git worktree move "$original" "$moved"
cd "$moved"
git checkout --detach
git worktree add "$original" arc/hook-replacement
"#,
    )
    .unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    let (id, wt) = approved_change(&repo, "hook-replacement", "change.txt", "change\n");
    let admin = PathBuf::from(git_out(&wt, &["rev-parse", "--absolute-git-dir"]));
    assert!(
        !admin.join("arc-owner").exists(),
        "replacement must not receive ownership"
    );
    let state = json_stdout(repo.arc(&repo.root).args(["show", &id, "--json"]));
    assert_eq!(state["worktree_created"], false);
    let out = stdout(repo.arc(&repo.root).args(["integrate", &id, "--cleanup"]));
    assert!(wt.exists(), "{out}");
    let moved = repo.home.join(".worktrees/repo-hook-replacement-moved");
    assert!(moved.exists());
    let moved_admin = PathBuf::from(git_out(&moved, &["rev-parse", "--absolute-git-dir"]));
    let owner: serde_json::Value =
        serde_json::from_slice(&fs::read(moved_admin.join("arc-owner")).unwrap()).unwrap();
    assert_eq!(owner["change_id"], id);
    assert!(state["worktree_owner_token"].is_null());
    assert!(out.contains("kept"), "{out}");
}

#[test]
fn destination_actor_policy_is_fresh_after_target_lock() {
    let repo = repo_with_gates();
    destination_policy(&repo, "[policy]\nrequire_declared_actor=true\n");
    let strict = git_out(&repo.root, &["rev-parse", "destination"]);
    let (id, _) =
        approved_change_based_on(&repo, "fresh-actor", "ff.txt", "ff\n", &[], Some(&strict));
    git(&repo.root, &["checkout", "destination"]);
    fs::write(
        repo.root.join(".arc/policy.toml"),
        "[policy]\nrequire_declared_actor=false\n",
    )
    .unwrap();
    git(&repo.root, &["commit", "-am", "permissive policy"]);
    git(&repo.root, &["checkout", "master"]);
    let recorded = events(&repo, &id);
    let lock = hold_target_lock(&repo, "destination");
    let mut child = spawn_arc_without_actor(
        &repo,
        &repo.root,
        &["integrate", &id, "--into", "destination"],
    );
    assert_waiting_on_transition_lock(&mut [&mut child]);
    git(
        &repo.root,
        &["update-ref", "refs/heads/destination", &strict],
    );
    lock.unlock().unwrap();
    assert!(!wait_for_exit(&mut child).success());
    assert_eq!(git_out(&repo.root, &["rev-parse", "destination"]), strict);
    assert_eq!(events(&repo, &id), recorded);
}

#[test]
fn ready_to_send_reuse_requires_destination_and_authorization() {
    let repo = repo_with_gates();
    destination_policy(&repo, "[contribution]\nhistory='preserve'\n");
    let earlier = git_out(&repo.root, &["rev-parse", "destination"]);
    git(&repo.root, &["checkout", "destination"]);
    git(
        &repo.root,
        &["commit", "--allow-empty", "-m", "destination revision"],
    );
    git(&repo.root, &["checkout", "master"]);
    let destination = git_out(&repo.root, &["rev-parse", "destination"]);
    git(&repo.root, &["branch", "receiver", &destination]);
    let (id, wt) = approved_change_based_on(
        &repo,
        "send-coordinates",
        "ff.txt",
        "ff\n",
        &[],
        Some(&destination),
    );
    for target in ["destination", "receiver", "receiver"] {
        stdout(
            repo.arc(&repo.root)
                .args(["integrate", &id, "--into", target]),
        );
    }
    let sends: Vec<_> = events(&repo, &id)
        .into_iter()
        .filter(|e| e["event_type"] == "ready-to-send")
        .collect();
    assert_eq!(sends.len(), 2);
    assert_eq!(sends[0]["target_branch"], "destination");
    assert_eq!(sends[1]["target_branch"], "receiver");
    assert_eq!(sends[1]["target_revision"], destination);
    let state = json_stdout(repo.arc(&repo.root).args(["show", &id, "--json"]));
    assert_eq!(state["ready_to_send"]["target_branch"], "receiver");
    assert_eq!(
        state["ready_to_send"]["authorization"],
        sends[1]["authorization"]
    );
    git(&repo.root, &["update-ref", "refs/heads/receiver", &earlier]);
    stdout(
        repo.arc(&repo.root)
            .args(["integrate", &id, "--into", "receiver"]),
    );
    stdout(
        repo.arc(&wt)
            .args(["verify", &id, "--against", "receiver", "--rerun"]),
    );
    stdout(
        repo.arc(&repo.root)
            .args(["integrate", &id, "--into", "receiver"]),
    );
    stdout(repo.arc(&wt).args(["snapshot", &id, "--verify"]));
    approve(&repo, &id);
    stdout(
        repo.arc(&repo.root)
            .args(["integrate", &id, "--into", "receiver"]),
    );
    let sends: Vec<_> = events(&repo, &id)
        .into_iter()
        .filter(|e| e["event_type"] == "ready-to-send")
        .collect();
    assert_eq!(sends.len(), 5);
    assert_eq!(sends[2]["target_revision"], earlier);
    assert_ne!(sends[2]["authorization"], sends[3]["authorization"]);
    assert_ne!(sends[3]["authorization"], sends[4]["authorization"]);
    let event_path = repo
        .root
        .join(".git/arc/changes")
        .join(&id)
        .join("events")
        .join(format!("{}.json", sends[4]["event_id"].as_str().unwrap()));
    let mut legacy = sends[4].clone();
    legacy.as_object_mut().unwrap().remove("target_branch");
    legacy.as_object_mut().unwrap().remove("target_revision");
    fs::write(&event_path, serde_json::to_vec(&legacy).unwrap()).unwrap();
    stdout(
        repo.arc(&repo.root)
            .args(["integrate", &id, "--into", "receiver"]),
    );
    let sends: Vec<_> = events(&repo, &id)
        .into_iter()
        .filter(|e| e["event_type"] == "ready-to-send")
        .collect();
    assert_eq!(sends.len(), 6);
    let event_path = repo
        .root
        .join(".git/arc/changes")
        .join(&id)
        .join("events")
        .join(format!("{}.json", sends[5]["event_id"].as_str().unwrap()));
    let mut mismatched = sends[5].clone();
    mismatched["patchset_id"] = "older-patchset".into();
    fs::write(&event_path, serde_json::to_vec(&mismatched).unwrap()).unwrap();
    stdout(
        repo.arc(&repo.root)
            .args(["integrate", &id, "--into", "receiver"]),
    );
    assert_eq!(
        events(&repo, &id)
            .iter()
            .filter(|e| e["event_type"] == "ready-to-send")
            .count(),
        7
    );
}

#[test]
fn authorization_confirmation_enforces_fresh_destination_actor_policy() {
    let repo = repo_with_gates();
    let counter = repo.home.join("probe-count");
    let probe = repo.home.join("probe.sh");
    let enabled = repo.home.join("enable-policy-change");
    let operator_policy = repo.root.join(".git/arc/operator-policy.toml");
    fs::write(&counter, "0").unwrap();
    fs::write(
        &probe,
        format!(
            r#"count=$(cat '{counter}')
count=$((count + 1))
printf '%s' "$count" > '{counter}'
if [ "$count" = 2 ] && [ -f '{enabled}' ]; then
    printf '[policy]\nrequire_declared_actor=true\n' > '{policy}'
fi
printf 'stable environment\n'
"#,
            counter = counter.display(),
            policy = operator_policy.display(),
            enabled = enabled.display()
        ),
    )
    .unwrap();
    fs::write(
        repo.root.join(".arc/gates.toml"),
        format!(
            "[gates.smoke]\ncommand='test -f README.md'\nenvironment=\"sh '{}'\"\n",
            probe.display()
        ),
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/gates.toml"]);
    git(&repo.root, &["commit", "-m", "gate environment probe"]);
    let (id, _) = approved_change(&repo, "confirmation-actor", "ff.txt", "ff\n");
    fs::write(&counter, "0").unwrap();
    fs::write(&enabled, "enabled").unwrap();
    let recorded = events(&repo, &id);
    let before = repo.head(&repo.root);
    repo.arc(&repo.root)
        .args(["integrate", &id])
        .env_remove("ARC_ACTOR")
        .assert()
        .failure()
        .stderr(predicates::str::contains("declared actor"));
    assert_eq!(fs::read_to_string(&counter).unwrap(), "2");
    assert_eq!(repo.head(&repo.root), before);
    assert_eq!(events(&repo, &id), recorded);
}

/// Claim: the confirmation reads the ledger afresh, so a prerequisite that
/// stops satisfying the change after the readiness report read it refuses the
/// merge. Rejects a confirmation answered from the readiness observation,
/// which would merge on a dependency the ledger no longer records as landed.
#[test]
fn authorization_confirmation_reads_prerequisites_afresh() {
    let repo = repo_with_gates();
    let counter = repo.home.join("probe-count");
    let probe = repo.home.join("probe.sh");
    let moved = repo.home.join("prerequisite-closure.json");
    let closure_path = repo.home.join("closure-path");
    fs::write(&counter, "0").unwrap();
    fs::write(
        &probe,
        format!(
            r#"count=$(cat '{counter}')
count=$((count + 1))
printf '%s' "$count" > '{counter}'
if [ "$count" = 1 ] && [ -f '{closure_path}' ]; then
    mv "$(cat '{closure_path}')" '{moved}'
fi
printf 'stable environment\n'
"#,
            counter = counter.display(),
            closure_path = closure_path.display(),
            moved = moved.display(),
        ),
    )
    .unwrap();
    fs::write(
        repo.root.join(".arc/gates.toml"),
        format!(
            "[gates.smoke]\ncommand='test -f README.md'\nenvironment=\"sh '{}'\"\n",
            probe.display()
        ),
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/gates.toml"]);
    git(&repo.root, &["commit", "-m", "gate environment probe"]);
    let (prerequisite, _) = approved_change(&repo, "prerequisite", "p.txt", "p\n");
    let (id, _) = approved_change_based_on(
        &repo,
        "dependent",
        "d.txt",
        "d\n",
        &[&prerequisite],
        Some("arc/prerequisite"),
    );
    stdout(repo.arc(&repo.root).args(["integrate", &prerequisite]));
    let closure = fs::read_dir(event_dir(&repo, &prerequisite))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            let event: serde_json::Value =
                serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
            event["event_type"] == "change-integrated"
        })
        .expect("the prerequisite's integration is an event");
    fs::write(&closure_path, closure.to_str().unwrap()).unwrap();
    fs::write(&counter, "0").unwrap();
    let recorded = events(&repo, &id);
    let before = repo.head(&repo.root);
    repo.arc(&repo.root)
        .args(["integrate", &id])
        .assert()
        .failure()
        .stderr(predicates::str::contains("configuration changed"));
    assert!(moved.exists(), "the probe moved the prerequisite's closure");
    assert_eq!(fs::read_to_string(&counter).unwrap(), "2");
    assert_eq!(repo.head(&repo.root), before);
    assert_eq!(events(&repo, &id), recorded);
}

#[test]
fn takeover_hook_failures_report_transition_state() {
    use std::os::unix::fs::PermissionsExt;
    for action in ["exit 1", "git update-ref refs/heads/master HEAD~1"] {
        let repo = repo_with_gates();
        let (id, wt) = approved_change(&repo, "takeover-recovery", "ff.txt", "ff\n");
        git(&repo.root, &["checkout", "-b", "parking"]);
        let hook = repo.root.join(".git/hooks/post-checkout");
        fs::write(&hook, format!("#!/bin/sh\n{action}\n")).unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
        let recorded = events(&repo, &id);
        repo.arc(&repo.root)
            .args(["integrate", &id])
            .assert()
            .failure()
            .stderr(predicates::str::contains("refs/heads/master="))
            .stderr(predicates::str::contains("checkout HEAD="))
            .stderr(predicates::str::contains("index tree="))
            .stderr(predicates::str::contains("checkout status="));
        assert_eq!(git_out(&wt, &["branch", "--show-current"]), "master");
        assert_eq!(events(&repo, &id), recorded);
    }
}

#[test]
fn initialized_gitlink_change_refuses_before_fast_forward() {
    let repo = repo_with_gates();
    let sub = repo.home.join("sub-source");
    fs::create_dir_all(&sub).unwrap();
    git(&sub, &["init"]);
    git(&sub, &["config", "user.name", "Fixture"]);
    git(&sub, &["config", "user.email", "fixture@example.invalid"]);
    repo.commit(&sub, "sub.txt", "one\n", "sub one");
    git(
        &repo.root,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            sub.to_str().unwrap(),
            "sub",
        ],
    );
    git(&repo.root, &["commit", "-am", "add submodule"]);
    let before = repo.head(&repo.root);
    repo.commit(&sub, "sub.txt", "two\n", "sub two");
    let second = repo.head(&sub);
    let (id, wt) = approved_change(&repo, "gitlink-refusal", "ff.txt", "ff\n");
    git(
        &wt,
        &[
            "update-index",
            "--cacheinfo",
            &format!("160000,{second},sub"),
        ],
    );
    git(&wt, &["commit", "-m", "advance gitlink"]);
    stdout(repo.arc(&wt).args(["snapshot", &id, "--verify"]));
    approve(&repo, &id);
    git(&repo.root, &["config", "diff.ignoreSubmodules", "all"]);
    git(&repo.root, &["config", "submodule.sub.ignore", "all"]);
    let recorded = events(&repo, &id);
    for flags in [vec!["--dry-run"], vec!["--dry-run", "--json"]] {
        let mut args = vec!["integrate", &id];
        args.extend(flags);
        repo.arc(&repo.root)
            .args(args)
            .assert()
            .failure()
            .stderr(predicates::str::contains("initialized submodules"));
        assert_eq!(repo.head(&repo.root), before);
        assert_eq!(events(&repo, &id), recorded);
    }
    repo.arc(&repo.root)
        .args(["integrate", &id])
        .assert()
        .failure()
        .stderr(predicates::str::contains("initialized submodules"))
        .stderr(predicates::str::contains("sub"))
        .stderr(predicates::str::contains("--shape no-ff"));
    assert_eq!(repo.head(&repo.root), before);
    assert_eq!(events(&repo, &id), recorded);
    stdout(
        repo.arc(&repo.root)
            .args(["integrate", &id, "--shape", "no-ff"]),
    );
    assert!(events(&repo, &id)
        .iter()
        .any(|event| event["event_type"] == "change-integrated"));
}

#[test]
fn fast_forward_mutation_hooks_report_each_boundary() {
    use std::os::unix::fs::PermissionsExt;
    for boundary in ["ref", "checkout", "verification", "publication"] {
        let repo = repo_with_gates();
        let (id, wt) = approved_change(&repo, "mutation-boundary", "ff.txt", "ff\n");
        let approved = repo.head(&wt);
        let before = repo.head(&repo.root);
        let index = git_out(&repo.root, &["write-tree"]);
        let recorded = events(&repo, &id);
        let marker = repo.home.join("advanced");
        let post_index = repo.root.join(".git/hooks/post-index-change");
        fs::write(
            &post_index,
            format!(
                "#!/bin/sh\nif [ -f '{}' ]; then printf 'competing edit\\n' > ff.txt; fi\n",
                marker.display()
            ),
        )
        .unwrap();
        if boundary == "verification" {
            fs::set_permissions(&post_index, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let event_dir = repo.root.join(".git/arc/changes").join(&id).join("events");
        let backup = repo.home.join("saved-events");
        let action = match boundary {
            "ref" => "exit 1".to_string(),
            "checkout" => "printf 'competing file\\n' > ff.txt".to_string(),
            "verification" => format!("touch '{}'", marker.display()),
            "publication" => format!(
                "mv '{}' '{}' && printf blocked > '{}'",
                event_dir.display(),
                backup.display(),
                event_dir.display()
            ),
            _ => unreachable!(),
        };
        let phase = if boundary == "ref" {
            "prepared"
        } else {
            "committed"
        };
        let hook = repo.root.join(".git/hooks/reference-transaction");
        fs::write(
            &hook,
            format!(
                r#"#!/bin/sh
[ "$1" = {phase} ] || exit 0
while read old new ref; do
    if [ "$ref" = refs/heads/master ] && [ "$new" = '{approved}' ]; then
        {action}
    fi
done
"#
            ),
        )
        .unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
        repo.arc(&repo.root)
            .args(["integrate", &id])
            .assert()
            .failure()
            .stderr(predicates::str::contains("refs/heads/master="))
            .stderr(predicates::str::contains("checkout HEAD="))
            .stderr(predicates::str::contains("index tree="))
            .stderr(predicates::str::contains("checkout status="));
        if boundary == "publication" {
            fs::remove_file(&event_dir).unwrap();
            fs::rename(&backup, &event_dir).unwrap();
        }
        assert_eq!(events(&repo, &id), recorded, "{boundary}");
        if matches!(boundary, "ref" | "checkout") {
            assert_eq!(repo.head(&repo.root), before, "{boundary}");
            assert_eq!(git_out(&repo.root, &["write-tree"]), index, "{boundary}");
        } else {
            assert_eq!(repo.head(&repo.root), approved, "{boundary}");
        }
        if matches!(boundary, "checkout" | "verification") {
            assert!(fs::read_to_string(repo.root.join("ff.txt"))
                .unwrap()
                .contains("competing"));
        }
    }
}

#[test]
fn no_ff_hook_failures_preserve_work_and_report_recovery() {
    use std::os::unix::fs::PermissionsExt;
    for (name, action) in [
        (
            "pre-merge-commit",
            "printf 'competing edit\\n' > ff.txt; exit 1",
        ),
        ("post-merge", "git update-ref refs/heads/master HEAD~1"),
    ] {
        let repo = repo_with_gates();
        let (id, _) = approved_change(&repo, "merge-hook-recovery", "ff.txt", "ff\n");
        let recorded = events(&repo, &id);
        let hook = repo.root.join(".git/hooks").join(name);
        fs::write(&hook, format!("#!/bin/sh\n{action}\n")).unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
        repo.arc(&repo.root)
            .args(["integrate", &id, "--shape", "no-ff"])
            .assert()
            .failure()
            .stderr(predicates::str::contains("refs/heads/master="))
            .stderr(predicates::str::contains("checkout HEAD="))
            .stderr(predicates::str::contains("index tree="))
            .stderr(predicates::str::contains("checkout status="));
        assert_eq!(events(&repo, &id), recorded);
        if name == "pre-merge-commit" {
            assert_eq!(
                fs::read_to_string(repo.root.join("ff.txt")).unwrap(),
                "competing edit\n"
            );
        }
    }
}

/// Invariant I8. Claim: final authorization reads the destination's current
/// actor policy. Rejects an earlier cached ref hiding a concurrent advance to
/// a destination that requires a declared actor.
#[test]
fn final_destination_actor_policy_refuses_concurrent_advance() {
    use std::os::unix::fs::PermissionsExt;
    let repo = repo_with_gates();
    let counter = repo.home.join("probe-count");
    let probe = repo.home.join("probe.sh");
    let enabled = repo.home.join("enable-advance");
    let armed = repo.home.join("advance-armed");
    fs::write(&counter, "0").unwrap();
    fs::write(
        &probe,
        format!(
            r#"count=$(cat '{counter}')
count=$((count + 1))
printf '%s' "$count" > '{counter}'
if [ "$count" = 2 ] && [ -f '{enabled}' ]; then touch '{armed}'; fi
printf 'stable environment\n'
"#,
            counter = counter.display(),
            enabled = enabled.display(),
            armed = armed.display()
        ),
    )
    .unwrap();
    fs::write(
        repo.root.join(".arc/gates.toml"),
        format!(
            "[gates.smoke]\ncommand='test -f README.md'\nenvironment=\"sh '{}'\"\n",
            probe.display()
        ),
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/gates.toml"]);
    git(&repo.root, &["commit", "-m", "gate environment probe"]);
    let before = repo.head(&repo.root);
    let (id, wt) = approved_change(&repo, "final-actor", "ff.txt", "ff\n");
    repo.commit(
        &wt,
        ".arc/policy.toml",
        "[policy]\nrequire_declared_actor=true\n",
        "require destination actor",
    );
    let advanced = repo.head(&wt);
    repo.commit(
        &wt,
        "after.txt",
        "approved descendant\n",
        "approved descendant",
    );
    stdout(repo.arc(&wt).args(["snapshot", &id, "--verify"]));
    approve(&repo, &id);
    let recorded = events(&repo, &id);
    fs::write(&counter, "0").unwrap();
    fs::write(&enabled, "enabled").unwrap();
    let real_git =
        String::from_utf8(Command::new("which").arg("git").output().unwrap().stdout).unwrap();
    let bin = repo.home.join("advance-bin");
    fs::create_dir_all(&bin).unwrap();
    let wrapper = bin.join("git");
    fs::write(
        &wrapper,
        format!(
            r#"#!/bin/sh
if [ "$1" = worktree ] && [ "$2" = list ] && [ -f '{armed}' ] && [ ! -f '{done}' ]; then
    touch '{done}'
    '{git}' read-tree -m -u '{before}' '{advanced}' || exit 1
    '{git}' update-ref refs/heads/master '{advanced}' '{before}' || exit 1
fi
exec '{git}' "$@"
"#,
            armed = armed.display(),
            done = repo.home.join("advanced").display(),
            git = real_git.trim()
        ),
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    repo.arc(&repo.root)
        .args(["integrate", &id])
        .env_remove("ARC_ACTOR")
        .env(
            "PATH",
            format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()),
        )
        .assert()
        .failure()
        .stderr(predicates::str::contains("declared actor"));
    assert!(repo.home.join("advanced").exists());
    assert_eq!(repo.head(&repo.root), advanced);
    assert_eq!(events(&repo, &id), recorded);
}

fn disposable_cleanup_fixture(rule: bool) -> (Repo, String, PathBuf) {
    let repo = repo_with_gates();
    repo.commit(
        &repo.root,
        ".gitignore",
        "target/\ndist-newstyle/\n.env\n",
        "test: ignore fixture artifacts",
    );
    if rule {
        fs::write(repo.home.join(".local/ai/arc/config.toml"), "[integration]\ncleanup=true\ndisposable=[{path='**/dist-newstyle', marker='cache/plan.json'}]\n").unwrap();
    }
    let id = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "artifact-cleanup",
        "--worktree",
    ])));
    let wt = repo.home.join(".worktrees/repo-artifact-cleanup");
    repo.commit(
        &wt,
        "change.txt",
        "change\n",
        "test: prepare artifact cleanup",
    );
    stdout(repo.arc(&wt).args(["snapshot", &id]));
    stdout(repo.arc(&wt).args(["verify", &id, "--gate", "smoke"]));
    stdout(repo.arc(&wt).args(["review", &id, "--verdict", "approved"]));
    (repo, id, wt)
}

fn fixture_cache_tag(wt: &Path, tag: &str) {
    fs::create_dir_all(wt.join("target/debug")).unwrap();
    fs::write(wt.join("target/debug/build-output"), "artifact").unwrap();
    fs::write(wt.join("target/CACHEDIR.TAG"), tag).unwrap();
}

const FIXTURE_CACHE_SIGNATURE: &str = "Signature: 8a477f597d28d172789f06886806bc55\n# cache\n";

#[test]
fn cleanup_failed_removal_recovers_history_beside_unregistered_residue() {
    use std::os::unix::fs::MetadataExt;
    let (repo, id, wt) = disposable_cleanup_fixture(false);
    fixture_cache_tag(&wt, FIXTURE_CACHE_SIGNATURE);
    let head = repo.head(&wt);
    let root = fs::metadata(&wt).unwrap();
    let admin = git_out(&wt, &["rev-parse", "--absolute-git-dir"]);
    let result = remove_with_sealed_cache(
        &wt,
        repo.arc(&repo.root).args(["integrate", &id, "--cleanup"]),
    );
    let out = String::from_utf8_lossy(&result.stdout);
    let err = String::from_utf8_lossy(&result.stderr);
    assert!(result.status.success(), "{err}");
    assert_eq!(repo.head(&repo.root), head);
    let history = events(&repo, &id);
    let landed = history
        .iter()
        .filter(|e| e["event_type"] == "change-integrated")
        .collect::<Vec<_>>();
    assert_eq!(landed.len(), 1);
    assert_eq!(landed[0]["integrated_commit"], head);
    assert!(
        !git_out(&repo.root, &["worktree", "list", "--porcelain"]).contains(wt.to_str().unwrap())
    );
    assert!(
        !out.contains("kept worktree")
            && !out.contains("deleted branch")
            && !out.contains("discarded "),
        "{out}"
    );
    let branch = "refs/heads/arc/artifact-cleanup";
    assert_eq!(git_out(&repo.root, &["rev-parse", branch]), head);
    assert!(
        err.contains("integration recorded") && err.contains("unregistered residue"),
        "{err}"
    );
    assert!(!err.contains("--force"), "{err}");
    let path = wt.display();
    let common = repo.root.join(".git");
    let command = err
        .lines()
        .find_map(|line| line.strip_prefix("recover: "))
        .expect("recovery command");
    let recovered = format!("{path}.arc-recovered");
    let common = common.display();
    assert_eq!(
        command,
        format!(
            "test \"$(stat -c %d:%i -- '{path}')\" = '{}:{}' && \
             test ! -e '{admin}' && test ! -L '{admin}' && \
             test \"$(git --git-dir='{common}' show-ref --verify --hash '{branch}')\" = '{head}' && \
             mkdir -m 700 -- '{recovered}' && git --git-dir='{common}' -c core.hooksPath=/dev/null \
             worktree add --detach -- '{recovered}' '{head}'",
            root.dev(), root.ino()
        )
    );
    let recover = || repo.arc_shell(&repo.home, command).output().unwrap();
    let parked = wt.with_extension("parked");
    fs::rename(&wt, &parked).unwrap();
    fs::create_dir(&wt).unwrap();
    assert!(!recover().status.success());
    fs::remove_dir(&wt).unwrap();
    fs::rename(&parked, &wt).unwrap();
    git(&repo.root, &["update-ref", branch, "HEAD~1"]);
    assert!(!recover().status.success());
    assert!(!Path::new(&recovered).exists());
    git(&repo.root, &["update-ref", branch, &head]);
    let run = recover();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(repo.head(Path::new(&recovered)), head);
    assert_eq!(
        fs::read(Path::new(&recovered).join("change.txt")).unwrap(),
        b"change\n"
    );
    assert!(
        !recover().status.success(),
        "an occupied destination must refuse"
    );
    assert_eq!(
        fs::read(wt.join("target/debug/evidence")).unwrap(),
        SEALED_BYTES
    );
    assert_eq!(git_out(&repo.root, &["rev-parse", branch]), head);
    assert_eq!(events(&repo, &id), history);
}

#[test]
fn cleanup_failed_removal_with_a_reused_path_withholds_recovery() {
    use std::os::unix::fs::PermissionsExt;
    let (repo, id, wt) = disposable_cleanup_fixture(false);
    let head = repo.head(&wt);
    let bin = repo.home.join("bin");
    fs::create_dir(&bin).unwrap();
    let wrapper = bin.join("git");
    fs::write(
        &wrapper,
        r#"#!/bin/sh
export PATH="$SAVED_PATH"
if [ "$1 $2" = "worktree remove" ]; then
    git "$@" || exit 2
    mkdir "$3" && echo replacement > "$3/other"
    exit 1
fi
exec git "$@"
"#,
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    let path = std::env::var("PATH").unwrap();
    let result = repo
        .arc(&repo.root)
        .args(["integrate", &id, "--cleanup"])
        .env("SAVED_PATH", &path)
        .env("PATH", format!("{}:{path}", bin.display()))
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&result.stderr);
    assert!(result.status.success(), "{err}");
    assert_eq!(fs::read(wt.join("other")).unwrap(), b"replacement\n");
    assert!(
        err.contains("state unknown") && err.contains(&head),
        "{err}"
    );
    assert!(
        !err.contains("recover: ") && !err.contains("unregistered residue"),
        "{err}"
    );
    assert_eq!(
        git_out(
            &repo.root,
            &["rev-parse", "refs/heads/arc/artifact-cleanup"]
        ),
        head
    );
}

#[test]
fn disposable_cleanup_cache_tag_removes_worktree_and_branch() {
    let (repo, id, wt) = disposable_cleanup_fixture(false);
    fixture_cache_tag(&wt, FIXTURE_CACHE_SIGNATURE);
    let out = stdout(repo.arc(&repo.root).args(["integrate", &id, "--cleanup"]));
    assert!(!wt.exists(), "{out}");
    assert!(git_out(&repo.root, &["branch", "--list", "arc/artifact-cleanup"]).is_empty());
    assert!(out.contains("discarded target/ (CACHEDIR.TAG)"), "{out}");
    assert!(out.find("discarded target/").unwrap() < out.find("removed worktree").unwrap());
}

#[test]
fn disposable_cleanup_missing_tag_keeps_directory() {
    let (repo, id, wt) = disposable_cleanup_fixture(false);
    fs::create_dir_all(wt.join("target")).unwrap();
    fs::write(wt.join("target/output"), "artifact").unwrap();
    let out = stdout(repo.arc(&repo.root).args(["integrate", &id, "--cleanup"]));
    assert!(wt.exists(), "{out}");
    assert!(
        out.contains("holds local content not in the branch: target/"),
        "{out}"
    );
}

#[test]
fn disposable_cleanup_wrong_or_symlink_tag_keeps_directory() {
    for symlink in [false, true] {
        let (repo, id, wt) = disposable_cleanup_fixture(false);
        if symlink {
            fs::create_dir_all(wt.join("target")).unwrap();
            fs::write(wt.join("target/valid-tag"), FIXTURE_CACHE_SIGNATURE).unwrap();
            std::os::unix::fs::symlink("valid-tag", wt.join("target/CACHEDIR.TAG")).unwrap();
        } else {
            fixture_cache_tag(&wt, "Signature: wrong");
        }
        let out = stdout(repo.arc(&repo.root).args(["integrate", &id, "--cleanup"]));
        assert!(wt.exists(), "{out}");
        assert!(
            out.contains("holds local content not in the branch: target/"),
            "{out}"
        );
    }
}

#[test]
fn disposable_cleanup_configured_marker_controls_removal() {
    for marker in [true, false] {
        let (repo, id, wt) = disposable_cleanup_fixture(true);
        fs::create_dir_all(wt.join("dist-newstyle/cache")).unwrap();
        fs::write(wt.join("dist-newstyle/output"), "artifact").unwrap();
        if marker {
            fs::write(wt.join("dist-newstyle/cache/plan.json"), "{}").unwrap();
        }
        let out = stdout(repo.arc(&repo.root).args(["integrate", &id]));
        assert_eq!(!wt.exists(), marker, "{out}");
        if marker {
            assert!(
                out.contains("discarded dist-newstyle/ (rule 1: marker cache/plan.json)"),
                "{out}"
            );
        } else {
            assert!(
                out.contains("holds local content not in the branch: dist-newstyle/"),
                "{out}"
            );
        }
    }
}

#[test]
fn disposable_cleanup_builtin_recognizer_requires_its_layout() {
    for only_bytecode in [true, false] {
        let (repo, id, wt) = disposable_cleanup_fixture(false);
        let mut exclude = fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(repo.root.join(".git/info/exclude"))
            .unwrap();
        std::io::Write::write_all(&mut exclude, b"__pycache__/\n").unwrap();
        let cache = wt.join("__pycache__");
        fs::create_dir_all(&cache).unwrap();
        fs::write(cache.join("m.cpython-314.pyc"), b"\x2b\x0e\r\n\0\0\0\0").unwrap();
        if !only_bytecode {
            fs::write(cache.join("notes.txt"), "kept").unwrap();
        }
        let out = stdout(repo.arc(&repo.root).args(["integrate", &id, "--cleanup"]));
        assert_eq!(!wt.exists(), only_bytecode, "{out}");
        if only_bytecode {
            assert!(
                out.contains("discarded __pycache__/ (Python bytecode: __pycache__)"),
                "{out}"
            );
        } else {
            assert!(
                out.contains("holds local content not in the branch: __pycache__/"),
                "{out}"
            );
        }
    }
}

#[test]
fn disposable_cleanup_keeps_a_cmake_build_without_a_rule() {
    let (repo, id, wt) = disposable_cleanup_fixture(false);
    let mut exclude = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(repo.root.join(".git/info/exclude"))
        .unwrap();
    std::io::Write::write_all(&mut exclude, b"build/\n").unwrap();
    fs::create_dir_all(wt.join("build/_deps/dep-src")).unwrap();
    // An out-of-source build: the cache names this build directory and the
    // checkout as its source, as CMake writes them.
    let checkout = wt.canonicalize().unwrap();
    fs::write(
        wt.join("build/CMakeCache.txt"),
        [
            "# This is the CMakeCache file.".to_string(),
            format!(
                "# For build in directory: {}",
                checkout.join("build").display()
            ),
            format!(
                "CMAKE_CACHEFILE_DIR:INTERNAL={}",
                checkout.join("build").display()
            ),
            format!("CMAKE_HOME_DIRECTORY:INTERNAL={}", checkout.display()),
            String::new(),
        ]
        .join("\n"),
    )
    .unwrap();
    fs::write(wt.join("build/_deps/dep-src/dep.c"), "int patched(void);").unwrap();
    let out = stdout(repo.arc(&repo.root).args(["integrate", &id, "--cleanup"]));
    assert!(wt.join("build/_deps/dep-src/dep.c").exists(), "{out}");
    assert!(
        out.contains("holds local content not in the branch: build/"),
        "{out}"
    );
}

fn assert_other_content_keeps_only_its_path(file: &str) {
    let (repo, id, wt) = disposable_cleanup_fixture(false);
    fixture_cache_tag(&wt, FIXTURE_CACHE_SIGNATURE);
    fs::write(wt.join(file), "local").unwrap();
    let out = stdout(repo.arc(&repo.root).args(["integrate", &id, "--cleanup"]));
    assert!(wt.exists(), "{out}");
    let reason = out
        .lines()
        .find_map(|line| line.split_once("holds local content not in the branch: "))
        .unwrap()
        .1;
    assert_eq!(reason, file, "{out}");
    assert!(wt.join("target/CACHEDIR.TAG").exists());
}

#[test]
fn disposable_cleanup_untracked_file_keeps_checkout() {
    assert_other_content_keeps_only_its_path("untracked.txt");
}

#[test]
fn disposable_cleanup_ignored_file_keeps_checkout() {
    assert_other_content_keeps_only_its_path(".env");
}

#[test]
fn disposable_config_projects_value_source_and_overridden() {
    let repo = Repo::new();
    let builtin = json_stdout(repo.arc(&repo.root).arg("config"));
    assert_eq!(builtin["schema"], "arc-config/1");
    assert_eq!(
        builtin["style"]["integration.disposable"]["value"],
        serde_json::json!([])
    );
    assert_eq!(
        builtin["style"]["integration.disposable"]["source"],
        "builtin"
    );
    assert_eq!(
        builtin["style"]["integration.disposable"]["overridden"],
        serde_json::json!([])
    );
    fs::write(repo.home.join(".local/ai/arc/config.toml"), "[integration]\ndisposable=[{path='**/dist-newstyle',marker='cache/plan.json',signature='{'}]\n").unwrap();
    let config = json_stdout(repo.arc(&repo.root).arg("config"));
    let rule = &config["style"]["integration.disposable"];
    assert_eq!(
        rule["value"],
        serde_json::json!([{"path":"**/dist-newstyle", "marker":"cache/plan.json", "signature":"{"}])
    );
    assert!(rule["source"].as_str().unwrap().starts_with("user:"));
    assert_eq!(rule["overridden"][0]["source"], "builtin");
    assert_eq!(rule["overridden"][0]["value"], serde_json::json!([]));
}

#[test]
fn disposable_cleanup_collapsed_outbox_requires_only_owned_metadata() {
    for extra in [false, true] {
        let repo = Repo::new();
        repo.commit(
            &repo.root,
            ".gitignore",
            ".arc/local-cache\n",
            "test: ignore local cache",
        );
        stdout(
            repo.arc(&repo.root)
                .args(["begin", "outbox-cleanup", "--worktree"]),
        );
        let wt = repo.home.join(".worktrees/repo-outbox-cleanup");
        repo.commit(&wt, "work.txt", "work\n", "test: prepare cleanup");
        stdout(repo.arc(&wt).args(["snapshot", "outbox-cleanup"]));
        stdout(
            repo.arc(&wt)
                .args(["review", "outbox-cleanup", "--verdict", "approved"]),
        );
        stdout(
            repo.arc(&wt)
                .args(["journal", "log", "fixture", "--spool", "local note"]),
        );
        if extra {
            fs::write(wt.join(".arc/local-cache"), "local content").unwrap();
        }
        let out = stdout(
            repo.arc(&repo.root)
                .args(["integrate", "outbox-cleanup", "--cleanup"]),
        );
        assert_eq!(wt.exists(), extra, "{out}");
        if extra {
            assert!(
                out.contains("holds local content not in the branch: .arc/"),
                "{out}"
            );
            assert_eq!(
                fs::read_to_string(wt.join(".arc/local-cache")).unwrap(),
                "local content"
            );
        }
    }
}

fn ignored_discard_content(wt: &Path) {
    fs::create_dir_all(wt.join("target/debug")).unwrap();
    fs::write(wt.join("target/debug/output"), "local build").unwrap();
    fs::write(wt.join(".env"), "fixture value").unwrap();
}

fn assert_ignored_discard_removed(repo: &Repo, wt: &Path, out: &str) {
    assert!(!wt.exists(), "{out}");
    assert!(git_out(&repo.root, &["branch", "--list", "arc/artifact-cleanup"]).is_empty());
    for path in ["target/", ".env"] {
        let report = format!("discarded {path} (ignored; integration.discard = ignored)");
        assert!(out.contains(&report), "{out}");
        assert!(
            out.find(&report).unwrap() < out.find("removed worktree").unwrap(),
            "{out}"
        );
    }
}

#[test]
fn discard_ignored_explicit_cleanup_removes_ignored_content() {
    let (repo, id, wt) = disposable_cleanup_fixture(false);
    ignored_discard_content(&wt);
    let out =
        stdout(
            repo.arc(&repo.root)
                .args(["integrate", &id, "--cleanup", "--discard", "ignored"]),
        );
    assert_ignored_discard_removed(&repo, &wt, &out);
}

#[test]
fn discard_ignored_implies_cleanup() {
    let (repo, id, wt) = disposable_cleanup_fixture(false);
    ignored_discard_content(&wt);
    let out = stdout(
        repo.arc(&repo.root)
            .args(["integrate", &id, "--discard", "ignored"]),
    );
    assert_ignored_discard_removed(&repo, &wt, &out);
}

/// Claim: cleanup keeps a worktree whose recorded path has become a symlink,
/// for either discard scope, and names why; the content at the link's target
/// stays. Rejects cleanup following the link and deleting a checkout it does
/// not own.
#[test]
fn cleanup_keeps_a_worktree_whose_recorded_path_is_a_symlink() {
    for scope in ["artifacts", "ignored"] {
        let (repo, id, wt) = disposable_cleanup_fixture(false);
        ignored_discard_content(&wt);
        let moved = wt.with_file_name("repo-artifact-cleanup-moved");
        git_out(
            &repo.root,
            &[
                "worktree",
                "move",
                wt.to_str().unwrap(),
                moved.to_str().unwrap(),
            ],
        );
        std::os::unix::fs::symlink(&moved, &wt).unwrap();
        let out =
            stdout(
                repo.arc(&repo.root)
                    .args(["integrate", &id, "--cleanup", "--discard", scope]),
            );
        assert!(moved.join("target").exists(), "{scope}: {out}");
        assert!(
            out.contains("the recorded path is a symlink"),
            "{scope}: {out}"
        );
    }
}

#[test]
fn discard_ignored_user_default_and_flag_override() {
    for override_flag in [false, true] {
        let (repo, id, wt) = disposable_cleanup_fixture(false);
        fs::write(
            repo.home.join(".local/ai/arc/config.toml"),
            "[integration]\ncleanup=true\ndiscard='ignored'\n",
        )
        .unwrap();
        ignored_discard_content(&wt);
        let mut cmd = repo.arc(&repo.root);
        cmd.args(["integrate", &id]);
        if override_flag {
            cmd.args(["--discard", "artifacts"]);
        }
        let out = stdout(&mut cmd);
        assert_eq!(wt.exists(), override_flag, "{out}");
        if override_flag {
            assert!(
                out.contains("holds local content not in the branch: .env, target/"),
                "{out}"
            );
        } else {
            assert_ignored_discard_removed(&repo, &wt, &out);
        }
    }
}

#[test]
fn discard_ignored_keeps_untracked_file() {
    let (repo, id, wt) = disposable_cleanup_fixture(false);
    ignored_discard_content(&wt);
    fs::write(wt.join("local.txt"), "local").unwrap();
    let out = stdout(
        repo.arc(&repo.root)
            .args(["integrate", &id, "--discard", "ignored"]),
    );
    assert!(wt.exists(), "{out}");
    assert!(
        out.contains("holds local content not in the branch: local.txt"),
        "{out}"
    );
    assert!(wt.join(".env").exists());
    assert!(!out.contains("discarded "), "{out}");
}

#[test]
fn discard_ignored_keeps_tracked_edit() {
    let (repo, id, wt) = disposable_cleanup_fixture(false);
    fs::write(wt.join("README.md"), "local edit").unwrap();
    let out = stdout(
        repo.arc(&repo.root)
            .args(["integrate", &id, "--discard", "ignored"]),
    );
    assert!(wt.exists(), "{out}");
    assert!(
        out.contains("holds local content not in the branch: README.md"),
        "{out}"
    );
}

#[test]
fn discard_ignored_keeps_unpromoted_outbox() {
    let (repo, id, wt) = disposable_cleanup_fixture(false);
    stdout(
        repo.arc(&wt)
            .args(["journal", "log", "fixture", "--spool", "local note"]),
    );
    let entry = fs::read_dir(wt.join(".arc/outbox"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "json"))
        .unwrap();
    // An unsupported schema leaves the entry unpromoted.
    let mut body: serde_json::Value = serde_json::from_slice(&fs::read(&entry).unwrap()).unwrap();
    body["schema"] = serde_json::json!("arc-journal-spool/999");
    fs::write(&entry, serde_json::to_vec(&body).unwrap()).unwrap();
    let out = stdout(
        repo.arc(&repo.root)
            .args(["integrate", &id, "--discard", "ignored"]),
    );
    assert!(wt.exists(), "{out}");
    assert!(entry.exists(), "{out}");
    assert!(
        out.contains("holds local content not in the branch: .arc/"),
        "{out}"
    );
}

#[test]
fn discard_ignored_conflicts_with_no_cleanup() {
    let repo = Repo::new();
    repo.arc(&repo.root)
        .args([
            "integrate",
            "example",
            "--discard",
            "ignored",
            "--no-cleanup",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("cannot be used with"));
}

#[test]
fn discard_ignored_queue_removes_ignored_content() {
    let (repo, id, wt) = disposable_cleanup_fixture(false);
    stdout(
        repo.arc(&repo.root)
            .args(["metadata", &id, "--tag", "discard-fixture"]),
    );
    ignored_discard_content(&wt);
    let out = stdout(repo.arc(&repo.root).args([
        "integrate",
        "--tag",
        "discard-fixture",
        "--discard",
        "ignored",
    ]));
    assert_ignored_discard_removed(&repo, &wt, &out);
}

#[test]
fn discard_config_projects_scope_and_source() {
    let repo = Repo::new();
    let config = json_stdout(repo.arc(&repo.root).arg("config"));
    assert_eq!(config["schema"], "arc-config/1");
    assert_eq!(config["style"]["integration.discard"]["value"], "artifacts");
    assert_eq!(config["style"]["integration.discard"]["source"], "builtin");
    fs::write(
        repo.home.join(".local/ai/arc/config.toml"),
        "[integration]\ndiscard='ignored'\n",
    )
    .unwrap();
    let config = json_stdout(repo.arc(&repo.root).arg("config"));
    let scope = &config["style"]["integration.discard"];
    assert_eq!(scope["value"], "ignored");
    assert!(scope["source"].as_str().unwrap().starts_with("user:"));
    assert_eq!(scope["overridden"][0]["value"], "artifacts");
}

#[test]
fn discard_dry_runs_name_scope_without_removing_content() {
    for queue in [false, true] {
        for scope in ["artifacts", "ignored"] {
            let (repo, id, wt) = disposable_cleanup_fixture(false);
            stdout(
                repo.arc(&repo.root)
                    .args(["metadata", &id, "--tag", "discard-fixture"]),
            );
            ignored_discard_content(&wt);
            let mut cmd = repo.arc(&repo.root);
            cmd.arg("integrate");
            if queue {
                cmd.args(["--tag", "discard-fixture"]);
            } else {
                cmd.arg(&id);
            }
            cmd.args(["--dry-run", "--discard", scope]);
            let out = stdout(&mut cmd);
            assert!(
                out.contains(&format!("integration.discard = {scope}")),
                "{out}"
            );
            assert!(wt.join(".env").exists(), "{out}");
            assert!(!out.contains("removed worktree"), "{out}");
        }
    }
}

#[test]
fn discard_ignored_retains_artifact_recognizer() {
    let (repo, id, wt) = disposable_cleanup_fixture(false);
    fixture_cache_tag(&wt, FIXTURE_CACHE_SIGNATURE);
    let out = stdout(
        repo.arc(&repo.root)
            .args(["integrate", &id, "--discard", "ignored"]),
    );
    assert!(!wt.exists(), "{out}");
    assert!(out.contains("discarded target/ (CACHEDIR.TAG)"), "{out}");
}

#[test]
fn discard_ignored_keeps_other_arc_content() {
    let (repo, id, wt) = disposable_cleanup_fixture(false);
    fs::create_dir_all(wt.join(".arc")).unwrap();
    fs::write(wt.join(".arc/.gitignore"), "*\n").unwrap();
    fs::write(wt.join(".arc/local"), "local").unwrap();
    let out = stdout(
        repo.arc(&repo.root)
            .args(["integrate", &id, "--discard", "ignored"]),
    );
    assert!(wt.join(".arc/local").exists(), "{out}");
    assert!(
        out.contains("holds local content not in the branch: .arc/"),
        "{out}"
    );
}

fn assert_cleanup_hidden_index_flag(scope: &str, flag: &str) {
    let (repo, id, wt) = disposable_cleanup_fixture(false);
    fixture_cache_tag(&wt, FIXTURE_CACHE_SIGNATURE);
    git(&wt, &["update-index", flag, "README.md"]);
    fs::write(wt.join("README.md"), "hidden local edit\n").unwrap();
    assert!(!git_out(&wt, &["status", "--porcelain"]).contains("README.md"));
    let out = stdout(
        repo.arc(&repo.root)
            .args(["integrate", &id, "--discard", scope]),
    );
    assert!(wt.exists(), "{scope} {flag}: {out}");
    assert!(out.contains("README.md"), "{out}");
    assert_eq!(
        fs::read_to_string(wt.join("README.md")).unwrap(),
        "hidden local edit\n"
    );
    assert!(!out.contains("discarded "), "{out}");
}

#[test]
fn cleanup_skip_worktree_keeps_artifacts_scope() {
    assert_cleanup_hidden_index_flag("artifacts", "--skip-worktree");
}

#[test]
fn cleanup_skip_worktree_keeps_ignored_scope() {
    assert_cleanup_hidden_index_flag("ignored", "--skip-worktree");
}

#[test]
fn cleanup_assume_unchanged_keeps_artifacts_scope() {
    assert_cleanup_hidden_index_flag("artifacts", "--assume-unchanged");
}

#[test]
fn cleanup_assume_unchanged_keeps_ignored_scope() {
    assert_cleanup_hidden_index_flag("ignored", "--assume-unchanged");
}

fn assert_cleanup_style_from_before_policy_diff(key: &str) {
    for queue in [false, true] {
        let repo = repo_with_gates();
        repo.commit(
            &repo.root,
            ".gitignore",
            "target/\n",
            "test: ignore build output",
        );
        repo.commit(
            &repo.root,
            ".arc/policy.toml",
            "[defaults.integration]\ncleanup=true\ndiscard='artifacts'\n",
            "test: declare cleanup scope",
        );
        let policy = match key {
                "discard" => "[defaults.integration]\ncleanup=true\ndiscard='ignored'\n",
                "disposable" => "[defaults.integration]\ncleanup=true\ndiscard='artifacts'\ndisposable=[{path='target',marker='output'}]\n",
                _ => "[defaults.integration]\ncleanup=false\ndiscard='artifacts'\n",
            };
        let (id, wt) = approved_change(&repo, "cleanup-policy", ".arc/policy.toml", policy);
        if key == "cleanup" {
            fixture_cache_tag(&wt, FIXTURE_CACHE_SIGNATURE);
        } else {
            fs::create_dir_all(wt.join("target")).unwrap();
            fs::write(wt.join("target/output"), "local build").unwrap();
        }
        let mut dry = repo.arc(&repo.root);
        dry.arg("integrate");
        if queue {
            dry.args(["--tag", "series"]);
        } else {
            dry.arg(&id);
        }
        dry.arg("--dry-run");
        let plan = stdout(&mut dry);
        assert!(plan.contains("integration.discard = artifacts"), "{plan}");
        let mut cmd = repo.arc(&repo.root);
        cmd.arg("integrate");
        if queue {
            cmd.args(["--tag", "series"]);
        } else {
            cmd.arg(&id);
        }
        let out = stdout(&mut cmd);
        assert_eq!(wt.exists(), key != "cleanup", "{key}: {out}");
        if key != "cleanup" {
            assert!(
                out.contains("holds local content not in the branch: target/"),
                "{out}"
            );
            assert!(wt.join("target/output").exists(), "{out}");
        }
    }
}

#[test]
fn cleanup_discard_policy_diff_does_not_widen_scope() {
    assert_cleanup_style_from_before_policy_diff("discard");
}

#[test]
fn cleanup_disposable_policy_diff_does_not_widen_scope() {
    assert_cleanup_style_from_before_policy_diff("disposable");
}

#[test]
fn cleanup_enabled_policy_diff_uses_selected_value() {
    assert_cleanup_style_from_before_policy_diff("cleanup");
}

#[test]
fn cleanup_arc_cache_keeps_checkout_even_when_recognized() {
    for scope in ["artifacts", "ignored"] {
        let (repo, id, wt) = disposable_cleanup_fixture(false);
        fs::create_dir_all(wt.join(".arc/cache")).unwrap();
        fs::write(wt.join(".arc/.gitignore"), "cache/\n").unwrap();
        fs::write(wt.join(".arc/cache/CACHEDIR.TAG"), FIXTURE_CACHE_SIGNATURE).unwrap();
        fs::write(wt.join(".arc/cache/content"), "local").unwrap();
        // The tracked ignore file prevents Git from collapsing the whole .arc directory.
        git(&wt, &["add", ".arc/.gitignore"]);
        git(&wt, &["commit", "-m", "test: ignore arc cache"]);
        stdout(repo.arc(&wt).args(["snapshot", &id, "--verify"]));
        approve(&repo, &id);
        let out = stdout(
            repo.arc(&repo.root)
                .args(["integrate", &id, "--discard", scope]),
        );
        assert!(wt.join(".arc/cache/content").exists(), "{out}");
        assert!(out.contains(".arc/cache/"), "{out}");
    }
}

#[test]
fn cleanup_ignored_nested_clone_preserves_private_history_and_work() {
    let (repo, id, wt) = disposable_cleanup_fixture(false);
    let nested = wt.join("target/dependency");
    git(
        &repo.root,
        &[
            "clone",
            "-q",
            repo.root.to_str().unwrap(),
            nested.to_str().unwrap(),
        ],
    );
    git(&nested, &["config", "user.name", "Fixture"]);
    git(
        &nested,
        &["config", "user.email", "fixture@example.invalid"],
    );
    git(&nested, &["config", "commit.gpgsign", "false"]);
    repo.commit(
        &nested,
        "private.txt",
        "private commit\n",
        "test: private history",
    );
    let private = repo.head(&nested);
    fs::write(nested.join("README.md"), "dirty nested edit").unwrap();
    fs::write(nested.join("untracked.txt"), "nested work").unwrap();
    let out = stdout(
        repo.arc(&repo.root)
            .args(["integrate", &id, "--discard", "ignored"]),
    );
    assert!(nested.exists(), "{out}");
    assert!(out.contains("target/dependency"), "{out}");
    assert_eq!(repo.head(&nested), private);
    assert!(nested.join("untracked.txt").exists(), "{out}");
    assert_eq!(
        fs::read_to_string(nested.join("README.md")).unwrap(),
        "dirty nested edit"
    );
}

#[test]
fn cleanup_ignored_nested_linked_worktree_preserves_work() {
    let (repo, id, wt) = disposable_cleanup_fixture(false);
    let nested = wt.join("target/dependency");
    git(
        &repo.root,
        &[
            "worktree",
            "add",
            "--detach",
            nested.to_str().unwrap(),
            "HEAD",
        ],
    );
    fs::write(nested.join("README.md"), "dirty linked edit").unwrap();
    fs::write(nested.join("untracked.txt"), "linked work").unwrap();
    let out = stdout(
        repo.arc(&repo.root)
            .args(["integrate", &id, "--discard", "ignored"]),
    );
    assert!(nested.exists(), "{out}");
    assert!(out.contains("target/dependency"), "{out}");
    assert!(nested.join("untracked.txt").exists(), "{out}");
    assert_eq!(
        fs::read_to_string(nested.join("README.md")).unwrap(),
        "dirty linked edit"
    );
}

#[test]
fn cleanup_worktree_config_cannot_hide_executable_mode_edit() {
    use std::os::unix::fs::PermissionsExt;
    let (repo, id, wt) = disposable_cleanup_fixture(false);
    fixture_cache_tag(&wt, FIXTURE_CACHE_SIGNATURE);
    git(&repo.root, &["config", "extensions.worktreeConfig", "true"]);
    git(&wt, &["config", "--worktree", "core.fileMode", "false"]);
    fs::set_permissions(wt.join("README.md"), fs::Permissions::from_mode(0o755)).unwrap();
    assert!(!git_out(&wt, &["status", "--porcelain"]).contains("README.md"));
    let out = stdout(
        repo.arc(&repo.root)
            .args(["integrate", &id, "--discard", "ignored"]),
    );
    assert!(wt.exists(), "{out}");
    assert!(out.contains("README.md"), "{out}");
}

#[test]
fn cleanup_fsmonitor_hook_cannot_hide_tracked_edit() {
    use std::os::unix::fs::PermissionsExt;
    let (repo, id, wt) = disposable_cleanup_fixture(false);
    fixture_cache_tag(&wt, FIXTURE_CACHE_SIGNATURE);
    let hook = repo.home.join("empty-fsmonitor");
    fs::write(&hook, "#!/bin/sh\nprintf 'fixture-token\\0'\n").unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    git(&repo.root, &["config", "extensions.worktreeConfig", "true"]);
    git(
        &wt,
        &[
            "config",
            "--worktree",
            "core.fsmonitor",
            hook.to_str().unwrap(),
        ],
    );
    git(
        &wt,
        &["config", "--worktree", "core.fsmonitorHookVersion", "2"],
    );
    git(&wt, &["update-index", "--fsmonitor"]);
    git_out(&wt, &["status", "--porcelain"]);
    git(&wt, &["update-index", "--fsmonitor-valid", "README.md"]);
    fs::write(wt.join("README.md"), "hidden fsmonitor edit\n").unwrap();
    assert!(!git_out(&wt, &["status", "--porcelain"]).contains("README.md"));
    let out = stdout(
        repo.arc(&repo.root)
            .args(["integrate", &id, "--discard", "ignored"]),
    );
    assert!(wt.exists(), "{out}");
    assert!(out.contains("README.md"), "{out}");
}

#[test]
fn cleanup_configured_untracked_cache_and_visibility_keep_untracked_work() {
    let (repo, id, wt) = disposable_cleanup_fixture(false);
    fixture_cache_tag(&wt, FIXTURE_CACHE_SIGNATURE);
    git(&repo.root, &["config", "extensions.worktreeConfig", "true"]);
    git(
        &wt,
        &["config", "--worktree", "status.showUntrackedFiles", "no"],
    );
    git(
        &wt,
        &["config", "--worktree", "core.untrackedCache", "true"],
    );
    git_out(&wt, &["status", "--porcelain"]);
    fs::write(wt.join("untracked.txt"), "local").unwrap();
    let out = stdout(
        repo.arc(&repo.root)
            .args(["integrate", &id, "--discard", "ignored"]),
    );
    assert!(wt.exists(), "{out}");
    assert!(out.contains("untracked.txt"), "{out}");
}

#[test]
fn cleanup_submodule_ignore_cannot_hide_local_work() {
    for tracked in [true, false] {
        let repo = repo_with_gates();
        let sub = repo.home.join("sub-source");
        fs::create_dir_all(&sub).unwrap();
        git(&sub, &["init"]);
        git(&sub, &["config", "user.name", "Fixture"]);
        git(&sub, &["config", "user.email", "fixture@example.invalid"]);
        git(&sub, &["config", "commit.gpgsign", "false"]);
        repo.commit(&sub, "sub.txt", "one\n", "test: submodule");
        git(
            &repo.root,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                sub.to_str().unwrap(),
                "sub",
            ],
        );
        git(
            &repo.root,
            &["config", "-f", ".gitmodules", "submodule.sub.ignore", "all"],
        );
        git(&repo.root, &["add", ".gitmodules", "sub"]);
        git(
            &repo.root,
            &["commit", "-m", "test: declare ignored submodule status"],
        );
        let (id, wt) = approved_change(&repo, "sub-cleanup", "change.txt", "change\n");
        git(
            &wt,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "update",
                "--init",
            ],
        );
        git(&wt, &["config", "diff.ignoreSubmodules", "all"]);
        git(&wt, &["config", "submodule.sub.ignore", "all"]);
        git(
            &wt.join("sub"),
            &["config", "status.showUntrackedFiles", "no"],
        );
        if tracked {
            fs::write(wt.join("sub/sub.txt"), "local tracked edit").unwrap();
        }
        fs::write(wt.join("sub/local.txt"), "untracked work").unwrap();
        assert!(!git_out(&wt, &["status", "--porcelain"]).contains("sub"));
        let out = stdout(
            repo.arc(&repo.root)
                .args(["integrate", &id, "--discard", "ignored"]),
        );
        assert!(wt.join("sub/local.txt").exists(), "{out}");
        assert!(
            out.contains("holds local content not in the branch: sub"),
            "{out}"
        );
    }
}

#[test]
fn cleanup_ignored_repository_symlink_is_not_followed() {
    let (repo, id, wt) = disposable_cleanup_fixture(false);
    fs::create_dir_all(wt.join("target")).unwrap();
    std::os::unix::fs::symlink(&repo.root, wt.join("target/repository-link")).unwrap();
    let out = stdout(
        repo.arc(&repo.root)
            .args(["integrate", &id, "--discard", "ignored"]),
    );
    assert!(!wt.exists(), "{out}");
    assert!(repo.root.join(".git").exists(), "{out}");
    assert!(
        out.contains("discarded target/ (ignored; integration.discard = ignored)"),
        "{out}"
    );
}

#[test]
fn cleanup_clean_hidden_index_entry_keeps_checkout() {
    let (repo, id, wt) = disposable_cleanup_fixture(false);
    fixture_cache_tag(&wt, FIXTURE_CACHE_SIGNATURE);
    git(&wt, &["update-index", "--skip-worktree", "README.md"]);
    let out = stdout(
        repo.arc(&repo.root)
            .args(["integrate", &id, "--discard", "artifacts"]),
    );
    assert!(wt.exists(), "{out}");
    assert!(out.contains("README.md"), "{out}");
}

#[test]
fn cleanup_worktree_config_cannot_hide_symlink_type_edit() {
    let repo = repo_with_gates();
    std::os::unix::fs::symlink("README.md", repo.root.join("link")).unwrap();
    git(&repo.root, &["add", "link"]);
    git(&repo.root, &["commit", "-m", "test: tracked symlink"]);
    let (id, wt) = approved_change(&repo, "symlink-cleanup", "change.txt", "change\n");
    git(&repo.root, &["config", "extensions.worktreeConfig", "true"]);
    git(&wt, &["config", "--worktree", "core.symlinks", "false"]);
    fs::remove_file(wt.join("link")).unwrap();
    fs::write(wt.join("link"), "README.md").unwrap();
    assert!(!git_out(&wt, &["status", "--porcelain"]).contains("link"));
    let out = stdout(
        repo.arc(&repo.root)
            .args(["integrate", &id, "--discard", "ignored"]),
    );
    assert!(wt.exists(), "{out}");
    assert!(
        out.contains("holds local content not in the branch: link"),
        "{out}"
    );
}

#[test]
fn cleanup_worktree_config_cannot_redirect_content_inventory() {
    let (repo, id, wt) = disposable_cleanup_fixture(false);
    fixture_cache_tag(&wt, FIXTURE_CACHE_SIGNATURE);
    let alternate = repo.home.join("alternate-content");
    fs::create_dir_all(&alternate).unwrap();
    for file in git_out(&wt, &["ls-files"]).lines() {
        let destination = alternate.join(file);
        fs::create_dir_all(destination.parent().unwrap()).unwrap();
        fs::copy(wt.join(file), destination).unwrap();
    }
    git(&repo.root, &["config", "extensions.worktreeConfig", "true"]);
    git(
        &wt,
        &[
            "config",
            "--worktree",
            "core.worktree",
            alternate.to_str().unwrap(),
        ],
    );
    fs::write(wt.join("README.md"), "hidden real checkout edit\n").unwrap();
    assert!(!git_out(&wt, &["status", "--porcelain"]).contains("README.md"));
    let out = stdout(
        repo.arc(&repo.root)
            .args(["integrate", &id, "--discard", "ignored"]),
    );
    assert!(wt.exists(), "{out}");
    assert!(out.contains("README.md"), "{out}");
}

fn repository_cleanup_boundary(repo: &Repo, wt: &Path, recognizer: &str) -> PathBuf {
    let root = wt.join(if recognizer == "builtin" {
        "dist-newstyle"
    } else {
        "target"
    });
    match recognizer {
        "tag" => fixture_cache_tag(wt, FIXTURE_CACHE_SIGNATURE),
        "configured" => {
            fs::create_dir_all(&root).unwrap();
            fs::write(root.join("fixture-marker"), "artifact marker").unwrap();
            fs::write(
                repo.home.join(".local/ai/arc/config.toml"),
                "[integration]\ndisposable=[{path='target',marker='fixture-marker'}]\n",
            )
            .unwrap();
        }
        "builtin" => {
            fs::create_dir_all(root.join("cache")).unwrap();
            fs::write(root.join("cache/plan.json"), "{\"cabal-version\":\"3.0\"}").unwrap();
        }
        "plain" => {}
        _ => panic!("unknown fixture recognizer"),
    }
    root
}

macro_rules! repository_cleanup_cases {
    ($($name:ident: $scope:literal, $recognizer:literal, $kind:literal;)*) => {
        $(
            #[test]
            fn $name() {
                assert_repository_cleanup_retains($scope, $recognizer, $kind, false);
            }
        )*
    };
}

fn assert_repository_cleanup_retains(scope: &str, recognizer: &str, kind: &str, at_root: bool) {
    let (repo, id, wt) = disposable_cleanup_fixture(false);
    let boundary = wt.join(if recognizer == "builtin" {
        "dist-newstyle"
    } else {
        "target"
    });
    let nested = if at_root {
        boundary.clone()
    } else {
        boundary.join("deep/dependency")
    };
    let mut private = None;
    match kind {
        "clone" => {
            git(
                &repo.root,
                &[
                    "clone",
                    "-q",
                    repo.root.to_str().unwrap(),
                    nested.to_str().unwrap(),
                ],
            );
            git(&nested, &["config", "user.name", "Fixture"]);
            git(
                &nested,
                &["config", "user.email", "fixture@example.invalid"],
            );
            git(&nested, &["config", "commit.gpgsign", "false"]);
            repo.commit(
                &nested,
                "private.txt",
                "private commit\n",
                "test: private nested history",
            );
            private = Some(repo.head(&nested));
            fs::write(nested.join("README.md"), "dirty nested edit").unwrap();
            fs::write(nested.join("untracked.txt"), "nested work").unwrap();
        }
        "linked" => {
            git(
                &repo.root,
                &[
                    "worktree",
                    "add",
                    "--detach",
                    nested.to_str().unwrap(),
                    "HEAD",
                ],
            );
            fs::write(nested.join("README.md"), "dirty nested edit").unwrap();
            fs::write(nested.join("untracked.txt"), "nested work").unwrap();
        }
        "bare" => {
            git(
                &repo.root,
                &[
                    "clone",
                    "--bare",
                    "-q",
                    repo.root.to_str().unwrap(),
                    nested.to_str().unwrap(),
                ],
            );
            let commit = git_out(
                &nested,
                &[
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "user.email=fixture@example.invalid",
                    "-c",
                    "commit.gpgsign=false",
                    "commit-tree",
                    "HEAD^{tree}",
                    "-p",
                    "HEAD",
                    "-m",
                    "test: private bare history",
                ],
            );
            git(&nested, &["update-ref", "HEAD", &commit]);
            private = Some(commit);
        }
        _ => panic!("unknown fixture repository"),
    }
    if let Some(commit) = &private {
        let absent = Command::new("git")
            .current_dir(&repo.root)
            .args(["cat-file", "-e", commit])
            .output()
            .unwrap();
        assert!(
            !absent.status.success(),
            "private commit must be absent from source"
        );
    }
    repository_cleanup_boundary(&repo, &wt, recognizer);
    let out = stdout(
        repo.arc(&repo.root)
            .args(["integrate", &id, "--discard", scope]),
    );
    assert!(nested.exists(), "{scope} {recognizer} {kind}: {out}");
    let relative = nested.strip_prefix(&wt).unwrap().to_str().unwrap();
    assert!(out.contains(relative), "{out}");
    assert!(out.contains("nested Git"), "{out}");
    assert!(!out.contains("discarded "), "{out}");
    assert!(
        !git_out(&repo.root, &["branch", "--list", "arc/artifact-cleanup"]).is_empty(),
        "{out}"
    );
    if let Some(commit) = &private {
        assert_eq!(&repo.head(&nested), commit);
        git(&nested, &["cat-file", "-e", commit]);
    }
    if kind != "bare" {
        assert_eq!(
            fs::read_to_string(nested.join("README.md")).unwrap(),
            "dirty nested edit"
        );
        assert!(nested.join("untracked.txt").exists(), "{out}");
    }
}

#[test]
fn cleanup_repository_tagged_clone_ignored() {
    assert_repository_cleanup_retains("ignored", "tag", "clone", false);
}

#[test]
fn cleanup_repository_tagged_clone_artifacts() {
    assert_repository_cleanup_retains("artifacts", "tag", "clone", false);
}

#[test]
fn cleanup_repository_tagged_linked_worktree_ignored() {
    assert_repository_cleanup_retains("ignored", "tag", "linked", false);
}

#[test]
fn cleanup_repository_tagged_linked_worktree_artifacts() {
    assert_repository_cleanup_retains("artifacts", "tag", "linked", false);
}

#[test]
fn cleanup_repository_bare_ignored() {
    assert_repository_cleanup_retains("ignored", "plain", "bare", false);
}

#[test]
fn cleanup_repository_tagged_bare_artifacts() {
    assert_repository_cleanup_retains("artifacts", "tag", "bare", false);
}

#[test]
fn cleanup_repository_bare_at_ignored_root() {
    assert_repository_cleanup_retains("ignored", "plain", "bare", true);
}

#[test]
fn cleanup_repository_tagged_bare_at_ignored_root() {
    assert_repository_cleanup_retains("artifacts", "tag", "bare", true);
}

// A boundary protects a repository of every kind under both discard scopes.
// One test per case: each builds and integrates a whole change, so the cases
// run in parallel instead of one after another.
repository_cleanup_cases! {
    cleanup_repository_configured_boundary_keeps_clone_under_ignored: "ignored", "configured", "clone";
    cleanup_repository_configured_boundary_keeps_linked_under_ignored: "ignored", "configured", "linked";
    cleanup_repository_configured_boundary_keeps_bare_under_ignored: "ignored", "configured", "bare";
    cleanup_repository_configured_boundary_keeps_clone_under_artifacts: "artifacts", "configured", "clone";
    cleanup_repository_configured_boundary_keeps_linked_under_artifacts: "artifacts", "configured", "linked";
    cleanup_repository_configured_boundary_keeps_bare_under_artifacts: "artifacts", "configured", "bare";
}

repository_cleanup_cases! {
    cleanup_repository_builtin_boundary_keeps_clone_under_ignored: "ignored", "builtin", "clone";
    cleanup_repository_builtin_boundary_keeps_linked_under_ignored: "ignored", "builtin", "linked";
    cleanup_repository_builtin_boundary_keeps_bare_under_ignored: "ignored", "builtin", "bare";
    cleanup_repository_builtin_boundary_keeps_clone_under_artifacts: "artifacts", "builtin", "clone";
    cleanup_repository_builtin_boundary_keeps_linked_under_artifacts: "artifacts", "builtin", "linked";
    cleanup_repository_builtin_boundary_keeps_bare_under_artifacts: "artifacts", "builtin", "bare";
}

#[test]
fn cleanup_repository_plain_directory_discards_under_ignored() {
    let (repo, id, wt) = disposable_cleanup_fixture(false);
    fs::create_dir_all(wt.join("target/deep")).unwrap();
    fs::write(wt.join("target/deep/output"), "plain ignored build output").unwrap();
    let out = stdout(
        repo.arc(&repo.root)
            .args(["integrate", &id, "--discard", "ignored"]),
    );
    assert!(!wt.exists(), "{out}");
    assert!(
        out.contains("discarded target/ (ignored; integration.discard = ignored)"),
        "{out}"
    );
}

#[test]
fn cleanup_repository_scan_read_error_keeps_both_scopes() {
    use std::os::unix::fs::PermissionsExt;
    for scope in ["ignored", "artifacts"] {
        let (repo, id, wt) = disposable_cleanup_fixture(false);
        fixture_cache_tag(&wt, FIXTURE_CACHE_SIGNATURE);
        let blocked = wt.join("target/unreadable");
        fs::create_dir_all(&blocked).unwrap();
        fs::write(blocked.join("local"), "local history").unwrap();
        fs::set_permissions(&blocked, fs::Permissions::from_mode(0o000)).unwrap();
        assert!(fs::read_dir(&blocked).is_err());
        let result = repo
            .arc(&repo.root)
            .args(["integrate", &id, "--discard", scope])
            .output()
            .unwrap();
        if blocked.exists() {
            fs::set_permissions(&blocked, fs::Permissions::from_mode(0o700)).unwrap();
        }
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let out = String::from_utf8_lossy(&result.stdout);
        assert!(wt.exists(), "{out}");
        assert!(out.contains("repository scan failed"), "{out}");
        assert!(out.contains("target/unreadable"), "{out}");
        assert!(blocked.join("local").exists(), "{out}");
        assert!(!out.contains("discarded "), "{out}");
    }
}

#[test]
fn cleanup_repository_symlinks_are_not_followed_in_both_scopes() {
    for scope in ["ignored", "artifacts"] {
        let (repo, id, wt) = disposable_cleanup_fixture(false);
        fixture_cache_tag(&wt, FIXTURE_CACHE_SIGNATURE);
        let external = repo.home.join("bare-source");
        git(
            &repo.root,
            &[
                "clone",
                "--bare",
                "-q",
                repo.root.to_str().unwrap(),
                external.to_str().unwrap(),
            ],
        );
        std::os::unix::fs::symlink(&external, wt.join("target/repository-link")).unwrap();
        let head = repo.head(&external);
        let out = stdout(
            repo.arc(&repo.root)
                .args(["integrate", &id, "--discard", scope]),
        );
        assert!(!wt.exists(), "{out}");
        assert_eq!(repo.head(&external), head);
        assert!(out.contains("discarded target/ (CACHEDIR.TAG)"), "{out}");
    }
}

fn assert_cleanup_retains_repository_in_tracked_directory(scope: &str, ignored: bool) {
    let repo = repo_with_gates();
    if ignored {
        repo.commit(&repo.root, ".gitignore", "target/\n", "test: ignore target");
    }
    let source = if ignored {
        "target/component/source.txt"
    } else {
        "component/source.txt"
    };
    let (id, wt) = approved_change(&repo, "tracked-nested-repo", source, "tracked source\n");
    let nested = wt.join(source).parent().unwrap().to_path_buf();
    git(&nested, &["init", "-b", "private"]);
    git(&nested, &["config", "user.name", "Fixture"]);
    git(
        &nested,
        &["config", "user.email", "fixture@example.invalid"],
    );
    git(&nested, &["config", "commit.gpgsign", "false"]);
    git(&nested, &["add", "source.txt"]);
    git(
        &nested,
        &["commit", "-m", "test: independent source history"],
    );
    git(
        &nested,
        &[
            "commit",
            "--allow-empty",
            "-m",
            "test: private nested commit",
        ],
    );
    let private = repo.head(&nested);
    let absent = Command::new("git")
        .current_dir(&repo.root)
        .args(["cat-file", "-e", &private])
        .output()
        .unwrap();
    assert!(!absent.status.success());
    if ignored {
        fs::write(wt.join("target/CACHEDIR.TAG"), FIXTURE_CACHE_SIGNATURE).unwrap();
        fs::write(wt.join("target/output"), "ignored output").unwrap();
    }
    let relative = nested.strip_prefix(&wt).unwrap().to_str().unwrap();
    for untracked in ["--untracked-files=all", "--untracked-files=normal"] {
        let status = git_out(
            &wt,
            &["status", "--porcelain", "--ignored=traditional", untracked],
        );
        assert!(!status.contains(relative), "{status}");
        if ignored {
            assert!(
                status.contains("target/CACHEDIR.TAG") && status.contains("target/output"),
                "{status}"
            );
        } else {
            assert!(status.is_empty(), "{status}");
        }
    }
    let out = stdout(
        repo.arc(&repo.root)
            .args(["integrate", &id, "--discard", scope]),
    );
    assert!(nested.exists(), "{out}");
    assert!(
        out.contains(&format!("{relative} (nested Git repository)")),
        "{out}"
    );
    assert_eq!(repo.head(&nested), private);
    assert_eq!(
        fs::read_to_string(nested.join("source.txt")).unwrap(),
        "tracked source\n"
    );
    assert!(
        !git_out(&repo.root, &["branch", "--list", "arc/tracked-nested-repo"]).is_empty(),
        "{out}"
    );
    assert!(!out.contains("discarded "), "{out}");
}

#[test]
fn cleanup_repository_tracked_component_inside_ignored_path_ignored_scope() {
    assert_cleanup_retains_repository_in_tracked_directory("ignored", true);
}

#[test]
fn cleanup_repository_tracked_component_inside_ignored_path_artifacts_scope() {
    assert_cleanup_retains_repository_in_tracked_directory("artifacts", true);
}

#[test]
fn cleanup_repository_tracked_component_outside_ignored_paths_ignored_scope() {
    assert_cleanup_retains_repository_in_tracked_directory("ignored", false);
}

#[test]
fn cleanup_repository_tracked_component_outside_ignored_paths_artifacts_scope() {
    assert_cleanup_retains_repository_in_tracked_directory("artifacts", false);
}

/// Invariant I8. Claim: a target advance during confirmation refuses integration
/// without ledger writes. Rejects shipping a merge tree that no gate evaluated
/// because the confirming readiness report reused the earlier target ref.
#[test]
fn confirmation_target_advance_never_ships_an_unevaluated_tree() {
    let repo = repo_with_gates();
    let (id, _) = approved_change(&repo, "confirmation-target", "change.txt", "change\n");
    let recorded = events(&repo, &id);
    let mut child = spawn_arc_at_rendezvous(
        &repo,
        &repo.root,
        &["integrate", &id, "--shape", "no-ff"],
        "integration-budget-confirmation",
        &[],
    );
    repo.commit(&repo.root, "other.txt", "other\n", "test: advance target");
    let advanced = repo.head(&repo.root);
    release_lock_wait(&mut child);
    let code = wait_for_exit(&mut child);
    assert!(
        !code.success(),
        "integration must refuse the unevaluated merge tree"
    );
    assert_eq!(
        repo.head(&repo.root),
        advanced,
        "integration must not move the target"
    );
    assert_eq!(events(&repo, &id), recorded, "refusal must record nothing");
}

#[test]
fn target_move_names_passed_branch_head_and_prospective_merged_tree() {
    let repo = repo_with_gates();
    let (change_id, worktree) =
        approved_change(&repo, "named-trees", "feature.txt", "feature work\n");
    let head_rev = repo.head(&worktree);
    let head_tree = git_out(&worktree, &["rev-parse", "HEAD^{tree}"]);
    let head_tree_short = &head_tree[..8];

    // Target moves with a non-conflicting commit; prospective merged tree differs from head_tree.
    repo.commit(
        &repo.root,
        "target_only.txt",
        "target\n",
        "feat: advance master",
    );
    let target_rev = repo.head(&repo.root);
    let merged_tree = git_out(
        &repo.root,
        &[
            "merge-tree",
            "--write-tree",
            "--no-messages",
            &target_rev,
            &head_rev,
        ],
    )
    .lines()
    .next()
    .unwrap()
    .trim()
    .to_string();
    let merged_tree_short = &merged_tree[..8];
    assert_ne!(head_tree, merged_tree);

    // Readiness decision and gate evidence identity stay unchanged under no-ff (exit 14, not ready, pending at merged tree).
    let check_json_out = repo
        .arc(&worktree)
        .args(["check", &change_id, "--shape", "no-ff", "--json"])
        .output()
        .unwrap();
    assert_eq!(check_json_out.status.code(), Some(14));
    let check_json: serde_json::Value = serde_json::from_slice(&check_json_out.stdout).unwrap();
    assert_eq!(check_json["schema"], "arc-check/4");
    assert_eq!(check_json["ready"], false);
    assert_eq!(check_json["head_tree"], head_tree);
    assert_eq!(check_json["merged_tree"], merged_tree);
    assert_eq!(check_json["gates"][0]["green_at_head"], false);
    assert_eq!(check_json["gates"][0]["result"], "pending");
    assert_eq!(check_json["gates"][0]["evaluated_tree"], merged_tree);
    assert!(check_json["gates"][0]["evidence_event_id"].is_null());
    assert_eq!(
        check_json["gates"][0]["branch_head_evidence"]["tree"],
        head_tree
    );
    assert_eq!(
        check_json["gates"][0]["branch_head_evidence"]["green"],
        true
    );
    assert!(check_json["gates"][0]["branch_head_evidence"]["event_id"].is_string());

    let status_json = json_stdout(repo.arc(&worktree).args(["status", &change_id]));
    assert_eq!(status_json["schema"], "arc-status/27");
    assert_eq!(status_json["head_tree"], head_tree);
    assert_eq!(status_json["merged_tree"], merged_tree);
    assert_eq!(
        status_json["gates"][0]["branch_head_evidence"]["tree"],
        head_tree
    );
    assert_eq!(status_json["gates"][0]["evaluated_tree"], merged_tree);

    // `arc show` must NOT print misleading "NOT green at head" when evaluating a merged tree.
    let show = stdout(repo.arc(&worktree).args(["show", &change_id]));
    assert!(!show.contains("NOT green at head"), "{show}");
    assert!(
        show.contains(&format!("NOT green at merged tree {merged_tree_short}")),
        "{show}"
    );
    assert!(
        show.contains(&format!("passed at branch-head tree {head_tree_short}")),
        "{show}"
    );

    // `arc check` and `arc check --explain` name both the passed branch-head tree and required merged tree.
    let check_text = String::from_utf8_lossy(
        &repo
            .arc(&worktree)
            .args(["check", &change_id, "--shape", "no-ff"])
            .output()
            .unwrap()
            .stdout,
    )
    .to_string();
    assert!(
        check_text.contains(&format!("prospective merged tree {merged_tree_short}")),
        "{check_text}"
    );
    assert!(
        check_text.contains(&format!("branch-head tree {head_tree_short} passed")),
        "{check_text}"
    );

    let explain_text = String::from_utf8_lossy(
        &repo
            .arc(&worktree)
            .args(["check", &change_id, "--shape", "no-ff", "--explain"])
            .output()
            .unwrap()
            .stdout,
    )
    .to_string();
    assert!(
        explain_text.contains(&format!("prospective merged tree {merged_tree_short}")),
        "{explain_text}"
    );
    assert!(
        explain_text.contains(&format!("branch-head tree {head_tree_short} passed")),
        "{explain_text}"
    );

    // Verifying against master makes the prospective merged tree green and shows it explicitly.
    repo.arc(&worktree)
        .args(["verify", &change_id, "--against", "master"])
        .assert()
        .success();
    let show_after = stdout(repo.arc(&worktree).args(["show", &change_id]));
    assert!(
        show_after.contains(&format!("green at merged tree {merged_tree_short}")),
        "{show_after}"
    );
}

/// Claim: on a bare dotfiles repository, integration without an explicit bare
/// work tree refuses cleanly and names both the explicit `GIT_DIR` +
/// `GIT_WORK_TREE` route and `arc close --assert-integrated`; guarded
/// integration with `GIT_DIR` + `GIT_WORK_TREE` refuses tracked modifications
/// and untracked write collisions, succeeds cleanly beside unrelated readable
/// and `0o000` untracked sentinels, cleans up the linked worktree via its own
/// administrative `GIT_DIR`, and leaves sentinels untouched and absent from the
/// object database; the manual fast-forward + `close --assert-integrated` route
/// also works cleanly.
#[test]
fn bare_dotfiles_guarded_integration_and_assert_integrated_route() {
    let fx = BareDotfilesFixture::new();
    let initial_target = fx.git_bare(&["rev-parse", "arch-linux"]);

    let wt = fx.fake_home.join(".worktrees/dotfiles-theme");
    let opened = stdout(fx.arc_bare().args([
        "begin",
        "dotfiles-theme",
        "--worktree",
        wt.to_str().unwrap(),
    ]));
    assert!(
        opened.contains("integration-route: bare repository"),
        "{opened}"
    );
    let change_id = opened_change_id(&opened);

    fs::write(wt.join(".config/codex/config.toml"), "theme = \"light\"\n").unwrap();
    git(&wt, &["add", ".config/codex/config.toml"]);
    git(&wt, &["commit", "-qm", "feat: switch codex theme"]);
    let approved_head = git_out(&wt, &["rev-parse", "HEAD"]);
    stdout(fx.arc_in(&wt).args(["snapshot", &change_id]));
    stdout(
        fx.arc_in(&wt)
            .args(["review", &change_id, "--verdict", "approved"]),
    );

    // 1. Without GIT_WORK_TREE, integrate refuses and names both supported routes.
    fx.arc_in(&wt)
        .args(["integrate", &change_id, "--dry-run"])
        .assert()
        .failure()
        .stderr(
            predicates::str::contains("bare repository")
                .and(predicates::str::contains("GIT_WORK_TREE="))
                .and(predicates::str::contains("--assert-integrated")),
        );
    assert_eq!(fx.git_bare(&["rev-parse", "arch-linux"]), initial_target);

    // 2. With GIT_DIR + GIT_WORK_TREE while fake-home carries unrelated tracked
    // edits, guarded integrate refuses before mutating any ref or file.
    fs::write(fx.fake_home.join(".bashrc"), "export A=local-edit\n").unwrap();
    fx.arc_bare()
        .args(["integrate", &change_id])
        .assert()
        .failure()
        .stderr(predicates::str::contains("tracked modifications"));
    assert_eq!(fx.git_bare(&["rev-parse", "arch-linux"]), initial_target);
    assert_eq!(
        fs::read_to_string(fx.fake_home.join(".bashrc")).unwrap(),
        "export A=local-edit\n"
    );
    fx.git_bare(&["checkout", "HEAD", "--", ".bashrc"]);

    // 3. Guarded integrate --dry-run and integrate --cleanup succeed beside
    // readable and 0o000 sentinels, updating fake-home and removing the linked worktree.
    let dry_run = stdout(fx.arc_bare().args(["integrate", &change_id, "--dry-run"]));
    assert!(
        dry_run.contains("dry-run: would integrate") && dry_run.contains("into arch-linux"),
        "{dry_run}"
    );
    let landed = stdout(fx.arc_bare().args(["integrate", &change_id, "--cleanup"]));
    assert!(
        landed.contains(&format!("integrated: {approved_head}"))
            && landed.contains("removed worktree"),
        "{landed}"
    );
    assert!(!wt.exists(), "linked worktree should be removed by cleanup");
    assert_eq!(fx.git_bare(&["rev-parse", "arch-linux"]), approved_head);
    assert_eq!(
        fs::read_to_string(fx.fake_home.join(".config/codex/config.toml")).unwrap(),
        "theme = \"light\"\n"
    );
    assert_eq!(
        fs::read_to_string(fx.fake_home.join("sentinel/secret.txt")).unwrap(),
        "SENTINEL-SECRET-CLI-PAYLOAD\n"
    );
    assert!(
        !fx.has_object(&fx.sentinel_oid),
        "guarded integration must never store fake-home sentinel in ODB"
    );

    // 4. Write-collision guard still refuses overwriting an untracked file in fake-home.
    let wt_collide = fx.fake_home.join(".worktrees/dotfiles-collide");
    let collide_id = opened_change_id(&stdout(fx.arc_bare().args([
        "begin",
        "dotfiles-collide",
        "--worktree",
        wt_collide.to_str().unwrap(),
    ])));
    fs::write(wt_collide.join("collide.conf"), "from-change\n").unwrap();
    git(&wt_collide, &["add", "collide.conf"]);
    git(&wt_collide, &["commit", "-qm", "feat: add collide.conf"]);
    stdout(fx.arc_in(&wt_collide).args(["snapshot", &collide_id]));
    stdout(
        fx.arc_in(&wt_collide)
            .args(["review", &collide_id, "--verdict", "approved"]),
    );
    fs::write(fx.fake_home.join("collide.conf"), "local-untracked\n").unwrap();
    fx.arc_bare()
        .args(["integrate", &collide_id])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "untracked or ignored: collide.conf",
        ));
    assert_eq!(
        fs::read_to_string(fx.fake_home.join("collide.conf")).unwrap(),
        "local-untracked\n"
    );
    assert_eq!(fx.git_bare(&["rev-parse", "arch-linux"]), approved_head);

    // 5. Supported manual fast-forward + `arc close --assert-integrated` route.
    let wt_manual = fx.fake_home.join(".worktrees/dotfiles-manual");
    let manual_id = opened_change_id(&stdout(fx.arc_bare().args([
        "begin",
        "dotfiles-manual",
        "--worktree",
        wt_manual.to_str().unwrap(),
    ])));
    fs::write(wt_manual.join(".bashrc"), "export A=manual\n").unwrap();
    git(&wt_manual, &["add", ".bashrc"]);
    git(&wt_manual, &["commit", "-qm", "feat: manual bashrc update"]);
    let manual_head = git_out(&wt_manual, &["rev-parse", "HEAD"]);
    stdout(fx.arc_in(&wt_manual).args(["snapshot", &manual_id]));
    fx.git_bare(&["merge", "--ff-only", &manual_head]);
    stdout(fx.arc_in(&wt_manual).args([
        "close",
        &manual_id,
        "--assert-integrated",
        &manual_head,
        "--target-before",
        &approved_head,
    ]));
    let closed = json_stdout(fx.arc_in(&wt_manual).args(["status", &manual_id, "--json"]));
    assert_eq!(closed["state"], "closed", "{closed}");
    assert_eq!(
        closed["closure"]["integrated_commit"], manual_head,
        "{closed}"
    );
    assert_eq!(
        closed["closure"]["target_before"], approved_head,
        "{closed}"
    );
}

#[test]
fn bare_integrate_infers_change_from_worktree_and_refuses_on_master() {
    let repo = Repo::new();
    let change_id = opened_change_id(&stdout(repo.arc(&repo.root).args(["begin", "infer-me"])));
    let wt = repo.home.join(".worktrees/repo-infer-me");
    repo.commit(&wt, "infer.txt", "hello\n", "feat: inferred integrate");
    stdout(repo.arc(&wt).args(["snapshot", &change_id]));
    stdout(
        repo.arc(&wt)
            .args(["review", &change_id, "--verdict", "approved"]),
    );

    // On master, bare `arc integrate` still refuses with the selector error.
    repo.arc(&repo.root)
        .args(["integrate"])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "provide a change or at least one --tag",
        ));

    // Inside the open change worktree, bare `arc integrate` infers and integrates it.
    repo.arc(&wt).args(["integrate"]).assert().success();
    let status = json_stdout(repo.arc(&repo.root).args(["status", &change_id, "--json"]));
    assert_eq!(status["closure"]["outcome"], "integrated", "{status}");
    assert!(repo.root.join("infer.txt").exists());
}

#[test]
fn plan_flag_links_changes_and_advises_on_integrate_and_land() {
    let repo = Repo::new();
    let write_journal = |topic: &str, kind: &str| -> String {
        let path = stdout(
            repo.arc(&repo.root)
                .args(["journal", "note", topic, "--kind", kind, "--body-file", "-"])
                .write_stdin(format!("# {topic}\n")),
        );
        Path::new(path.trim())
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned()
    };

    let note_file = write_journal("not-a-plan", "note");
    repo.arc(&repo.root)
        .args(["begin", "reject-non-plan", "--plan", &note_file])
        .assert()
        .failure()
        .stderr(predicates::str::contains("not a plan"));

    // 1. `arc begin --plan <plan>` links journal_ref and advises on `arc integrate`.
    let begin_plan = write_journal("begin-plan-topic", "plan");
    let c1 = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "from-plan-flag",
        "--plan",
        &begin_plan,
    ])));
    let wt1 = repo.home.join(".worktrees/repo-from-plan-flag");
    repo.commit(&wt1, "p1.txt", "1\n", "feat: begin --plan");
    stdout(repo.arc(&wt1).args(["snapshot", &c1]));
    stdout(
        repo.arc(&wt1)
            .args(["review", &c1, "--verdict", "approved"]),
    );
    let int1 = repo
        .arc(&repo.root)
        .args(["integrate", &c1])
        .output()
        .unwrap();
    assert!(
        int1.status.success(),
        "{}",
        String::from_utf8_lossy(&int1.stderr)
    );
    let int1_err = String::from_utf8_lossy(&int1.stderr);
    assert!(
        int1_err.contains(&format!("every promotion of {begin_plan} has closed")),
        "{int1_err}"
    );
    assert!(
        int1_err.contains("arc journal conclusion begin-plan-topic"),
        "{int1_err}"
    );
    assert!(
        int1_err.contains(&format!("arc journal consume {begin_plan} --outcome done")),
        "{int1_err}"
    );

    // 2. `arc brief --plan <plan>` (without --plan-slice) links plan_ref and advises on `arc integrate`.
    let brief_plan = write_journal("brief-plan-topic", "plan");
    let c2 = opened_change_id(&stdout(
        repo.arc(&repo.root).args(["begin", "brief-plan-flag"]),
    ));
    let wt2 = repo.home.join(".worktrees/repo-brief-plan-flag");
    let brief_json = json_stdout(repo.arc(&wt2).args([
        "brief",
        &c2,
        "--body",
        "Whole-plan brief.",
        "--plan",
        &brief_plan,
        "--json",
    ]));
    assert_eq!(brief_json["brief"]["plan_ref"], brief_plan, "{brief_json}");
    assert!(brief_json["brief"]["plan_slice"].is_null(), "{brief_json}");
    let brief_text = stdout(repo.arc(&wt2).args(["brief", &c2]));
    assert!(
        brief_text.contains(&format!("plan-ref: {brief_plan}")),
        "{brief_text}"
    );
    repo.commit(&wt2, "p2.txt", "2\n", "feat: brief --plan");
    stdout(repo.arc(&wt2).args(["snapshot", &c2]));
    stdout(
        repo.arc(&wt2)
            .args(["review", &c2, "--verdict", "approved"]),
    );
    let int2 = repo
        .arc(&repo.root)
        .args(["integrate", &c2])
        .output()
        .unwrap();
    assert!(
        int2.status.success(),
        "{}",
        String::from_utf8_lossy(&int2.stderr)
    );
    let int2_err = String::from_utf8_lossy(&int2.stderr);
    assert!(
        int2_err.contains(&format!("every promotion of {brief_plan} has closed")),
        "{int2_err}"
    );
    assert!(
        int2_err.contains("arc journal conclusion brief-plan-topic"),
        "{int2_err}"
    );
    assert!(
        int2_err.contains(&format!("arc journal consume {brief_plan} --outcome done")),
        "{int2_err}"
    );

    // 3. `arc land` also advises when landing closes the last promotion of a brief-linked plan.
    let land_repo = Repo::new();
    fs::create_dir_all(land_repo.root.join(".arc")).unwrap();
    land_repo.commit(
        &land_repo.root,
        ".arc/gates.toml",
        "[gates.ok]\ncommand = \"true\"\n",
        "test: declare landing gate",
    );
    let land_plan_path = stdout(
        land_repo
            .arc(&land_repo.root)
            .args([
                "journal",
                "note",
                "land-plan-topic",
                "--kind",
                "plan",
                "--body-file",
                "-",
            ])
            .write_stdin("# land-plan-topic\n"),
    );
    let land_plan = Path::new(land_plan_path.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let c3 = opened_change_id(&stdout(
        land_repo
            .arc(&land_repo.root)
            .args(["begin", "land-plan-flag"]),
    ));
    let wt3 = land_repo.home.join(".worktrees/repo-land-plan-flag");
    stdout(land_repo.arc(&wt3).args([
        "brief",
        &c3,
        "--body",
        "Landed plan brief.",
        "--plan-ref",
        &land_plan,
        "--plan-slice",
        "slice-one",
    ]));
    land_repo.commit(&wt3, "p3.txt", "3\n", "feat: land brief --plan-ref");
    stdout(land_repo.arc(&wt3).args(["snapshot", &c3]));
    stdout(land_repo.arc(&wt3).args(["verify", &c3, "--all"]));
    stdout(
        land_repo
            .arc(&wt3)
            .args(["review", &c3, "--verdict", "approved"]),
    );
    let landed = land_repo
        .arc(&land_repo.root)
        .args(["land", &c3])
        .output()
        .unwrap();
    assert!(
        landed.status.success(),
        "{}",
        String::from_utf8_lossy(&landed.stderr)
    );
    let land_err = String::from_utf8_lossy(&landed.stderr);
    assert!(
        land_err.contains(&format!("every promotion of {land_plan} has closed")),
        "{land_err}"
    );
    assert!(
        land_err.contains("arc journal conclusion land-plan-topic"),
        "{land_err}"
    );
    assert!(
        land_err.contains(&format!("arc journal consume {land_plan} --outcome done")),
        "{land_err}"
    );
}

#[test]
fn cleanup_keeps_t3_host_worktree_and_adopted_branch() {
    let repo = repo_with_gates();
    let t3_home = repo.home.join("cleanup-t3");
    let wt = t3_home.join("worktrees/repo/t3-host-wt");
    fs::create_dir_all(wt.parent().unwrap()).unwrap();
    git(
        &repo.root,
        &[
            "worktree",
            "add",
            "-b",
            "t3/host-feat",
            wt.to_str().unwrap(),
        ],
    );
    let begin_out = stdout(
        repo.arc(&wt)
            .env("T3CODE_HOME", &t3_home)
            .args(["begin", "host-feat"]),
    );
    let id = opened_change_id(&begin_out);
    repo.commit(&wt, "host.txt", "host\n", "feat: host change");
    stdout(repo.arc(&wt).args(["snapshot", &id]));
    repo.arc(&wt)
        .args(["verify", &id, "--gate", "smoke"])
        .assert()
        .success();
    repo.arc(&wt)
        .args(["review", &id, "--verdict", "approved"])
        .assert()
        .success();

    let out = stdout(repo.arc(&repo.root).args(["integrate", &id, "--cleanup"]));
    assert!(
        out.contains(&format!(
            "kept worktree {}: host-owned (t3); settling the T3 thread releases it",
            wt.display()
        )),
        "{out}"
    );
    assert!(wt.exists(), "host-owned T3 worktree must be kept");
    assert!(!git_out(&repo.root, &["branch", "--list", "t3/host-feat"]).is_empty());

    // Even when the host worktree is removed externally beforehand so the
    // adopted branch is unattached, branch_created: false prevents deletion.
    let wt_ext = t3_home.join("worktrees/repo/t3-ext-wt");
    git(
        &repo.root,
        &[
            "worktree",
            "add",
            "-b",
            "t3/ext-feat",
            wt_ext.to_str().unwrap(),
        ],
    );
    let ext_begin = stdout(
        repo.arc(&wt_ext)
            .env("T3CODE_HOME", &t3_home)
            .args(["begin", "ext-feat"]),
    );
    let ext_id = opened_change_id(&ext_begin);
    repo.commit(&wt_ext, "ext.txt", "ext\n", "feat: ext host change");
    stdout(repo.arc(&wt_ext).args(["snapshot", &ext_id]));
    repo.arc(&wt_ext)
        .args(["verify", &ext_id, "--gate", "smoke"])
        .assert()
        .success();
    repo.arc(&wt_ext)
        .args(["review", &ext_id, "--verdict", "approved"])
        .assert()
        .success();
    git(
        &repo.root,
        &["worktree", "remove", wt_ext.to_str().unwrap()],
    );
    assert!(!wt_ext.exists());

    let ext_out = stdout(
        repo.arc(&repo.root)
            .args(["integrate", &ext_id, "--cleanup"]),
    );
    assert!(
        ext_out.contains("kept branch t3/ext-feat: not created by arc"),
        "{ext_out}"
    );
    assert!(
        !git_out(&repo.root, &["branch", "--list", "t3/ext-feat"]).is_empty(),
        "adopted branch must survive cleanup even when unattached"
    );

    // Normal arc-created branch (branch_created: Some(true)) still deletes on cleanup.
    let (arc_id, arc_wt) = approved_change(&repo, "arc-created", "arc.txt", "arc\n");
    let arc_state = json_stdout(repo.arc(&repo.root).args(["show", &arc_id, "--json"]));
    assert_eq!(arc_state["branch_created"], true);
    let arc_out = stdout(
        repo.arc(&repo.root)
            .args(["integrate", &arc_id, "--cleanup"]),
    );
    assert!(
        arc_out.contains("deleted branch arc/arc-created"),
        "{arc_out}"
    );
    assert!(!arc_wt.exists());
    assert!(git_out(&repo.root, &["branch", "--list", "arc/arc-created"]).is_empty());
}

#[test]
fn cleanup_ignores_checkout_host_when_worktree_created_is_true() {
    let repo = repo_with_gates();
    let (id, wt) = approved_change(&repo, "host-provenance-only", "prov.txt", "prov\n");
    let dir = repo.root.join(".git/arc/changes").join(&id).join("events");
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let mut event: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        if event["event_type"] == "change-opened" {
            event["checkout_host"] = "t3".into();
            fs::write(path, serde_json::to_vec(&event).unwrap()).unwrap();
        }
    }
    let state = json_stdout(repo.arc(&repo.root).args(["show", &id, "--json"]));
    assert_eq!(state["worktree_created"], true);
    assert_eq!(state["checkout_host"], "t3");

    let out = stdout(repo.arc(&repo.root).args(["integrate", &id, "--cleanup"]));
    assert!(out.contains("removed worktree"), "{out}");
    assert!(
        out.contains("deleted branch arc/host-provenance-only"),
        "{out}"
    );
    assert!(!wt.exists());
    assert!(git_out(
        &repo.root,
        &["branch", "--list", "arc/host-provenance-only"]
    )
    .is_empty());
}

fn events_of_repo(repo: &Repo) -> Vec<serde_json::Value> {
    let dir = repo.root.join(".git/arc/repository/events");
    if !dir.is_dir() {
        return Vec::new();
    }
    let mut events = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|s| s.to_str()) == Some("json") {
            let value: serde_json::Value =
                serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            events.push(value);
        }
    }
    events
}

#[test]
fn integrate_together_mode_is_strictly_by_flag_and_refuses_mismatched_flags() {
    let repo = repo_with_gates();
    let (id, wt) = approved_change(&repo, "solo-together", "solo.txt", "solo\n");

    // Queue-only flags refused with exit 2 when --together is set.
    let basis_file = repo.home.join("basis.json");
    fs::write(&basis_file, "{}").unwrap();
    let queue_only_cases: Vec<Vec<&str>> = vec![
        vec!["integrate", "--together", &id, "--provisional"],
        vec![
            "integrate",
            "--together",
            &id,
            "--provisional",
            "--for-replica",
            "rep-1",
        ],
        vec![
            "integrate",
            "--together",
            &id,
            "--provisional",
            "--for-forge",
            "pr:1",
        ],
        vec!["integrate", "--together", &id, "--shape", "ff-only"],
        vec!["integrate", "--together", &id, "--message", "merge msg"],
        vec![
            "integrate",
            "--together",
            &id,
            "--expect-basis",
            basis_file.to_str().unwrap(),
        ],
        vec!["integrate", "--together", &id, "--tag", "series"],
        vec![
            "integrate",
            "--together",
            &id,
            "--debt",
            "reason",
            "--importance",
            "high",
        ],
        vec![
            "integrate",
            "--together",
            &id,
            "--debt",
            "reason",
            "--kind",
            "nothing-read",
        ],
        vec![
            "integrate",
            "--together",
            &id,
            "--debt",
            "reason",
            "--read",
            "ev-1",
        ],
        vec![
            "integrate",
            "--together",
            &id,
            "--debt",
            "reason",
            "--qualifier",
            "same-model",
        ],
    ];
    for args in queue_only_cases {
        repo.arc(&repo.root)
            .args(&args)
            .assert()
            .code(2)
            .stderr(predicates::str::contains("--together"));
    }

    // Bare worktree inference is refused with exit 2 in --together mode.
    repo.arc(&wt)
        .args(["integrate", "--together"])
        .assert()
        .code(2)
        .stderr(predicates::str::contains("named change arguments"));

    // Together-only flags refused with exit 2 when --together is absent.
    let together_only_cases: Vec<Vec<&str>> = vec![
        vec!["integrate", &id, "--preview"],
        vec![
            "integrate",
            &id,
            "--preview",
            "--diagnose",
            "smoke:cli:t",
            "--max-comparisons",
            "2",
        ],
        vec!["integrate", &id, "--diagnose", "smoke:cli:t"],
        vec!["integrate", &id, "--evidence", "full=a:b:c:d:e"],
        vec!["integrate", &id, "--max-comparisons", "2"],
        vec!["integrate", &id, "--max-attempts", "2"],
    ];
    for args in together_only_cases {
        repo.arc(&repo.root)
            .args(&args)
            .assert()
            .code(2)
            .stderr(predicates::str::contains("--together"));
    }

    // Recovery flag conflicts and requirements exit 2.
    for args in [
        vec![
            "integrate",
            "--recover",
            "att-1",
            "--abandon",
            "att-2",
            "--reason",
            "x",
        ],
        vec!["integrate", "--abandon", "att-1"],
        vec!["integrate", "--reason", "x"],
        vec!["integrate", "--recover", "att-1", &id],
        vec!["integrate", "--recover", "att-1", "--shape", "ff-only"],
        vec!["integrate", "--recover", "att-1", "--provisional"],
    ] {
        repo.arc(&repo.root).args(&args).assert().code(2);
    }

    // --into maps to land's target branch in --together --dry-run --json.
    git(&repo.root, &["branch", "release"]);
    let plan = json_stdout(repo.arc(&repo.root).args([
        "integrate",
        "--together",
        &id,
        "--into",
        "release",
        "--dry-run",
        "--json",
    ]));
    assert_eq!(plan["schema"], "arc-landing-plan/1", "{plan}");
    assert_eq!(plan["target_branch"], "release", "{plan}");
    assert_eq!(plan["members"].as_array().unwrap().len(), 1, "{plan}");

    // Single-change --together still selects atomic landing (never by count).
    repo.arc(&repo.root)
        .args(["integrate", "--together", &id])
        .assert()
        .success()
        .stdout(predicates::str::contains("landed:"));
    let completions: Vec<_> = events_of_repo(&repo)
        .into_iter()
        .filter(|e| e["event_type"] == "landing-completed")
        .collect();
    assert_eq!(completions.len(), 1, "{completions:?}");
    assert_eq!(
        completions[0]["members"].as_array().unwrap().len(),
        1,
        "{completions:?}"
    );
}

#[test]
fn integrate_together_multi_member_cleanup_and_warning_on_unmerged_branch() {
    // 1. Stacked landing with --cleanup removes clean owned worktrees and deletes merged branches.
    let repo = repo_with_gates();
    let (a_id, a_wt) = approved_change(&repo, "stack-a", "a.txt", "a\n");
    let a_head = repo.head(&a_wt);
    let (b_id, b_wt) =
        approved_change_based_on(&repo, "stack-b", "b.txt", "b\n", &[&a_id], Some(&a_head));
    let out =
        stdout(
            repo.arc(&repo.root)
                .args(["integrate", "--together", &a_id, &b_id, "--cleanup"]),
        );
    assert!(out.contains("landed:"), "{out}");
    assert!(!a_wt.exists(), "a worktree should be removed:\n{out}");
    assert!(!b_wt.exists(), "b worktree should be removed:\n{out}");
    assert!(git_out(&repo.root, &["branch", "--list", "arc/stack-a"]).is_empty());
    assert!(git_out(&repo.root, &["branch", "--list", "arc/stack-b"]).is_empty());
    assert!(events_of_repo(&repo)
        .iter()
        .any(|e| e["event_type"] == "landing-completed"));

    // 2. Composed (replayed) landing with --cleanup warns on stderr when a replayed branch
    //    cannot be deleted with `git branch -d`, without failing or invalidating the landing.
    let repo2 = repo_with_gates();
    let (x_id, x_wt) = approved_change(&repo2, "comp-x", "x.txt", "x\n");
    let (y_id, y_wt) = approved_change(&repo2, "comp-y", "y.txt", "y\n");
    let output = repo2
        .arc(&repo2.root)
        .args(["integrate", "--together", &x_id, &y_id, "--cleanup"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("warning: integration recorded; cleanup branch arc/comp-y failed"),
        "expected cleanup warning for replayed branch, got:\n{stderr}"
    );
    assert!(!x_wt.exists());
    assert!(!y_wt.exists());
    assert!(events_of_repo(&repo2)
        .iter()
        .any(|e| e["event_type"] == "landing-completed"));
    assert_eq!(
        json_stdout(repo2.arc(&repo2.root).args(["show", &x_id, "--json"]))["closure"]["outcome"],
        "integrated"
    );
    assert_eq!(
        json_stdout(repo2.arc(&repo2.root).args(["show", &y_id, "--json"]))["closure"]["outcome"],
        "integrated"
    );
}

#[test]
fn integrate_together_recover_and_abandon_on_integrate() {
    // 1. Recover an interrupted attempt that moved the target.
    let repo_rec = repo_with_gates();
    let (c1, c1_wt) = approved_change(&repo_rec, "rec-a", "a.txt", "a\n");
    let c1_head = repo_rec.head(&c1_wt);
    let (c2, _) =
        approved_change_based_on(&repo_rec, "rec-b", "b.txt", "b\n", &[&c1], Some(&c1_head));
    let crashed = repo_rec
        .arc(&repo_rec.root)
        .env("ARC_TEST_LANDING_CRASH", "moved")
        .args(["integrate", "--together", &c1, &c2])
        .output()
        .unwrap();
    assert_eq!(crashed.status.code(), Some(86));
    let attempt = String::from_utf8_lossy(&crashed.stdout)
        .lines()
        .find_map(|line| line.strip_prefix("landing: "))
        .unwrap()
        .to_string();
    repo_rec
        .arc(&repo_rec.root)
        .args(["integrate", "--recover", &attempt])
        .assert()
        .success();
    assert!(events_of_repo(&repo_rec)
        .iter()
        .any(|e| e["event_type"] == "landing-completed"));

    // 2. Abandon an interrupted attempt whose target did not move.
    let repo_ab = repo_with_gates();
    let (d1, d1_wt) = approved_change(&repo_ab, "ab-a", "a.txt", "a\n");
    let d1_head = repo_ab.head(&d1_wt);
    let (d2, _) =
        approved_change_based_on(&repo_ab, "ab-b", "b.txt", "b\n", &[&d1], Some(&d1_head));
    let crashed = repo_ab
        .arc(&repo_ab.root)
        .env("ARC_TEST_LANDING_CRASH", "prepared")
        .args(["integrate", "--together", &d1, &d2])
        .output()
        .unwrap();
    assert_eq!(crashed.status.code(), Some(86));
    let attempt = String::from_utf8_lossy(&crashed.stdout)
        .lines()
        .find_map(|line| line.strip_prefix("landing: "))
        .unwrap()
        .to_string();
    repo_ab
        .arc(&repo_ab.root)
        .args([
            "integrate",
            "--abandon",
            &attempt,
            "--reason",
            "cancelled during test",
        ])
        .assert()
        .success();
    assert!(events_of_repo(&repo_ab)
        .iter()
        .any(|e| e["event_type"] == "landing-abandoned"));
    assert_eq!(
        json_stdout(repo_ab.arc(&repo_ab.root).args(["status", &d1, "--json"]))["state"],
        "open"
    );
    assert_eq!(
        json_stdout(repo_ab.arc(&repo_ab.root).args(["status", &d2, "--json"]))["state"],
        "open"
    );
}

#[test]
fn integrate_together_gate_failure_closes_nothing() {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/gates.toml"),
        "[gates.smoke]\ncommand = \"test ! -f fail-gate.txt\"\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/gates.toml"]);
    git(
        &repo.root,
        &["commit", "-m", "test: declare failing top gate"],
    );
    let master_before = repo.head(&repo.root);

    let (a_id, a_wt) = approved_change(&repo, "gf-a", "ok.txt", "ok\n");
    let a_head = repo.head(&a_wt);
    let b_id = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "gf-b",
        "--blocked-by",
        &a_id,
        "--base",
        &a_head,
    ])));
    let b_wt = repo.home.join(".worktrees").join("repo-gf-b");
    repo.commit(&b_wt, "fail-gate.txt", "boom\n", "feat: fail gate");
    stdout(repo.arc(&b_wt).args(["snapshot", &b_id]));
    repo.arc(&b_wt)
        .args(["review", &b_id, "--verdict", "approved"])
        .assert()
        .success();

    repo.arc(&repo.root)
        .args(["integrate", "--together", &a_id, &b_id])
        .assert()
        .code(5);
    assert_eq!(repo.head(&repo.root), master_before);
    assert_eq!(
        json_stdout(repo.arc(&repo.root).args(["status", &a_id, "--json"]))["state"],
        "open"
    );
    assert_eq!(
        json_stdout(repo.arc(&repo.root).args(["status", &b_id, "--json"]))["state"],
        "open"
    );
}

#[test]
fn snapshot_squash_contract_checks_and_verify() {
    let repo = repo_with_gates();
    let id = opened_change_id(&stdout(repo.arc(&repo.root).args(["begin", "snap-sq"])));
    let wt = repo.home.join(".worktrees").join("repo-snap-sq");

    // 1. Flag validation: missing -m, conflicts with --amend and --base.
    for args in [
        vec!["snapshot", &id, "--squash"],
        vec!["snapshot", &id, "--squash", "-m", "x", "--amend", "ps-01"],
        vec!["snapshot", &id, "--squash", "-m", "x", "--base", "master"],
    ] {
        repo.arc(&wt).args(&args).assert().code(2);
    }

    // 2. Single-commit same-message is a no-op rewrite + plain snapshot.
    fs::write(wt.join("one.txt"), "1\n").unwrap();
    git(&wt, &["add", "one.txt"]);
    git(&wt, &["commit", "-m", "feat: single"]);
    let one_head = repo.head(&wt);
    repo.arc(&wt)
        .args(["snapshot", &id, "--squash", "-m", "feat: single"])
        .assert()
        .success();
    assert_eq!(repo.head(&wt), one_head);

    // 3. Single-commit different-message rewrites commit message.
    repo.arc(&wt)
        .args(["snapshot", &id, "--squash", "-m", "feat: renamed"])
        .assert()
        .success();
    assert_ne!(repo.head(&wt), one_head);
    assert_eq!(
        git_out(&wt, &["log", "-1", "--format=%B"]).trim(),
        "feat: renamed"
    );

    // 4. Multi-commit squash warns about dropped trailers only, omits kept ones,
    //    carries no approvals, and runs --verify --gate smoke after rewrite.
    repo.arc(&wt)
        .args(["review", &id, "--verdict", "approved"])
        .assert()
        .success();
    assert_eq!(
        json_stdout(repo.arc(&repo.root).args(["status", &id, "--json"]))["has_valid_approval"],
        true
    );
    fs::write(wt.join("two.txt"), "2\n").unwrap();
    git(&wt, &["add", "two.txt"]);
    git(
        &wt,
        &[
            "commit",
            "-m",
            "feat: second\n\nFixes: #123\nKept-by: dev@example.test",
        ],
    );
    let tree_before = git_out(&wt, &["rev-parse", "HEAD^{tree}"]);
    let out = repo
        .arc(&wt)
        .args([
            "snapshot",
            &id,
            "--squash",
            "-m",
            "feat: combined\n\nKept-by: dev@example.test",
            "--verify",
            "--gate",
            "smoke",
            "--rerun",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("note: squashed commits carried trailer lines absent from --message:"),
        "{stderr}"
    );
    assert!(stderr.contains("Fixes: #123"), "{stderr}");
    assert!(
        !stderr.contains("Kept-by: dev@example.test"),
        "kept trailer should not be listed as absent:\n{stderr}"
    );
    assert_eq!(git_out(&wt, &["rev-parse", "HEAD^{tree}"]), tree_before);
    assert_eq!(
        git_out(&wt, &["rev-list", "--count", "master..HEAD"]).trim(),
        "1"
    );
    let status = json_stdout(repo.arc(&repo.root).args(["status", &id, "--json"]));
    assert_eq!(status["has_valid_approval"], false, "{status}");
    assert_eq!(status["gates"][0]["result"], "pass", "{status}");

    // 5. Merge commit in base..head is refused naming `arc rebase`.
    let merge_id = opened_change_id(&stdout(repo.arc(&repo.root).args(["begin", "snap-merge"])));
    let m_wt = repo.home.join(".worktrees").join("repo-snap-merge");
    repo.commit(&m_wt, "m1.txt", "1\n", "feat: m1");
    git(&m_wt, &["checkout", "-q", "-b", "side-branch", "HEAD~1"]);
    repo.commit(&m_wt, "m2.txt", "2\n", "feat: m2");
    git(&m_wt, &["checkout", "-q", "arc/snap-merge"]);
    git(
        &m_wt,
        &["merge", "--no-ff", "-q", "-m", "merge side", "side-branch"],
    );
    let merge_head = repo.head(&m_wt);
    repo.arc(&m_wt)
        .args(["snapshot", &merge_id, "--squash", "-m", "feat: bad"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("arc rebase"));
    assert_eq!(repo.head(&m_wt), merge_head);
}

#[test]
fn rounds_namespace_maps_parity_and_role_boundaries() {
    let repo = repo_with_gates();

    // Bare group maps work without actor and write no ledger state.
    for group in [
        vec!["rounds"],
        vec!["rounds", "ladder"],
        vec!["rounds", "external"],
        vec!["rounds", "pass"],
    ] {
        let out = stdout(
            repo.arc(&repo.root)
                .env_remove("ARC_ACTOR")
                .env_remove("ARC_HARNESS")
                .env_remove("ARC_SESSION")
                .args(&group),
        );
        assert!(out.lines().count() <= 30, "{group:?}:\n{out}");
    }
    assert!(!repo.root.join(".git/arc").exists());

    let id = opened_change_id(&stdout(repo.arc(&repo.root).args(["begin", "rounds-demo"])));
    let wt = repo.home.join(".worktrees").join("repo-rounds-demo");
    repo.commit(&wt, "r.txt", "r\n", "feat: r");
    stdout(repo.arc(&wt).args(["snapshot", &id]));
    let head = repo.head(&wt);

    // Role boundaries match top-level commands identically.
    for role in ["implementer", "reviewer"] {
        repo.arc(&repo.root)
            .args(["--role", role, "rounds", "limit", &id, "4"])
            .assert()
            .failure()
            .stderr(predicates::str::contains("lead"));
        repo.arc(&repo.root)
            .args([
                "--role",
                role,
                "rounds",
                "guard",
                &id,
                "round-limit",
                "narrow-repair",
                "--basis",
                "tok",
                "--rationale-event",
                "ev",
            ])
            .assert()
            .failure()
            .stderr(predicates::str::contains("lead"));
    }
    repo.arc(&repo.root)
        .args([
            "--role",
            "implementer",
            "rounds",
            "external",
            "verdict",
            &id,
            "--verdict",
            "approved",
            "--decided-by",
            "ext",
            "--reference",
            "https://example.invalid/pr/1",
            "--revision",
            &head,
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("reviewer or lead"));
    // Bare `arc rounds external` map remains readable to implementer.
    repo.arc(&repo.root)
        .args(["--role", "implementer", "rounds", "external"])
        .assert()
        .success();

    // Command parity under `arc rounds`.
    repo.arc(&repo.root)
        .args(["rounds", "limit", &id, "4", "--reason", "extra round"])
        .assert()
        .success();
    let status = json_stdout(repo.arc(&repo.root).args(["status", &id, "--json"]));
    assert_eq!(status["routing_review_rounds"], 4, "{status}");

    let ladder_new = repo
        .arc(&repo.root)
        .args(["rounds", "ladder", "show", "--json"])
        .output()
        .unwrap();
    let ladder_old = repo
        .arc(&repo.root)
        .args(["review-ladder", "show", "--json"])
        .output()
        .unwrap();
    assert_eq!(ladder_new.status.code(), ladder_old.status.code());
    assert_eq!(ladder_new.stderr, ladder_old.stderr);
    assert_eq!(ladder_new.stdout, ladder_old.stdout);

    // Guard reaches the same handler (rejects bogus token cleanly as lead).
    repo.arc(&repo.root)
        .args([
            "rounds",
            "guard",
            &id,
            "round-limit",
            "narrow-repair",
            "--basis",
            "missing-token",
            "--rationale-event",
            "missing-ev",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("rationale").or(predicates::str::contains("guard")));

    // Finding, comment, reply.
    let finding_out = stdout(repo.arc(&repo.root).args([
        "rounds",
        "finding",
        &id,
        "--summary",
        "Check empty case",
        "--body",
        "Needs guard",
    ]));
    let finding_ev = finding_out
        .lines()
        .find_map(|line| line.strip_prefix("event: "))
        .unwrap_or_else(|| finding_out.split_whitespace().last().unwrap())
        .to_string();
    repo.arc(&repo.root)
        .args(["rounds", "comment", &id, "--body", "Noted"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["rounds", "reply", &id, &finding_ev, "--body", "Will fix"])
        .assert()
        .success();

    // External verdict allowed for reviewer.
    repo.arc(&repo.root)
        .args([
            "--role",
            "reviewer",
            "rounds",
            "external",
            "verdict",
            &id,
            "--verdict",
            "approved",
            "--decided-by",
            "ext",
            "--reference",
            "https://example.invalid/pr/1",
            "--revision",
            &head,
        ])
        .assert()
        .success();

    // Pass lifecycle under `arc rounds pass`.
    let pass_open = stdout(repo.arc(&repo.root).args([
        "rounds",
        "pass",
        "open",
        "--member",
        &format!("{id}:ps-01"),
    ]));
    let pass_id = pass_open
        .lines()
        .find_map(|line| line.strip_prefix("pass: "))
        .unwrap_or_else(|| pass_open.split_whitespace().last().unwrap())
        .to_string();
    let passes = json_stdout(
        repo.arc(&repo.root)
            .args(["rounds", "pass", "list", "--json"]),
    );
    assert!(
        passes
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["pass_id"] == pass_id),
        "{passes}"
    );
    repo.arc(&repo.root)
        .args(["rounds", "pass", "complete", &pass_id])
        .assert()
        .success();
    let pass_open2 = stdout(repo.arc(&repo.root).args([
        "rounds",
        "pass",
        "open",
        "--member",
        &format!("{id}:ps-01"),
    ]));
    let pass_id2 = pass_open2
        .lines()
        .find_map(|line| line.strip_prefix("pass: "))
        .unwrap_or_else(|| pass_open2.split_whitespace().last().unwrap())
        .to_string();
    repo.arc(&repo.root)
        .args([
            "rounds",
            "pass",
            "abandon",
            &pass_id2,
            "--reason",
            "superseded",
        ])
        .assert()
        .success();
}

fn setup_t3_env(repo: &Repo, env_id: &str) -> PathBuf {
    let t3_home = repo.home.join(".t3");
    let userdata = t3_home.join("userdata");
    fs::create_dir_all(&userdata).unwrap();
    fs::write(userdata.join("environment-id"), format!("{env_id}\n")).unwrap();
    t3_home
}

fn approved_change_with_t3(
    repo: &Repo,
    t3_home: &Path,
    thread_id: &str,
    slug: &str,
    blocked_by: &[&str],
    base: Option<&str>,
) -> (String, PathBuf) {
    let mut args = vec!["begin", slug, "--tag", "series"];
    if let Some(base) = base {
        args.extend(["--base", base]);
    }
    for blocker in blocked_by {
        args.push("--blocked-by");
        args.push(blocker);
    }
    let session_link = format!("t3-thread://v2/env-1/{thread_id}");
    let change_id = opened_change_id(&stdout(
        repo.arc(&repo.root)
            .env("T3CODE_HOME", t3_home)
            .env("T3CODE_THREAD_ID", thread_id)
            .env("ARC_SESSION_LINK", &session_link)
            .args(&args),
    ));
    let worktree = repo.home.join(".worktrees").join(format!("repo-{slug}"));
    let file = format!("{slug}.txt");
    fs::write(worktree.join(&file), format!("{slug}\n")).unwrap();
    git(&worktree, &["add", "-f", "--", &file]);
    git(&worktree, &["commit", "-m", &format!("feat: {slug}")]);
    stdout(
        repo.arc(&worktree)
            .env("T3CODE_HOME", t3_home)
            .env("T3CODE_THREAD_ID", thread_id)
            .env("ARC_SESSION_LINK", &session_link)
            .args(["snapshot", slug]),
    );
    repo.arc(&worktree)
        .args(["verify", slug, "--gate", "smoke"])
        .assert()
        .success();
    repo.arc(&worktree)
        .args(["review", slug, "--verdict", "approved"])
        .assert()
        .success();
    (change_id, worktree)
}

#[test]
fn integrate_queue_emits_confined_t3_settle_cues() {
    let repo = repo_with_gates();
    let t3_home = setup_t3_env(&repo, "env-1");

    // 1. Same thread: silent on --dry-run --json; stderr cue without echoing link otherwise.
    let (same_id, _same_wt) =
        approved_change_with_t3(&repo, &t3_home, "thr-same", "t3-same", &[], None);
    let same_link = "t3-thread://v2/env-1/thr-same";
    assert_eq!(
        json_stdout(repo.arc(&repo.root).args(["show", &same_id, "--json"]))["opened_session_link"],
        same_link
    );
    let dry_json = repo
        .arc(&repo.root)
        .env("T3CODE_HOME", &t3_home)
        .env("T3CODE_THREAD_ID", "thr-same")
        .args(["integrate", &same_id, "--dry-run", "--json"])
        .output()
        .unwrap();
    assert!(dry_json.status.success());
    let _: serde_json::Value = serde_json::from_slice(&dry_json.stdout).unwrap();
    assert!(
        !String::from_utf8_lossy(&dry_json.stderr).contains("t3 thread linked"),
        "stderr:\n{}",
        String::from_utf8_lossy(&dry_json.stderr)
    );
    let same_out = repo
        .arc(&repo.root)
        .env("T3CODE_HOME", &t3_home)
        .env("T3CODE_THREAD_ID", "thr-same")
        .args(["integrate", &same_id])
        .output()
        .unwrap();
    assert!(
        same_out.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&same_out.stderr)
    );
    let same_stdout = String::from_utf8_lossy(&same_out.stdout);
    let same_stderr = String::from_utf8_lossy(&same_out.stderr);
    assert!(!same_stdout.contains("t3 thread linked"), "{same_stdout}");
    assert!(
        same_stderr
            .contains("t3 thread linked (current thread); settle with t3_thread_organize if done"),
        "{same_stderr}"
    );
    assert!(!same_stderr.contains(same_link), "{same_stderr}");

    // 2. Different thread: stderr cue names the recorded t3-thread:// link.
    let (diff_id, _diff_wt) =
        approved_change_with_t3(&repo, &t3_home, "thr-origin", "t3-diff", &[], None);
    let diff_out = repo
        .arc(&repo.root)
        .env("T3CODE_HOME", &t3_home)
        .env("T3CODE_THREAD_ID", "thr-other")
        .args(["integrate", &diff_id])
        .output()
        .unwrap();
    assert!(
        diff_out.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&diff_out.stderr)
    );
    let diff_stdout = String::from_utf8_lossy(&diff_out.stdout);
    let diff_stderr = String::from_utf8_lossy(&diff_out.stderr);
    assert!(!diff_stdout.contains("t3 thread linked"), "{diff_stdout}");
    assert!(
        diff_stderr.contains(
            "t3 thread linked: t3-thread://v2/env-1/thr-origin; settle with t3_thread_organize if done"
        ),
        "{diff_stderr}"
    );

    // 3. Unset T3CODE_THREAD_ID: silent even when opened_session_link is recorded.
    let (silent_id, _silent_wt) =
        approved_change_with_t3(&repo, &t3_home, "thr-silent", "t3-silent", &[], None);
    assert_eq!(
        json_stdout(repo.arc(&repo.root).args(["show", &silent_id, "--json"]))
            ["opened_session_link"],
        "t3-thread://v2/env-1/thr-silent"
    );
    let silent_out = repo
        .arc(&repo.root)
        .args(["integrate", &silent_id])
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

#[test]
fn integrate_together_deduplicates_t3_settle_cues_and_respects_confinement() {
    let repo = repo_with_gates();
    let t3_home = setup_t3_env(&repo, "env-1");
    let (a_id, a_wt) =
        approved_change_with_t3(&repo, &t3_home, "thr-shared", "t3-stack-a", &[], None);
    let a_head = repo.head(&a_wt);
    let (b_id, _b_wt) = approved_change_with_t3(
        &repo,
        &t3_home,
        "thr-shared",
        "t3-stack-b",
        &[&a_id],
        Some(&a_head),
    );

    // Silent under --dry-run --json even when T3CODE_THREAD_ID is set.
    let dry_json = repo
        .arc(&repo.root)
        .env("T3CODE_HOME", &t3_home)
        .env("T3CODE_THREAD_ID", "thr-acting")
        .args([
            "integrate",
            "--together",
            &a_id,
            &b_id,
            "--dry-run",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(dry_json.status.success());
    let _: serde_json::Value = serde_json::from_slice(&dry_json.stdout).unwrap();
    assert!(
        !String::from_utf8_lossy(&dry_json.stderr).contains("t3 thread linked"),
        "stderr:\n{}",
        String::from_utf8_lossy(&dry_json.stderr)
    );

    // Single deduplicated stderr cue across two changes sharing one T3 thread.
    let out = repo
        .arc(&repo.root)
        .env("T3CODE_HOME", &t3_home)
        .env("T3CODE_THREAD_ID", "thr-acting")
        .args(["integrate", "--together", &a_id, &b_id])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out_stdout = String::from_utf8_lossy(&out.stdout);
    let out_stderr = String::from_utf8_lossy(&out.stderr);
    let expected =
        "t3 thread linked: t3-thread://v2/env-1/thr-shared; settle with t3_thread_organize if done";
    assert!(!out_stdout.contains("t3 thread linked"), "{out_stdout}");
    assert_eq!(
        out_stderr.matches(expected).count(),
        1,
        "expected exactly one deduplicated cue in stderr:\n{out_stderr}"
    );

    // Silent when T3CODE_THREAD_ID is unset.
    let repo2 = repo_with_gates();
    let t3_home2 = setup_t3_env(&repo2, "env-1");
    let (c_id, c_wt) =
        approved_change_with_t3(&repo2, &t3_home2, "thr-quiet", "t3-quiet-c", &[], None);
    let c_head = repo2.head(&c_wt);
    let (d_id, _d_wt) = approved_change_with_t3(
        &repo2,
        &t3_home2,
        "thr-quiet",
        "t3-quiet-d",
        &[&c_id],
        Some(&c_head),
    );
    assert_eq!(
        json_stdout(repo2.arc(&repo2.root).args(["show", &c_id, "--json"]))["opened_session_link"],
        "t3-thread://v2/env-1/thr-quiet"
    );
    let quiet = repo2
        .arc(&repo2.root)
        .args(["integrate", "--together", &c_id, &d_id])
        .output()
        .unwrap();
    assert!(
        quiet.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&quiet.stderr)
    );
    assert!(
        !String::from_utf8_lossy(&quiet.stdout).contains("t3 thread linked"),
        "stdout:\n{}",
        String::from_utf8_lossy(&quiet.stdout)
    );
    assert!(
        !String::from_utf8_lossy(&quiet.stderr).contains("t3 thread linked"),
        "stderr:\n{}",
        String::from_utf8_lossy(&quiet.stderr)
    );
}
