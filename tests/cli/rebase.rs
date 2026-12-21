use super::common::*;
use super::retention::{collect_garbage, has_object};

fn commit_gates(repo: &Repo) {
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/gates.toml"),
        "[gates.alpha]\ncommand = \"true\"\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/gates.toml"]);
    git(&repo.root, &["commit", "-m", "test: add gates"]);
}

fn change_id_of(output: &str) -> String {
    output
        .lines()
        .find_map(|line| line.strip_prefix("change: "))
        .expect("begin prints the change id")
        .to_string()
}

/// Open a change whose branch commits one file, and move the target so a
/// rebase has something to replay.
fn diverged(repo: &Repo, slug: &str, branch_file: &str, target_content: &str) -> (String, PathBuf) {
    let change_id = change_id_of(&stdout(repo.arc(&repo.root).args(["begin", slug])));
    let wt = repo.home.join(".worktrees").join(format!("repo-{slug}"));
    repo.commit(&wt, branch_file, "branch\n", "feat: branch work");
    stdout(repo.arc(&wt).args(["snapshot", slug]));
    repo.commit(&repo.root, "README.md", target_content, "feat: move target");
    (change_id, wt)
}

#[test]
fn clean_rebase_snapshots_the_replayed_head_and_names_the_owed_gates() {
    let repo = Repo::new();
    commit_gates(&repo);
    let (change_id, wt) = diverged(&repo, "clean-replay", "branch.txt", "target\n");
    let before = repo.head(&wt);
    let target_head = repo.head(&repo.root);

    let out = stdout(repo.arc(&wt).args(["rebase", "clean-replay"]));
    let replayed = repo.head(&wt);
    assert_ne!(replayed, before, "the branch must be replayed");
    assert!(
        out.contains(&format!(
            "rebased arc/clean-replay onto master at {replayed}"
        )),
        "{out}"
    );
    assert!(out.contains("gates owed:"), "{out}");
    assert!(
        out.contains("`alpha` at head: no evidence at head"),
        "{out}"
    );

    let status: serde_json::Value =
        serde_json::from_str(&stdout(repo.arc(&wt).args(["status", "clean-replay"]))).unwrap();
    assert_eq!(status["needs_rebase"], false, "{status}");
    assert_eq!(status["head_matches_latest_patchset"], true, "{status}");
    assert_eq!(status["latest_patchset"]["head"], replayed, "{status}");
    assert!(
        git_out(
            &wt,
            &["rev-list", "--count", &format!("{target_head}..HEAD")]
        ) == "1",
        "the replayed branch sits directly on the target"
    );
    assert!(change_id.starts_with("clean-replay"), "{change_id}");
}

#[test]
fn rebase_verify_runs_the_required_gates_at_the_replayed_head() {
    let repo = Repo::new();
    commit_gates(&repo);
    let (_, wt) = diverged(&repo, "verify-replay", "branch.txt", "target\n");

    let out = stdout(repo.arc(&wt).args(["rebase", "verify-replay", "--verify"]));
    assert!(
        out.contains("gates: every required gate is green at head"),
        "{out}"
    );
    let status: serde_json::Value =
        serde_json::from_str(&stdout(repo.arc(&wt).args(["status", "verify-replay"]))).unwrap();
    assert_eq!(status["gates"][0]["name"], "alpha", "{status}");
    assert_eq!(status["gates"][0]["green_at_head"], true, "{status}");
}

#[test]
fn a_conflicting_rebase_stops_in_progress_and_names_the_conflicting_files() {
    let repo = Repo::new();
    let change_id = change_id_of(&stdout(
        repo.arc(&repo.root).args(["begin", "conflict-replay"]),
    ));
    let wt = repo.home.join(".worktrees").join("repo-conflict-replay");
    repo.commit(&wt, "README.md", "branch head\n", "feat: change readme");
    stdout(repo.arc(&wt).args(["snapshot", "conflict-replay"]));
    repo.commit(
        &repo.root,
        "README.md",
        "target head\n",
        "feat: move target",
    );
    let before = repo.head(&wt);

    let assertion = repo
        .arc(&wt)
        .args(["rebase", "conflict-replay"])
        .assert()
        .code(11);
    let out = String::from_utf8_lossy(&assertion.get_output().stdout).into_owned();
    assert!(out.contains("stopped on a conflict"), "{out}");
    assert!(out.contains("  - README.md"), "{out}");
    assert!(out.contains("rebase --continue"), "{out}");
    assert!(out.contains(&format!("arc snapshot {change_id}")), "{out}");

    // The partial resolution is the operator's work: arc must leave it standing.
    assert_eq!(
        git_out(&wt, &["diff", "--name-only", "--diff-filter=U"]),
        "README.md",
        "the conflict is still unresolved in the index"
    );

    // A second invocation names the state rather than restarting the replay.
    let second = repo
        .arc(&wt)
        .args(["rebase", "conflict-replay"])
        .assert()
        .code(11);
    let err = String::from_utf8_lossy(&second.get_output().stderr).into_owned();
    assert!(err.contains("already mid-rebase"), "{err}");

    // No patchset was recorded for a head nobody produced.
    let status: serde_json::Value = serde_json::from_str(&stdout(
        repo.arc(&repo.root).args(["status", "conflict-replay"]),
    ))
    .unwrap();
    assert_eq!(status["latest_patchset"]["head"], before, "{status}");

    // The printed recovery finishes the replay and clears the blocker.
    fs::write(wt.join("README.md"), "resolved\n").unwrap();
    git(&wt, &["add", "README.md"]);
    git(&wt, &["rebase", "--continue"]);
    repo.arc(&wt)
        .args(["snapshot", "conflict-replay"])
        .assert()
        .success();
    let cleared: serde_json::Value =
        serde_json::from_str(&stdout(repo.arc(&wt).args(["status", "conflict-replay"]))).unwrap();
    assert_eq!(cleared["needs_rebase"], false, "{cleared}");
    assert_eq!(
        cleared["latest_patchset"]["head"],
        repo.head(&wt),
        "{cleared}"
    );
}

/// Naming the gates a replayed head owes is advice about a rebase that already
/// stands. A target policy that does not parse leaves that advice unknown,
/// not the rebase failed: the replayed head stays recorded, the command says
/// so, and it succeeds.
#[test]
fn an_unreadable_target_policy_warns_after_rebase_records() {
    let repo = Repo::new();
    let (change_id, wt) = diverged(&repo, "advisory-replay", "branch.txt", "target\n");
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    repo.commit(
        &repo.root,
        ".arc/policy.toml",
        "[policy\n",
        "test: break the target policy",
    );

    let out = repo
        .arc(&wt)
        .args(["rebase", "advisory-replay"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stdout}\n{stderr}");
    let replayed = repo.head(&wt);
    assert!(stdout.contains("patchset: ps-02"), "{stdout}");
    assert!(stderr.contains("warning: "), "{stderr}");
    assert!(stderr.contains(".arc/policy.toml"), "{stderr}");
    let recorded = fs::read_dir(event_dir(&repo, &change_id))
        .unwrap()
        .map(|entry| fs::read_to_string(entry.unwrap().path()).unwrap())
        .filter(|event| event.contains("\"patchset-added\""))
        .any(|event| event.contains(&replayed));
    assert!(recorded, "the replayed head {replayed} is not recorded");
}

#[test]
fn a_dirty_worktree_is_refused_by_name() {
    let repo = Repo::new();
    let (_, wt) = diverged(&repo, "dirty-replay", "branch.txt", "target\n");
    fs::write(wt.join("branch.txt"), "uncommitted\n").unwrap();
    let before = repo.head(&wt);

    let assertion = repo
        .arc(&wt)
        .args(["rebase", "dirty-replay"])
        .assert()
        .code(11);
    let err = String::from_utf8_lossy(&assertion.get_output().stderr).into_owned();
    assert!(err.contains("uncommitted changes"), "{err}");
    // Every worktree shares the stash, so the advice keeps the dirty work
    // out of it.
    assert!(!err.contains("stash"), "{err}");
    assert_eq!(repo.head(&wt), before, "nothing may be replayed");
}

#[test]
fn a_branch_already_on_its_target_is_a_no_op() {
    let repo = Repo::new();
    let change_id = change_id_of(&stdout(
        repo.arc(&repo.root).args(["begin", "already-there"]),
    ));
    let wt = repo.home.join(".worktrees").join("repo-already-there");
    repo.commit(&wt, "branch.txt", "branch\n", "feat: branch work");
    stdout(repo.arc(&wt).args(["snapshot", "already-there"]));
    let head = repo.head(&wt);

    let out = stdout(repo.arc(&wt).args(["rebase", "already-there"]));
    assert!(out.contains("nothing to replay"), "{out}");
    assert!(!out.contains("gates owed"), "{out}");
    assert_eq!(repo.head(&wt), head, "a no-op replays nothing");

    let events = stdout(repo.arc(&wt).args(["events", "--change", &change_id]));
    assert_eq!(
        events.matches("patchset-added").count(),
        1,
        "a no-op records no second patchset: {events}"
    );
}

#[test]
fn the_needs_rebase_blocker_names_the_command_that_clears_it() {
    let repo = Repo::new();
    let change_id = change_id_of(&stdout(
        repo.arc(&repo.root).args(["begin", "blocked-replay"]),
    ));
    let wt = repo.home.join(".worktrees").join("repo-blocked-replay");
    repo.commit(&wt, "README.md", "branch head\n", "feat: change readme");
    stdout(repo.arc(&wt).args(["snapshot", "blocked-replay"]));
    repo.commit(
        &repo.root,
        "README.md",
        "target head\n",
        "feat: move target",
    );

    let assertion = repo
        .arc(&wt)
        .args(["check", "blocked-replay"])
        .assert()
        .code(11);
    let out = String::from_utf8_lossy(&assertion.get_output().stdout).into_owned();
    assert!(out.contains(&format!("arc rebase {change_id}")), "{out}");
}

#[test]
fn rebase_verify_from_another_checkout_gates_the_changes_worktree() {
    let repo = Repo::new();
    commit_gates(&repo);
    let (_, wt) = diverged(&repo, "anchor-replay", "branch.txt", "target\n");

    let out = stdout(
        repo.arc(&repo.root)
            .args(["rebase", "anchor-replay", "--verify"]),
    );
    assert!(
        out.contains(&format!("running in {}", wt.display())),
        "the gate run names the checkout it happened in: {out}"
    );
    assert!(
        out.contains("gates: every required gate is green at head"),
        "{out}"
    );

    let status: serde_json::Value = serde_json::from_str(&stdout(
        repo.arc(&repo.root).args(["status", "anchor-replay"]),
    ))
    .unwrap();
    assert_eq!(status["gates"][0]["green_at_head"], true, "{status}");
    assert_eq!(
        status["latest_patchset"]["head"],
        repo.head(&wt),
        "{status}"
    );
}

fn retained(repo: &Repo) -> Vec<String> {
    git_out(
        &repo.root,
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            "refs/arc/retained/",
        ],
    )
    .lines()
    .filter(|line| !line.is_empty())
    .map(str::to_string)
    .collect()
}

fn recorded_event(output: &str) -> String {
    output
        .lines()
        .find_map(|line| line.strip_prefix("event: "))
        .unwrap_or_else(|| panic!("{output}"))
        .to_string()
}

/// Whether the last replay went through `git rebase`, which leaves
/// `ORIG_HEAD` behind, rather than `git replay`, which does not.
fn rebased_by_git_rebase(wt: &Path) -> bool {
    let orig_head = git_out(
        wt,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "ORIG_HEAD",
        ],
    );
    Path::new(&orig_head).exists()
}

/// Claim: a rebase through `git replay` holds a checkpoint revision it
/// replaces under the checkpoint's retention ref, and holds nothing a keep
/// pin already reaches. Rejects: a checkpoint on a commit above the recorded
/// head, which no pin reaches once the branch moves, left to garbage
/// collection.
#[test]
fn a_replayed_rebase_retains_a_checkpoint_revision_above_the_recorded_head() {
    let repo = Repo::new();
    let (_, wt) = diverged(&repo, "held-replay", "branch.txt", "target\n");
    let recorded_head = repo.head(&wt);
    repo.commit(&wt, "above.txt", "above\n", "feat: above the recorded head");
    let tested = repo.head(&wt);
    let event = recorded_event(&stdout(repo.arc(&repo.root).args([
        "checkpoint",
        "record",
        "rc",
        "--rev",
        &tested,
    ])));

    stdout(repo.arc(&wt).args(["rebase", "held-replay"]));
    assert!(!rebased_by_git_rebase(&wt), "the replay fell back");
    assert_ne!(repo.head(&wt), tested);
    collect_garbage(&repo.root);

    assert!(
        has_object(&repo.root, &tested),
        "garbage collection took it"
    );
    assert!(has_object(&repo.root, &recorded_head));
    assert_eq!(
        retained(&repo),
        [format!(
            "refs/arc/retained/repository/{event}/{tested} {tested}"
        )]
    );
}

/// Claim: a rebase that falls back to `git rebase` holds a verdict revision
/// it replaces under the verdict's retention ref. Rejects: retention only on
/// the `git replay` path, which leaves the fallback's replaced commits to
/// garbage collection.
#[test]
fn a_fallback_rebase_retains_a_verdict_revision_above_the_recorded_head() {
    let repo = Repo::new();
    let (change_id, wt) = diverged(&repo, "held-fallback", "branch.txt", "target\n");
    repo.commit(&wt, "above.txt", "above\n", "feat: above the recorded head");
    let read = repo.head(&wt);
    let event = recorded_event(&stdout(repo.arc(&wt).args([
        "rounds",
        "external",
        "verdict",
        "held-fallback",
        "--verdict",
        "approved",
        "--decided-by",
        "Upstream Maintainer",
        "--reference",
        "https://example.invalid/pull/7",
        "--revision",
        &read,
    ])));

    stdout(
        repo.arc(&wt)
            .args(["rebase", "held-fallback"])
            .env("PATH", path_without_git_replay(&repo)),
    );
    assert!(rebased_by_git_rebase(&wt), "the replay did not fall back");
    git(&wt, &["update-ref", "-d", "ORIG_HEAD"]);
    collect_garbage(&repo.root);

    assert!(has_object(&repo.root, &read), "garbage collection took it");
    assert_eq!(
        retained(&repo),
        [format!(
            "refs/arc/retained/{change_id}/{event}/{read} {read}"
        )]
    );
}

/// Claim: a rebase that stops on a conflict has already held the cited
/// commits it is replacing, since nothing of arc runs when it is finished by
/// hand. Rejects: holding them only after a replay that completes.
#[test]
fn a_rebase_stopped_on_a_conflict_already_holds_what_it_replaces() {
    let repo = Repo::new();
    let (_, wt) = diverged(&repo, "held-stop", "branch.txt", "target\n");
    repo.commit(
        &wt,
        "README.md",
        "branch\n",
        "feat: conflicts with the target",
    );
    let tested = repo.head(&wt);
    let event = recorded_event(&stdout(repo.arc(&repo.root).args([
        "checkpoint",
        "record",
        "rc",
        "--rev",
        &tested,
    ])));

    repo.arc(&wt)
        .args(["rebase", "held-stop"])
        .assert()
        .failure();
    assert!(git_out(&wt, &["status"]).contains("rebase in progress"));
    assert_eq!(
        retained(&repo),
        [format!(
            "refs/arc/retained/repository/{event}/{tested} {tested}"
        )]
    );
}

/// A source whose change was rebased past a checkpoint on a commit above its
/// recorded head, exported: the bundle, the checkpoint event and the commit.
fn rebased_past_a_checkpoint(source: &Repo) -> (PathBuf, String, String) {
    let (_, wt) = diverged(source, "carried", "branch.txt", "target\n");
    source.commit(&wt, "above.txt", "above\n", "feat: above the recorded head");
    let tested = source.head(&wt);
    let event = recorded_event(&stdout(source.arc(&source.root).args([
        "checkpoint",
        "record",
        "rc",
        "--rev",
        &tested,
    ])));
    stdout(source.arc(&wt).args(["rebase", "carried"]));
    let bundle = source.home.join("bundle.json");
    stdout(source.arc(&wt).args([
        "replica",
        "bundle",
        "export",
        "carried",
        "--output",
        bundle.to_str().unwrap(),
    ]));
    (bundle, event, tested)
}

/// Deliver the source's objects and leave no ref behind them, so only what
/// the import creates holds the delivered commits.
fn deliver_without_refs(source: &Repo, receiver: &Repo) {
    deliver_git_objects(source, receiver);
    for name in git_out(
        &receiver.root,
        &["for-each-ref", "--format=%(refname)", "refs/delivered/"],
    )
    .lines()
    {
        git(&receiver.root, &["update-ref", "-d", name]);
    }
}

/// Claim: an import holds every commit its events cite that arrived and no
/// ref reaches on the receiver, and only those, so a cited commit a rebase
/// held at the source survives garbage collection there and `arc doctor` is
/// quiet about it; a dry run creates nothing. Rejects: a rebase's
/// retention, which no event names, leaving the commit held by nothing once
/// it is delivered, and a ref for a cited commit a pin already reaches.
#[test]
fn an_import_holds_a_cited_commit_a_rebase_held_at_its_source() {
    let source = Repo::new();
    let (bundle, event, tested) = rebased_past_a_checkpoint(&source);
    let receiver = Repo::new();
    deliver_without_refs(&source, &receiver);
    stdout(receiver.arc(&receiver.root).args([
        "replica",
        "bundle",
        "import",
        bundle.to_str().unwrap(),
        "--dry-run",
    ]));
    assert!(retained(&receiver).is_empty(), "a dry run created a ref");

    stdout(receiver.arc(&receiver.root).args([
        "replica",
        "bundle",
        "import",
        bundle.to_str().unwrap(),
    ]));
    collect_garbage(&receiver.root);

    assert!(
        has_object(&receiver.root, &tested),
        "garbage collection took it"
    );
    assert_eq!(
        retained(&receiver),
        [format!(
            "refs/arc/retained/repository/{event}/{tested} {tested}"
        )],
        "only the cited commit no pin reaches is held"
    );
    let report = json_stdout_any_status(receiver.arc(&receiver.root).args(["doctor", "--json"]));
    let unretained: Vec<_> = report["advice"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|finding| finding["code"] == "unretained-commit")
        .collect();
    assert!(unretained.is_empty(), "{unretained:?}");
}

/// Claim: an import holds only commits the bundle lists as delivered. A
/// cited commit that is here, but that the bundle's object list leaves out,
/// gets no ref. Rejects: holding whatever the receiver happens to have.
#[test]
fn an_import_holds_no_commit_its_bundle_did_not_deliver() {
    let source = Repo::new();
    let (bundle, _, tested) = rebased_past_a_checkpoint(&source);
    let mut value: serde_json::Value = serde_json::from_slice(&fs::read(&bundle).unwrap()).unwrap();
    value["objects"]
        .as_array_mut()
        .unwrap()
        .retain(|object| object["oid"] != tested.as_str());
    fs::write(&bundle, json_file_bytes(&value)).unwrap();

    let receiver = Repo::new();
    deliver_without_refs(&source, &receiver);
    stdout(receiver.arc(&receiver.root).args([
        "replica",
        "bundle",
        "import",
        bundle.to_str().unwrap(),
    ]));
    assert!(has_object(&receiver.root, &tested));
    assert!(retained(&receiver).is_empty(), "{:?}", retained(&receiver));
}

/// Open a parent change with one commit and a child change stacked on top of
/// it (targeting `master`, blocked by the parent).
fn stacked_pair(
    repo: &Repo,
    parent_slug: &str,
    child_slug: &str,
) -> (String, PathBuf, String, PathBuf, String) {
    let parent_id = change_id_of(&stdout(repo.arc(&repo.root).args(["begin", parent_slug])));
    let parent_wt = repo
        .home
        .join(".worktrees")
        .join(format!("repo-{parent_slug}"));
    repo.commit(&parent_wt, "parent.txt", "parent v1\n", "feat: parent v1");
    stdout(repo.arc(&parent_wt).args(["snapshot", parent_slug]));
    let p1 = repo.head(&parent_wt);

    let child_id = change_id_of(&stdout(repo.arc(&repo.root).args([
        "begin",
        child_slug,
        "--base",
        &p1,
        "--target",
        "master",
        "--blocked-by",
        &parent_id,
    ])));
    let child_wt = repo
        .home
        .join(".worktrees")
        .join(format!("repo-{child_slug}"));
    (parent_id, parent_wt, child_id, child_wt, p1)
}

fn rewrite_event_count(repo: &Repo) -> usize {
    let dir = repo.root.join(".git/arc/repository/events");
    if !dir.exists() {
        return 0;
    }
    fs::read_dir(&dir)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| {
            fs::read_to_string(entry.path())
                .map(|text| text.contains("\"history-rewritten\""))
                .unwrap_or(false)
        })
        .count()
}

fn patchset_event_count(repo: &Repo, change_id: &str) -> usize {
    fs::read_dir(event_dir(repo, change_id))
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| {
            fs::read_to_string(entry.path())
                .map(|text| text.contains("\"patchset-added\""))
                .unwrap_or(false)
        })
        .count()
}

#[test]
fn stacked_rebase_replays_multi_commit_child_onto_moved_unintegrated_parent() {
    let repo = Repo::new();
    commit_gates(&repo);
    let (parent_id, parent_wt, child_id, child_wt, p1) = stacked_pair(&repo, "parent-a", "child-a");

    // Two commits on the child branch authored by alice, plus a role assertion
    // and an approval on ps-01 (which must NOT auto-carry onto a new parent).
    repo.commit(&child_wt, "c1.txt", "child 1\n", "feat: child commit 1");
    let o1 = repo.head(&child_wt);
    repo.commit(&child_wt, "c2.txt", "child 2\n", "feat: child commit 2");
    let o2 = repo.head(&child_wt);
    stdout(
        repo.arc(&child_wt)
            .args(["--actor", "alice", "snapshot", "child-a"]),
    );
    stdout(
        repo.arc(&child_wt)
            .args(["roles", "child-a", "--planned-by=planner:model#high"]),
    );
    stdout(repo.arc(&child_wt).args(["verify", "child-a", "--all"]));
    stdout(repo.arc(&child_wt).args([
        "--actor",
        "reviewer",
        "review",
        "child-a",
        "--verdict",
        "approved",
    ]));
    // Cite an intermediate commit with a checkpoint to prove retention survives gc.
    let checkpoint_event = recorded_event(&stdout(repo.arc(&repo.root).args([
        "checkpoint",
        "record",
        "pre-stack-rebase",
        "--rev",
        &o1,
    ])));

    // Amend the parent so p1 is NO LONGER an ancestor of p2 (non-FF parent move).
    fs::write(parent_wt.join("parent.txt"), "parent v2 amended\n").unwrap();
    git(&parent_wt, &["add", "parent.txt"]);
    git(&parent_wt, &["commit", "--amend", "-m", "feat: parent v2"]);
    let p2 = repo.head(&parent_wt);
    assert_ne!(p1, p2);
    stdout(repo.arc(&parent_wt).args(["snapshot", "parent-a"]));

    // Lead bob replays child onto moved, unintegrated parent in one command.
    let out = stdout(repo.arc(&child_wt).args([
        "--actor", "bob", "rebase", "child-a", "--parent", "parent-a",
    ]));
    let n2 = repo.head(&child_wt);
    let n1 = git_out(&child_wt, &["rev-parse", "HEAD~1"]);
    assert_ne!(n2, o2);
    assert_ne!(n1, o1);
    assert!(
        out.contains(&format!("rebased arc/child-a onto parent {parent_id}")),
        "{out}"
    );
    assert!(
        out.contains("history rewrite recorded: 2 revisions"),
        "{out}"
    );
    assert_eq!(
        git_out(&child_wt, &["rev-list", "--count", &format!("{p2}..HEAD")]),
        "2",
        "only child's own 2 commits are replayed; old parent commit p1 must not be collapsed in"
    );
    assert_eq!(git_out(&child_wt, &["rev-parse", "HEAD~2"]), p2);

    // Verify exact old -> new commit map via `arc history resolve`.
    assert_eq!(
        stdout(repo.arc(&repo.root).args(["history", "resolve", &o1])).trim(),
        format!("{o1} → {n1}")
    );
    assert_eq!(
        stdout(repo.arc(&repo.root).args(["history", "resolve", &o2])).trim(),
        format!("{o2} → {n2}")
    );

    // Verify patchset base == p2, target == master, inherited author preserved,
    // approval NOT auto-granted, and contribution roles retained.
    let status = json_stdout(repo.arc(&child_wt).args(["status", "child-a", "--json"]));
    assert_eq!(status["target_branch"], "master", "{status}");
    assert_eq!(status["latest_patchset"]["id"], "ps-02", "{status}");
    assert_eq!(status["latest_patchset"]["base"], p2, "{status}");
    assert_eq!(status["latest_patchset"]["head"], n2, "{status}");
    assert_eq!(status["head_matches_latest_patchset"], true, "{status}");
    assert_eq!(
        status["latest_patchset"]["on_behalf_of"], "alice",
        "clean mechanical replay keeps alice as effective author rather than replaying lead bob: {status}"
    );
    assert_eq!(
        status["has_valid_approval"], false,
        "approval on old parent must NOT auto-carry onto moved parent: {status}"
    );
    assert_eq!(
        status["verdict"]["valid_for_current_head"], false,
        "{status}"
    );

    let show = json_stdout(repo.arc(&child_wt).args(["show", "child-a", "--json"]));
    assert_eq!(
        show["contribution_roles"]["Planned-by"][0], "planner:model#high",
        "{show}"
    );

    // Verify rebase_started_at is recorded on ps-02.
    let ps2_has_rebase_started = fs::read_dir(event_dir(&repo, &child_id))
        .unwrap()
        .map(|entry| fs::read_to_string(entry.unwrap().path()).unwrap())
        .any(|event| {
            event.contains("\"patchset-added\"")
                && event.contains("\"ps-02\"")
                && event.contains("\"rebase_started_at\"")
        });
    assert!(ps2_has_rebase_started, "ps-02 must carry rebase_started_at");

    // Verify retention pins keep replaced commits alive across git gc and doctor is clean.
    collect_garbage(&repo.root);
    assert!(
        has_object(&repo.root, &o1),
        "gc collected replaced commit o1"
    );
    assert!(
        has_object(&repo.root, &o2),
        "gc collected replaced commit o2"
    );
    assert!(
        retained(&repo)
            .iter()
            .any(|line| line.contains(&format!("{checkpoint_event}/{o1}"))),
        "checkpoint commit o1 must be retained: {:?}",
        retained(&repo)
    );
    let doctor = json_stdout_any_status(repo.arc(&repo.root).args(["doctor", "--json"]));
    let unretained: Vec<_> = doctor["advice"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|finding| finding["code"] == "unretained-commit")
        .collect();
    assert!(unretained.is_empty(), "{unretained:?}");

    // Verify role_carry still works cleanly after approving the rebased patchset.
    stdout(repo.arc(&child_wt).args(["verify", "child-a", "--all"]));
    stdout(repo.arc(&child_wt).args([
        "--actor",
        "reviewer",
        "review",
        "child-a",
        "--verdict",
        "approved",
    ]));
    stdout(repo.arc(&child_wt).args([
        "history",
        "rewrite",
        "trailers",
        "--no-sign",
        "--append",
        "Reviewed-by: Reviewer <reviewer@example.invalid>",
        "--from",
        &n1,
    ]));
    let after_role = json_stdout(repo.arc(&child_wt).args(["status", "child-a", "--json"]));
    assert_eq!(
        after_role["verdict"]["valid_for_current_head"], true,
        "role-addition rewrite after stacked rebase approval must keep approval: {after_role}"
    );
}

#[test]
fn stacked_rebase_single_commit_and_fallback_path_retains_mapping_and_base() {
    let repo = Repo::new();
    let (_, parent_wt, _, child_wt, _p1) = stacked_pair(&repo, "parent-fb", "child-fb");

    repo.commit(&child_wt, "only.txt", "child only\n", "feat: single child");
    let o1 = repo.head(&child_wt);
    stdout(
        repo.arc(&child_wt)
            .args(["--actor", "alice", "snapshot", "child-fb"]),
    );

    // Move parent forward cleanly.
    repo.commit(&parent_wt, "parent2.txt", "parent v2\n", "feat: parent v2");
    let p2 = repo.head(&parent_wt);
    stdout(repo.arc(&parent_wt).args(["snapshot", "parent-fb"]));

    // Force git rebase --onto fallback by removing git replay from PATH.
    let out = stdout(
        repo.arc(&child_wt)
            .args([
                "--actor",
                "bob",
                "rebase",
                "child-fb",
                "--parent",
                "parent-fb",
            ])
            .env("PATH", path_without_git_replay(&repo)),
    );
    assert!(
        rebased_by_git_rebase(&child_wt),
        "did not use fallback path"
    );
    assert!(
        out.contains("history rewrite recorded: 1 revisions"),
        "{out}"
    );

    let n1 = repo.head(&child_wt);
    assert_ne!(n1, o1);
    assert_eq!(git_out(&child_wt, &["rev-parse", "HEAD~1"]), p2);
    assert_eq!(
        stdout(repo.arc(&repo.root).args(["history", "resolve", &o1])).trim(),
        format!("{o1} → {n1}")
    );
    let status = json_stdout(repo.arc(&child_wt).args(["status", "child-fb", "--json"]));
    assert_eq!(status["latest_patchset"]["base"], p2, "{status}");
    assert_eq!(status["latest_patchset"]["head"], n1, "{status}");
    assert_eq!(status["target_branch"], "master", "{status}");
    assert_eq!(
        status["latest_patchset"]["on_behalf_of"], "alice",
        "{status}"
    );
}

#[test]
fn stacked_rebase_three_level_stack_resolves_raw_base_after_parent_rewrite() {
    let repo = Repo::new();
    let gp_id = change_id_of(&stdout(repo.arc(&repo.root).args(["begin", "gp"])));
    let gp_wt = repo.home.join(".worktrees/repo-gp");
    repo.commit(&gp_wt, "gp.txt", "gp v1\n", "feat: gp v1");
    stdout(repo.arc(&gp_wt).args(["snapshot", "gp"]));
    let g1 = repo.head(&gp_wt);

    let p_id = change_id_of(&stdout(repo.arc(&repo.root).args([
        "begin",
        "mid",
        "--base",
        &g1,
        "--blocked-by",
        &gp_id,
    ])));
    let p_wt = repo.home.join(".worktrees/repo-mid");
    repo.commit(&p_wt, "mid.txt", "mid v1\n", "feat: mid v1");
    stdout(repo.arc(&p_wt).args(["snapshot", "mid"]));
    let p1 = repo.head(&p_wt);

    let _c_id = change_id_of(&stdout(repo.arc(&repo.root).args([
        "begin",
        "leaf",
        "--base",
        &p1,
        "--blocked-by",
        &p_id,
    ])));
    let c_wt = repo.home.join(".worktrees/repo-leaf");
    repo.commit(&c_wt, "leaf.txt", "leaf v1\n", "feat: leaf v1");
    stdout(repo.arc(&c_wt).args(["snapshot", "leaf"]));
    let c1 = repo.head(&c_wt);

    // Move gp, rebase mid onto gp (which records HistoryRewritten p1 -> p2),
    // then rebase leaf onto mid.
    repo.commit(&gp_wt, "gp2.txt", "gp v2\n", "feat: gp v2");
    stdout(repo.arc(&gp_wt).args(["snapshot", "gp"]));
    stdout(repo.arc(&p_wt).args(["rebase", "mid", "--parent", "gp"]));
    let p2 = repo.head(&p_wt);
    assert_ne!(p2, p1);

    stdout(repo.arc(&c_wt).args(["rebase", "leaf", "--parent", "mid"]));
    let c2 = repo.head(&c_wt);
    assert_ne!(c2, c1);
    assert_eq!(git_out(&c_wt, &["rev-parse", "HEAD~1"]), p2);
    assert_eq!(
        git_out(&c_wt, &["rev-list", "--count", &format!("{p2}..HEAD")]),
        "1"
    );
    assert_eq!(
        stdout(repo.arc(&repo.root).args(["history", "resolve", &c1])).trim(),
        format!("{c1} → {c2}")
    );
}

#[test]
fn stacked_rebase_refuses_intervening_parent_movement_before_mutation() {
    let repo = Repo::new();
    let (_, parent_wt, child_id, child_wt, _p1) = stacked_pair(&repo, "parent-race", "child-race");
    repo.commit(&child_wt, "child.txt", "child\n", "feat: child work");
    stdout(repo.arc(&child_wt).args(["snapshot", "child-race"]));
    let child_before = repo.head(&child_wt);

    // Move parent once so a rebase is needed.
    repo.commit(&parent_wt, "parent2.txt", "p2\n", "feat: parent v2");
    stdout(repo.arc(&parent_wt).args(["snapshot", "parent-race"]));

    let ready = repo.home.join("rebase-pause-ready");
    let release = repo.home.join("rebase-pause-release");
    let child_proc = repo.spawn_arc_piped_with_env(
        &child_wt,
        &["rebase", "child-race", "--parent", "parent-race"],
        &[
            ("ARC_REBASE_PAUSE_READY", ready.as_path()),
            ("ARC_REBASE_PAUSE", release.as_path()),
        ],
    );

    // Wait deterministically for initial pin to complete before mutating parent.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while !ready.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "rebase process never reached pause point"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    // Move parent again before locks are acquired.
    repo.commit(&parent_wt, "parent3.txt", "p3\n", "feat: parent v3");
    fs::write(&release, "go\n").unwrap();

    let output = child_proc.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "expected refusal on intervening parent movement; stdout={}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        stderr.contains("moved from") && stderr.contains("nothing was replayed"),
        "{stderr}"
    );
    assert_eq!(
        repo.head(&child_wt),
        child_before,
        "child branch must not move on intervening parent movement"
    );
    assert_eq!(patchset_event_count(&repo, &child_id), 1);
    assert_eq!(rewrite_event_count(&repo), 0);
}

#[test]
fn stacked_rebase_conflict_continue_and_abort_preserve_honest_state() {
    let repo = Repo::new();
    let (parent_id, parent_wt, child_id, child_wt, _p1) =
        stacked_pair(&repo, "parent-conf", "child-conf");

    // Multi-commit child: commit 1 clean, commit 2 conflicts with moved parent.
    repo.commit(&child_wt, "clean.txt", "clean\n", "feat: clean commit 1");
    let o1 = repo.head(&child_wt);
    repo.commit(
        &child_wt,
        "parent.txt",
        "child conflict version\n",
        "feat: conflicting commit 2",
    );
    let o2 = repo.head(&child_wt);
    stdout(repo.arc(&child_wt).args(["snapshot", "child-conf"]));

    // Move parent touching parent.txt so commit 2 conflicts.
    repo.commit(
        &parent_wt,
        "parent.txt",
        "parent moved version\n",
        "feat: parent move conflict",
    );
    let p2 = repo.head(&parent_wt);
    stdout(repo.arc(&parent_wt).args(["snapshot", "parent-conf"]));

    // 1. Trigger conflict -> exit 11, leaves conflict + persisted state, no events.
    let stopped = repo
        .arc(&child_wt)
        .args(["rebase", "child-conf", "--parent", "parent-conf"])
        .assert()
        .code(11);
    let stop_out = String::from_utf8_lossy(&stopped.get_output().stdout).into_owned();
    assert!(stop_out.contains("stopped on a conflict"), "{stop_out}");
    assert!(stop_out.contains("  - parent.txt"), "{stop_out}");
    assert!(
        stop_out.contains(&format!("arc rebase {child_id} --continue")),
        "{stop_out}"
    );
    assert!(
        stop_out.contains(&format!("arc rebase {child_id} --abort")),
        "{stop_out}"
    );
    assert_eq!(patchset_event_count(&repo, &child_id), 1);
    assert_eq!(rewrite_event_count(&repo), 0);

    // 2. Starting another rebase while stopped refuses naming --continue/--abort.
    let dup = repo
        .arc(&child_wt)
        .args(["rebase", "child-conf"])
        .assert()
        .code(11);
    let dup_err = String::from_utf8_lossy(&dup.get_output().stderr).into_owned();
    assert!(
        dup_err.contains("--continue") && dup_err.contains("--abort"),
        "{dup_err}"
    );

    // 3. --continue while conflict is still unresolved refuses cleanly (exit 11).
    let unresolved = repo
        .arc(&child_wt)
        .args(["rebase", "child-conf", "--continue"])
        .assert()
        .code(11);
    let unresolved_out = String::from_utf8_lossy(&unresolved.get_output().stdout).into_owned();
    assert!(
        unresolved_out.contains("unresolved conflicts"),
        "{unresolved_out}"
    );

    // 4. --abort restores pre-rebase branch head and clears state with zero events.
    let abort_out = stdout(
        repo.arc(&child_wt)
            .args(["rebase", "child-conf", "--abort"]),
    );
    assert!(
        abort_out.contains(&format!("aborted stacked rebase of {child_id}")),
        "{abort_out}"
    );
    assert_eq!(
        repo.head(&child_wt),
        o2,
        "abort must restore exact pre-rebase head"
    );
    assert_eq!(
        git_out(&child_wt, &["rev-parse", "--abbrev-ref", "HEAD"]),
        "arc/child-conf"
    );
    assert_eq!(patchset_event_count(&repo, &child_id), 1);
    assert_eq!(rewrite_event_count(&repo), 0);

    // 5. Re-run to conflict, verify parent-moved-during-conflict refusal on --continue,
    //    then restore parent and complete with --continue!
    repo.arc(&child_wt)
        .args(["rebase", "child-conf", "--parent", "parent-conf"])
        .assert()
        .code(11);
    fs::write(child_wt.join("parent.txt"), "resolved both\n").unwrap();
    git(&child_wt, &["add", "parent.txt"]);

    // Temporarily advance parent while rebase is paused -> --continue MUST refuse!
    repo.commit(
        &parent_wt,
        "extra.txt",
        "extra\n",
        "feat: parent moved mid-conflict",
    );
    let moved_err = repo
        .arc(&child_wt)
        .args(["rebase", "child-conf", "--continue"])
        .assert()
        .failure();
    let moved_stderr = String::from_utf8_lossy(&moved_err.get_output().stderr).into_owned();
    assert!(
        moved_stderr.contains("moved from pinned revision") && moved_stderr.contains("--abort"),
        "{moved_stderr}"
    );
    // Reset parent back to pinned p2 so --continue can verify and complete honestly.
    git(&parent_wt, &["reset", "--hard", &p2]);

    let cont_out = stdout(
        repo.arc(&child_wt)
            .args(["rebase", "child-conf", "--continue"]),
    );
    assert!(
        cont_out.contains(&format!("rebased arc/child-conf onto parent {parent_id}")),
        "{cont_out}"
    );
    assert!(
        cont_out.contains("history rewrite recorded: 2 revisions"),
        "{cont_out}"
    );

    let n2 = repo.head(&child_wt);
    let n1 = git_out(&child_wt, &["rev-parse", "HEAD~1"]);
    assert_eq!(git_out(&child_wt, &["rev-parse", "HEAD~2"]), p2);
    assert_eq!(
        stdout(repo.arc(&repo.root).args(["history", "resolve", &o1])).trim(),
        format!("{o1} → {n1}")
    );
    assert_eq!(
        stdout(repo.arc(&repo.root).args(["history", "resolve", &o2])).trim(),
        format!("{o2} → {n2}")
    );
    let status = json_stdout(repo.arc(&child_wt).args(["status", "child-conf", "--json"]));
    assert_eq!(status["latest_patchset"]["base"], p2, "{status}");
    assert_eq!(status["latest_patchset"]["head"], n2, "{status}");
    assert_eq!(status["target_branch"], "master", "{status}");

    // Persisted state is cleared, so a stray --continue now refuses.
    repo.arc(&child_wt)
        .args(["rebase", "child-conf", "--continue"])
        .assert()
        .failure();
}

#[test]
fn stacked_rebase_refuses_invalid_parents_worktree_and_claims_before_mutation() {
    let repo = Repo::new();
    let (parent_id, parent_wt, child_id, child_wt, p1) =
        stacked_pair(&repo, "parent-guard", "child-guard");
    repo.commit(&child_wt, "c.txt", "child\n", "feat: child commit");
    stdout(
        repo.arc(&child_wt)
            .args(["--actor", "alice", "snapshot", "child-guard"]),
    );
    let child_before = repo.head(&child_wt);

    // Move parent so a valid rebase would have moved the branch.
    repo.commit(&parent_wt, "p2.txt", "p2\n", "feat: parent v2");
    let p2 = repo.head(&parent_wt);
    stdout(repo.arc(&parent_wt).args(["snapshot", "parent-guard"]));

    // 1. Missing parent.
    let err = repo
        .arc(&child_wt)
        .args(["rebase", "child-guard", "--parent", "does-not-exist"])
        .assert()
        .failure();
    assert!(
        String::from_utf8_lossy(&err.get_output().stderr).contains("no change matches"),
        "{}",
        String::from_utf8_lossy(&err.get_output().stderr)
    );
    assert_eq!(repo.head(&child_wt), child_before);

    // 2. Self-parent.
    let err = repo
        .arc(&child_wt)
        .args(["rebase", "child-guard", "--parent", "child-guard"])
        .assert()
        .failure();
    assert!(
        String::from_utf8_lossy(&err.get_output().stderr).contains("onto itself"),
        "{}",
        String::from_utf8_lossy(&err.get_output().stderr)
    );
    assert_eq!(repo.head(&child_wt), child_before);

    // 3. Ambiguous parent prefix.
    stdout(repo.arc(&repo.root).args(["begin", "ambig-one"]));
    stdout(repo.arc(&repo.root).args(["begin", "ambig-two"]));
    let err = repo
        .arc(&child_wt)
        .args(["rebase", "child-guard", "--parent", "ambig-"])
        .assert()
        .failure();
    assert!(
        String::from_utf8_lossy(&err.get_output().stderr).contains("ambiguous change"),
        "{}",
        String::from_utf8_lossy(&err.get_output().stderr)
    );
    assert_eq!(repo.head(&child_wt), child_before);

    // 4. Abandoned / retired parent.
    stdout(repo.arc(&repo.root).args(["begin", "retired-parent"]));
    stdout(
        repo.arc(&repo.root)
            .args(["close", "retired-parent", "--abandoned"]),
    );
    let err = repo
        .arc(&child_wt)
        .args(["rebase", "child-guard", "--parent", "retired-parent"])
        .assert()
        .failure();
    assert!(
        String::from_utf8_lossy(&err.get_output().stderr).contains("abandoned"),
        "{}",
        String::from_utf8_lossy(&err.get_output().stderr)
    );
    assert_eq!(repo.head(&child_wt), child_before);

    // 5. Superseded parent.
    stdout(repo.arc(&repo.root).args(["begin", "old-parent"]));
    let sup_id = change_id_of(&stdout(repo.arc(&repo.root).args(["begin", "new-parent"])));
    stdout(
        repo.arc(&repo.root)
            .args(["close", "old-parent", "--superseded", &sup_id]),
    );
    let err = repo
        .arc(&child_wt)
        .args(["rebase", "child-guard", "--parent", "old-parent"])
        .assert()
        .failure();
    assert!(
        String::from_utf8_lossy(&err.get_output().stderr).contains("superseded"),
        "{}",
        String::from_utf8_lossy(&err.get_output().stderr)
    );
    assert_eq!(repo.head(&child_wt), child_before);

    // 6. Different-target parent.
    git(&repo.root, &["branch", "release"]);
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "rel-parent", "--target", "release"]),
    );
    let err = repo
        .arc(&child_wt)
        .args(["rebase", "child-guard", "--parent", "rel-parent"])
        .assert()
        .failure();
    assert!(
        String::from_utf8_lossy(&err.get_output().stderr).contains("same integration target"),
        "{}",
        String::from_utf8_lossy(&err.get_output().stderr)
    );
    assert_eq!(repo.head(&child_wt), child_before);

    // 7. Cyclic parent (blocked_by cycle + Git ancestry cycle: grandchild stacked on child).
    let _grandchild_id = change_id_of(&stdout(repo.arc(&repo.root).args([
        "begin",
        "grandchild-cyc",
        "--base",
        &child_before,
        "--blocked-by",
        &child_id,
    ])));
    let gc_wt = repo.home.join(".worktrees/repo-grandchild-cyc");
    repo.commit(&gc_wt, "gc.txt", "gc\n", "feat: grandchild");
    let err = repo
        .arc(&child_wt)
        .args(["rebase", "child-guard", "--parent", "grandchild-cyc"])
        .assert()
        .failure();
    assert!(
        String::from_utf8_lossy(&err.get_output().stderr).contains("cyclic parent chain"),
        "{}",
        String::from_utf8_lossy(&err.get_output().stderr)
    );
    assert_eq!(repo.head(&child_wt), child_before);

    // 8. Pure Git ancestry cycle (no blocked_by, but descendant rests on child_before).
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "git-descendant", "--base", &child_before]),
    );
    let desc_wt = repo.home.join(".worktrees/repo-git-descendant");
    repo.commit(&desc_wt, "desc.txt", "desc\n", "feat: descendant");
    let err = repo
        .arc(&child_wt)
        .args(["rebase", "child-guard", "--parent", "git-descendant"])
        .assert()
        .failure();
    assert!(
        String::from_utf8_lossy(&err.get_output().stderr).contains("cyclic parent chain"),
        "{}",
        String::from_utf8_lossy(&err.get_output().stderr)
    );
    assert_eq!(repo.head(&child_wt), child_before);

    // 9. Dirty child worktree.
    fs::write(child_wt.join("c.txt"), "dirty\n").unwrap();
    let dirty = repo
        .arc(&child_wt)
        .args(["rebase", "child-guard", "--parent", "parent-guard"])
        .assert()
        .code(11);
    assert!(
        String::from_utf8_lossy(&dirty.get_output().stderr).contains("uncommitted changes"),
        "{}",
        String::from_utf8_lossy(&dirty.get_output().stderr)
    );
    assert_eq!(repo.head(&child_wt), child_before);
    git(&child_wt, &["checkout", "--", "c.txt"]);

    // 10. Undeclared actor under target policy require_declared_actor = true refuses before mutation.
    let master_before = repo.head(&repo.root);
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    repo.commit(
        &repo.root,
        ".arc/policy.toml",
        "[policy]\nrequire_declared_actor = true\n",
        "test: require declared actor on target",
    );
    let undeclared = repo
        .arc(&child_wt)
        .env_remove("ARC_ACTOR")
        .args(["rebase", "child-guard", "--parent", "parent-guard"])
        .assert()
        .failure();
    assert!(
        String::from_utf8_lossy(&undeclared.get_output().stderr).contains("ARC_ACTOR"),
        "{}",
        String::from_utf8_lossy(&undeclared.get_output().stderr)
    );
    assert_eq!(repo.head(&child_wt), child_before);
    git(&repo.root, &["reset", "--hard", &master_before]);

    // 11. Live claim held by another actor without --contributors or --solo.
    stdout(
        repo.arc(&child_wt)
            .args(["--actor", "alice", "claim", "child-guard"]),
    );
    let claim_err = repo
        .arc(&child_wt)
        .args([
            "--actor",
            "bob",
            "rebase",
            "child-guard",
            "--parent",
            "parent-guard",
        ])
        .assert()
        .failure();
    assert!(
        String::from_utf8_lossy(&claim_err.get_output().stderr).contains("active claim"),
        "{}",
        String::from_utf8_lossy(&claim_err.get_output().stderr)
    );
    assert_eq!(repo.head(&child_wt), child_before);
    assert_eq!(patchset_event_count(&repo, &child_id), 1);
    assert_eq!(rewrite_event_count(&repo), 0);

    // 11. Succeeds over live claim when --contributors is explicitly declared.
    let ok = stdout(repo.arc(&child_wt).args([
        "--actor",
        "bob",
        "rebase",
        "child-guard",
        "--parent",
        "parent-guard",
        "--contributors",
        "alice",
    ]));
    assert!(ok.contains(&format!("onto parent {parent_id}")), "{ok}");
    assert_eq!(git_out(&child_wt, &["rev-parse", "HEAD~1"]), p2);

    // 12. Integrated parent refuses --parent and directs to target-based rebase.
    stdout(
        repo.arc(&parent_wt)
            .args(["review", "parent-guard", "--verdict", "approved"]),
    );
    stdout(repo.arc(&repo.root).args(["integrate", "parent-guard"]));
    let int_err = repo
        .arc(&child_wt)
        .args(["rebase", "child-guard", "--parent", &parent_id])
        .assert()
        .failure();
    assert!(
        String::from_utf8_lossy(&int_err.get_output().stderr).contains("already integrated"),
        "{}",
        String::from_utf8_lossy(&int_err.get_output().stderr)
    );
    let _ = p1;
}

#[test]
fn stacked_rebase_preserves_final_integration_checks_against_master() {
    let repo = Repo::new();
    commit_gates(&repo);
    let (parent_id, parent_wt, child_id, child_wt, _p1) =
        stacked_pair(&repo, "parent-land", "child-land");

    repo.commit(&child_wt, "child.txt", "child\n", "feat: child feature");
    stdout(repo.arc(&child_wt).args(["snapshot", "child-land"]));

    // Move parent forward (unintegrated) and rebase child onto parent.
    repo.commit(&parent_wt, "parent2.txt", "p2\n", "feat: parent v2");
    stdout(repo.arc(&parent_wt).args(["snapshot", "parent-land"]));
    stdout(
        repo.arc(&child_wt)
            .args(["rebase", "child-land", "--parent", "parent-land"]),
    );

    // 1. While parent is unintegrated, check/integrate on child MUST refuse
    //    (blocked by parent, unverified, unapproved).
    repo.arc(&repo.root)
        .args(["check", "child-land"])
        .assert()
        .failure();
    repo.arc(&repo.root)
        .args(["integrate", "child-land"])
        .assert()
        .failure();

    // 2. If master advances ahead of parent, check/integrate MUST report
    //    needs-rebase (exit 11) against master — never pretending parent is master.
    repo.commit(
        &repo.root,
        "master_move.txt",
        "moved\n",
        "feat: move master",
    );
    let check_out = repo
        .arc(&repo.root)
        .args(["check", "child-land"])
        .assert()
        .failure();
    let status = json_stdout(
        repo.arc(&repo.root)
            .args(["status", "child-land", "--json"]),
    );
    assert_eq!(status["needs_rebase"], true, "{status}");
    assert_eq!(status["target_branch"], "master", "{status}");
    let _ = check_out;

    // 3. Rebase parent onto master, verify + approve + integrate parent.
    stdout(
        repo.arc(&parent_wt)
            .args(["rebase", "parent-land", "--verify"]),
    );
    stdout(repo.arc(&parent_wt).args([
        "--actor",
        "reviewer",
        "review",
        "parent-land",
        "--verdict",
        "approved",
    ]));
    // Rebase child onto moved parent BEFORE parent integrates.
    stdout(repo.arc(&child_wt).args([
        "rebase",
        "child-land",
        "--parent",
        "parent-land",
        "--verify",
    ]));
    stdout(repo.arc(&repo.root).args(["integrate", &parent_id]));

    // 4. Child still requires approval on its rebased patchset (exit 3).
    repo.arc(&repo.root)
        .args(["check", &child_id])
        .assert()
        .code(3);

    // 5. Once approved on the rebased patchset, check and integrate onto master succeed!
    stdout(repo.arc(&child_wt).args([
        "--actor",
        "reviewer",
        "review",
        "child-land",
        "--verdict",
        "approved",
    ]));
    repo.arc(&repo.root)
        .args(["check", &child_id])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["integrate", &child_id])
        .assert()
        .success();
    assert!(repo.root.join("child.txt").exists());
    assert!(repo.root.join("parent2.txt").exists());
}

fn stderr_failure(cmd: &mut assert_cmd::Command) -> String {
    let out = cmd.assert().failure();
    String::from_utf8_lossy(&out.get_output().stderr).into_owned()
}

fn chmod_repo_events(repo: &Repo, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let dir = repo.root.join(".git/arc/repository/events");
    fs::create_dir_all(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(mode)).unwrap();
}

#[test]
fn stacked_rebase_disambiguates_identical_metadata_drops_and_refuses_mismatches() {
    let repo = Repo::new();
    let (_parent_id, parent_wt, _child_id, child_wt, _p1) =
        stacked_pair(&repo, "parent-drop", "child-drop");

    // Two child commits sharing message + GIT_AUTHOR_DATE: A adds dup.txt, B adds b.txt.
    let same_date = "2026-01-01T00:00:00Z";
    for (file, body) in [("dup.txt", "same\n"), ("b.txt", "only b\n")] {
        fs::write(child_wt.join(file), body).unwrap();
        git(&child_wt, &["add", file]);
        let mut cmd = Command::new("git");
        cmd.current_dir(&child_wt)
            .envs([
                ("GIT_AUTHOR_DATE", same_date),
                ("GIT_COMMITTER_DATE", same_date),
            ])
            .args(["commit", "-m", "wip"]);
        assert!(cmd.output().unwrap().status.success());
    }
    let (b, a) = (
        repo.head(&child_wt),
        git_out(&child_wt, &["rev-parse", "HEAD~1"]),
    );
    stdout(repo.arc(&child_wt).args(["snapshot", "child-drop"]));

    // Parent adds identical dup.txt -> A drops, B replays as B', patch-id disambiguates.
    repo.commit(&parent_wt, "dup.txt", "same\n", "feat: upstream dup");
    stdout(repo.arc(&parent_wt).args(["snapshot", "parent-drop"]));
    stdout(
        repo.arc(&child_wt)
            .args(["rebase", "child-drop", "--parent", "parent-drop"]),
    );
    let b_prime = repo.head(&child_wt);
    let dropped = repo
        .arc(&repo.root)
        .args(["history", "resolve", &a])
        .assert()
        .code(3);
    assert!(String::from_utf8_lossy(&dropped.get_output().stdout).contains("dropped"));
    let resolved_b = stdout(repo.arc(&repo.root).args(["history", "resolve", &b]));
    assert_eq!(resolved_b.trim(), format!("{b} → {b_prime}"));

    // Equal-count drop+add mismatch during manual continuation must refuse instead of zipping.
    let (p2, p2_wt, c2, c2_wt, _) = stacked_pair(&repo, "parent-mis", "child-mis");
    repo.commit(&c2_wt, "one.txt", "one\n", "feat: commit one");
    repo.commit(&c2_wt, "parent.txt", "child\n", "feat: commit two");
    stdout(repo.arc(&c2_wt).args(["snapshot", &c2]));
    repo.commit(&p2_wt, "parent.txt", "parent\n", "feat: parent clash");
    stdout(repo.arc(&p2_wt).args(["snapshot", &p2]));
    repo.arc(&c2_wt)
        .args(["rebase", &c2, "--parent", &p2])
        .assert()
        .code(11);
    git(&c2_wt, &["rebase", "--skip"]);
    repo.commit(&c2_wt, "extra.txt", "extra\n", "fix: unrelated extra");
    let err = stderr_failure(repo.arc(&c2_wt).args(["rebase", &c2, "--continue"]));
    assert!(err.contains("arc history rewrite --map"), "{err}");
}

#[test]
fn stacked_rebase_guards_parent_identity_pre_move_and_recovers_post_snapshot_failure() {
    let repo = Repo::new();
    git(&repo.root, &["config", "user.name", "Real Dev"]);
    git(&repo.root, &["config", "user.email", "dev@acme.org"]);
    let (parent_id, parent_wt, child_id, child_wt, _) =
        stacked_pair(&repo, "parent-id", "child-id");
    let arc_real = |args: &[&str]| {
        let mut cmd = repo.arc(&child_wt);
        cmd.env_remove("ARC_TEST_FIXTURE_IDENTITY").args(args);
        cmd
    };
    repo.commit(&child_wt, "child.txt", "child\n", "feat: child");
    stdout(&mut arc_real(&["snapshot", &child_id]));
    let child_before = repo.head(&child_wt);

    // Parent commit authored by bot@localhost must fail BEFORE moving child.
    fs::write(parent_wt.join("bot.txt"), "bot\n").unwrap();
    git(&parent_wt, &["add", "bot.txt"]);
    let bot = ["-c", "user.name=Bot", "-c", "user.email=bot@localhost"];
    git(
        &parent_wt,
        &[bot[0], bot[1], bot[2], bot[3], "commit", "-m", "chore: bot"],
    );
    let err = stderr_failure(&mut arc_real(&[
        "rebase", &child_id, "--parent", &parent_id,
    ]));
    assert!(err.contains("bot@localhost"), "{err}");
    let intent = repo
        .root
        .join(format!(".git/arc/rebase-intents/{child_id}.json"));
    assert_eq!(repo.head(&child_wt), child_before);
    assert_eq!(patchset_event_count(&repo, &child_id), 1);
    assert_eq!(rewrite_event_count(&repo), 0);
    assert!(!intent.exists());

    // Fix parent identity, then force rewrite-publication failure after snapshot via chmod 0500.
    git(
        &parent_wt,
        &["commit", "--amend", "--reset-author", "--no-edit"],
    );
    chmod_repo_events(&repo, 0o500);
    let err = stderr_failure(&mut arc_real(&[
        "rebase", &child_id, "--parent", &parent_id,
    ]));
    assert!(err.contains("--continue"), "{err}");
    let replayed = repo.head(&child_wt);
    assert_ne!(replayed, child_before);
    let saved: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&intent).unwrap()).unwrap();
    assert_eq!(saved["recorded_patchset_id"], "ps-02");
    assert_eq!(saved["completed_head"], replayed);

    // Re-running `--parent` refuses (no false exit 0); `--abort` refuses once ps-02 is recorded.
    arc_real(&["rebase", &child_id, "--parent", &parent_id])
        .assert()
        .code(11);
    arc_real(&["rebase", &child_id, "--abort"])
        .assert()
        .failure();

    // Restore permissions; moving branch away from completed_head refuses `--continue`.
    chmod_repo_events(&repo, 0o700);
    repo.commit(&child_wt, "stray.txt", "stray\n", "feat: stray");
    let err = stderr_failure(&mut arc_real(&["rebase", &child_id, "--continue"]));
    assert!(err.contains("completed replay head"), "{err}");
    git(&child_wt, &["reset", "--hard", &replayed]);

    // `--continue` completes rewrite publication cleanly without duplicating ps-02.
    stdout(&mut arc_real(&["rebase", &child_id, "--continue"]));
    assert!(!intent.exists());
    assert_eq!(patchset_event_count(&repo, &child_id), 2);
    assert_eq!(rewrite_event_count(&repo), 1);
    let resolved = stdout(
        repo.arc(&repo.root)
            .args(["history", "resolve", &child_before]),
    );
    assert_eq!(resolved.trim(), format!("{child_before} → {replayed}"));
}

#[test]
fn stacked_rebase_removed_worktree_abort_head_name_check_and_slot_detach_guard() {
    let repo = Repo::new();
    let (parent_id, parent_wt, child_id, child_wt, _) =
        stacked_pair(&repo, "parent-rec", "child-rec");
    repo.commit(&child_wt, "parent.txt", "child\n", "feat: child");
    stdout(repo.arc(&child_wt).args(["snapshot", &child_id]));
    let old_head = repo.head(&child_wt);
    repo.commit(&parent_wt, "parent.txt", "parent\n", "feat: parent");
    stdout(repo.arc(&parent_wt).args(["snapshot", &parent_id]));
    repo.arc(&child_wt)
        .args(["rebase", &child_id, "--parent", &parent_id])
        .assert()
        .code(11);

    // Mismatched rebase-merge/head-name must refuse `--continue`.
    let head_name = PathBuf::from(git_out(&child_wt, &["rev-parse", "--git-dir"]))
        .join("rebase-merge/head-name");
    let real_head_name = fs::read_to_string(&head_name).unwrap();
    fs::write(&head_name, "refs/heads/unrelated\n").unwrap();
    let err = stderr_failure(
        repo.arc(&child_wt)
            .args(["rebase", &child_id, "--continue"]),
    );
    assert!(err.contains("refs/heads/unrelated"), "{err}");
    fs::write(&head_name, &real_head_name).unwrap();

    // Deleting the recorded worktree must still allow `arc rebase --abort` to clear stale state.
    fs::remove_dir_all(&child_wt).unwrap();
    stdout(repo.arc(&repo.root).args(["rebase", &child_id, "--abort"]));
    assert!(!repo
        .root
        .join(format!(".git/arc/rebase-intents/{child_id}.json"))
        .exists());
    assert_eq!(
        git_out(&repo.root, &["rev-parse", "refs/heads/arc/child-rec"]),
        old_head
    );

    // Slot detach must refuse while a pending rebase_intent exists even without live Git rebase.
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    repo.commit(
        &repo.root,
        ".arc/worktrees.toml",
        "[slots]\nsize = 1\n",
        "test: slot pool",
    );
    let p_slot = change_id_of(&stdout(repo.arc(&repo.root).args(["begin", "p-slot"])));
    let p_wt = repo.home.join(".worktrees/repo-p-slot");
    repo.commit(&p_wt, "s.txt", "p1\n", "feat: p1");
    let p_rev = repo.head(&p_wt);
    let begin_out = stdout(repo.arc(&repo.root).args([
        "begin", "c-slot", "--slot", "--base", &p_rev, "--target", "master",
    ]));
    let c_id = change_id_of(&begin_out);
    let c_wt = PathBuf::from(
        begin_out
            .lines()
            .find_map(|l| l.strip_prefix("worktree: "))
            .unwrap(),
    );
    repo.commit(&c_wt, "c.txt", "c1\n", "feat: c1");
    stdout(repo.arc(&c_wt).args(["snapshot", &c_id]));
    repo.commit(&p_wt, "s2.txt", "p2\n", "feat: p2");
    chmod_repo_events(&repo, 0o500);
    repo.arc(&c_wt)
        .args(["rebase", &c_id, "--parent", &p_slot])
        .assert()
        .failure();
    chmod_repo_events(&repo, 0o700);
    let close_out = stdout(repo.arc(&repo.root).args(["close", &c_id, "--abandoned"]));
    assert!(
        close_out.contains("guarded stacked rebase in progress"),
        "{close_out}"
    );
}

#[test]
fn rebase_refuses_missing_or_reserved_committer_identity_before_moving_branch() {
    let repo = Repo::new();
    // Seed commits with a real non-reserved author/committer identity so the
    // only identity condition under test is the replay committer guard.
    git(&repo.root, &["config", "user.name", "Real Author"]);
    git(&repo.root, &["config", "user.email", "author@real.org"]);
    let p_id = change_id_of(&stdout(repo.arc(&repo.root).args(["begin", "id-parent"])));
    let p_wt = repo.home.join(".worktrees/repo-id-parent");
    repo.commit(&p_wt, "p.txt", "p1\n", "feat: p1");
    let p_rev1 = repo.head(&p_wt);
    stdout(repo.arc(&p_wt).args(["snapshot", &p_id]));

    let c_id =
        change_id_of(&stdout(repo.arc(&repo.root).args([
            "begin", "id-child", "--base", &p_rev1, "--target", "master",
        ])));
    let c_wt = repo.home.join(".worktrees/repo-id-child");
    repo.commit(&c_wt, "c.txt", "c1\n", "feat: c1");
    let c_rev_before = repo.head(&c_wt);
    stdout(repo.arc(&c_wt).args(["snapshot", &c_id]));

    // Advance both master and parent so both target and --parent rebases have work to do.
    repo.commit(&repo.root, "m.txt", "m1\n", "feat: master move");
    repo.commit(&p_wt, "p2.txt", "p2\n", "feat: p2");
    stdout(repo.arc(&p_wt).args(["snapshot", &p_id]));

    // Remove the local git identity and test-fixture override so the committer
    // email is genuinely absent.
    git(&repo.root, &["config", "--unset-all", "user.email"]);
    let before_events = event_count(&repo, &c_id);

    let mut target_missing = repo.arc(&c_wt);
    target_missing
        .env_remove("ARC_TEST_FIXTURE_IDENTITY")
        .env_remove("GIT_COMMITTER_EMAIL")
        .args(["rebase", &c_id]);
    let target_missing_out = target_missing.assert().failure().get_output().clone();
    let target_missing_err = String::from_utf8_lossy(&target_missing_out.stderr);
    assert!(
        target_missing_err.contains("cannot replay commits without a Git committer email"),
        "{target_missing_err}"
    );
    assert_eq!(repo.head(&c_wt), c_rev_before);
    assert_eq!(event_count(&repo, &c_id), before_events);

    let mut stacked_missing = repo.arc(&c_wt);
    stacked_missing
        .env_remove("ARC_TEST_FIXTURE_IDENTITY")
        .env_remove("GIT_COMMITTER_EMAIL")
        .args(["rebase", &c_id, "--parent", &p_id]);
    let stacked_missing_out = stacked_missing.assert().failure().get_output().clone();
    let stacked_missing_err = String::from_utf8_lossy(&stacked_missing_out.stderr);
    assert!(
        stacked_missing_err.contains("cannot replay commits without a Git committer email"),
        "{stacked_missing_err}"
    );
    assert_eq!(repo.head(&c_wt), c_rev_before);
    assert_eq!(event_count(&repo, &c_id), before_events);

    // Reserved-domain user.email without the debug fixture override must also
    // refuse before moving the branch.
    git(
        &repo.root,
        &["config", "user.email", "nobody@example.invalid"],
    );
    let mut reserved_cmd = repo.arc(&c_wt);
    reserved_cmd
        .env_remove("ARC_TEST_FIXTURE_IDENTITY")
        .env_remove("GIT_COMMITTER_EMAIL")
        .args(["rebase", &c_id]);
    let reserved_out = reserved_cmd.assert().failure().get_output().clone();
    let reserved_err = String::from_utf8_lossy(&reserved_out.stderr);
    assert!(
        reserved_err.contains("reserved-domain committer email"),
        "{reserved_err}"
    );
    assert_eq!(repo.head(&c_wt), c_rev_before);
    assert_eq!(event_count(&repo, &c_id), before_events);

    // Supplying a real committer identity via GIT_COMMITTER_* succeeds cleanly
    // even when git config carries the reserved email.
    let mut env_id_cmd = repo.arc(&c_wt);
    env_id_cmd
        .env_remove("ARC_TEST_FIXTURE_IDENTITY")
        .env("GIT_COMMITTER_NAME", "Real Replayer")
        .env("GIT_COMMITTER_EMAIL", "replayer@real.org")
        .args(["rebase", &c_id, "--parent", &p_id]);
    env_id_cmd.assert().success();
    assert_ne!(repo.head(&c_wt), c_rev_before);
}
