use super::common::*;

/// The policy fixture every test here needs: self-approval refused, so the
/// debt path is the only way a single actor can ship.
fn repo_forbidding_self_approval() -> Repo {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/policy.toml"),
        "[policy]\nforbid_self_approval = true\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/policy.toml"]);
    git(&repo.root, &["commit", "-m", "policy"]);
    repo
}

fn self_approved_change(repo: &Repo, slug: &str) -> PathBuf {
    stdout(repo.arc(&repo.root).args(["begin", slug]));
    let worktree = repo.home.join(".worktrees").join(format!("repo-{slug}"));
    repo.commit(&worktree, "work.txt", "work\n", "feat: work");
    stdout(
        repo.arc(&worktree)
            .env("ARC_ACTOR", "Solo")
            .args(["snapshot", slug]),
    );
    repo.arc(&worktree)
        .env("ARC_ACTOR", "Solo")
        .args(["review", slug, "--verdict", "approved"])
        .assert()
        .success();
    worktree
}

fn integrated_debt(repo: &Repo, slug: &str, path: &str, content: &str, reason: &str) -> String {
    let opened = stdout(repo.arc(&repo.root).args(["begin", slug]));
    let change_id = opened_change_id(&opened);
    let worktree = repo.home.join(".worktrees").join(format!("repo-{slug}"));
    repo.commit(&worktree, path, content, &format!("feat: {slug}"));
    stdout(repo.arc(&worktree).args(["snapshot", slug]));
    repo.arc(&repo.root)
        .args(["review", slug, "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["integrate", slug, "--debt", reason])
        .assert()
        .success();
    change_id
}

fn snapshotted_change(repo: &Repo, slug: &str) -> PathBuf {
    snapshotted_change_with_id(repo, slug).1
}

fn snapshotted_change_with_id(repo: &Repo, slug: &str) -> (String, PathBuf) {
    let change_id = opened_change_id(&stdout(repo.arc(&repo.root).args(["begin", slug])));
    let worktree = repo.home.join(".worktrees").join(format!("repo-{slug}"));
    repo.commit(&worktree, "work.txt", "work\n", "feat: work");
    stdout(repo.arc(&worktree).args(["snapshot", slug]));
    (change_id, worktree)
}

/// The write path evaluates the same policy `check` does, so an approval that
/// cannot gate says so when it is recorded rather than one command later.
/// An import is the one path that does not go through the CLI's refusals, so
/// it must refuse the same contradictions itself: a change closed twice, or
/// review recorded after an abandonment, which no audit domain covers.
#[test]
fn import_refuses_a_history_that_contradicts_itself() {
    let repo = Repo::new();
    repo.commit(
        &repo.root,
        "source.txt",
        "source history\n",
        "test: source history",
    );
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "twice", "--no-worktree"]),
    );
    repo.arc(&repo.root)
        .args(["close", "twice", "--abandoned"])
        .assert()
        .success();
    let bundle = repo.home.join("twice.json");
    repo.arc(&repo.root)
        .args(["export", "twice", "--output", bundle.to_str().unwrap()])
        .assert()
        .success();

    let mut value: serde_json::Value = serde_json::from_slice(&fs::read(&bundle).unwrap()).unwrap();
    let events = value["events"].as_array().unwrap().clone();
    let closure = events
        .iter()
        .find(|event| event["event_type"] == "change-closed")
        .unwrap()
        .clone();
    let mut second = closure.clone();
    second["event_id"] = serde_json::json!("01ZZZZZZZZZZZZZZZZZZZZZZZZ");
    let tampered: Vec<serde_json::Value> = events
        .iter()
        .cloned()
        .chain(std::iter::once(second))
        .collect();
    // The checksum has to match, or both commands refuse the bundle for being
    // corrupt and this test passes without reaching the contradiction it is
    // about.
    let mut digest = <sha2::Sha256 as sha2::Digest>::new();
    for event in &tampered {
        sha2::Digest::update(&mut digest, serde_json::to_vec(event).unwrap());
        sha2::Digest::update(&mut digest, b"\n");
    }
    value["events_sha256"] = serde_json::json!(hex::encode(sha2::Digest::finalize(digest)));
    value["event_count"] = serde_json::json!(tampered.len());
    value["events"] = serde_json::json!(tampered);
    fs::write(&bundle, serde_json::to_vec_pretty(&value).unwrap()).unwrap();

    let other = Repo::new();
    deliver_git_objects(&repo, &other);
    // The dry run must reach the same conclusion as the import: a preflight
    // that reports success for a bundle the real path refuses is worse than
    // no preflight, because it is believed.
    other
        .arc(&other.root)
        .args(["import", bundle.to_str().unwrap(), "--dry-run"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("bundle closes"))
        .stderr(predicates::str::contains("twice"));
    other
        .arc(&other.root)
        .args(["import", bundle.to_str().unwrap()])
        .assert()
        .failure()
        .stderr(predicates::str::contains("bundle closes"))
        .stderr(predicates::str::contains("twice"));
}

/// An audit reviews what reached the target, which is the range the
/// integration recorded — not a patchset range, which describes the work.
/// A closure that recorded no range cannot have one guessed for it.
#[test]
fn audit_diff_integrated_uses_the_recorded_range() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "ranged"]));
    let worktree = repo.home.join(".worktrees/repo-ranged");

    // The target moves while the change is in flight, and the change picks
    // that work up by merging it. Recorded against the older base — the
    // stacked shape, where a patchset spans its whole ancestry — the patchset
    // range contains the target's work and the integration range does not.
    // A fixture where the two coincide proves nothing about which one is used.
    let original_base = repo.head(&repo.root);
    repo.commit(
        &repo.root,
        "target-work.rs",
        "target\n",
        "chore: target work",
    );
    repo.commit(&worktree, "ranged.rs", "done\n", "feat: ranged");
    git(&worktree, &["merge", "--no-edit", "master"]);
    stdout(
        repo.arc(&worktree)
            .args(["snapshot", "ranged", "--base", &original_base]),
    );
    let target_before = repo.head(&repo.root);
    assert_ne!(
        target_before, original_base,
        "the fixture must move the target, or the two ranges coincide"
    );
    stdout(
        repo.arc(&repo.root)
            .args(["review", "ranged", "--verdict", "approved"]),
    );
    repo.arc(&repo.root)
        .args(["integrate", "ranged"])
        .assert()
        .success();

    // The range is the merge against what the target was, so the file the
    // change added appears in it.
    let rendered = stdout(
        repo.arc(&repo.root)
            .args(["diff", "ranged", "--integrated"]),
    );
    assert!(rendered.contains("ranged.rs"), "{rendered}");
    let stat = stdout(
        repo.arc(&repo.root)
            .args(["diff", "ranged", "--integrated", "--stat"]),
    );
    assert!(stat.contains("ranged.rs"), "{stat}");

    // It is the recorded base, not the patchset base: the target moved on,
    // and the range still names where it stood at integration.
    let events = stdout(repo.arc(&repo.root).args([
        "events",
        "--change",
        "ranged",
        "--type",
        "change-integrated",
    ]));
    let event: serde_json::Value = serde_json::from_str(events.trim()).unwrap();
    assert_eq!(event["target_before"], target_before, "{event}");

    // The target's own work is in the base, so it is not in the range —
    // while `diff ranged` (the patchset range) does contain it.
    assert!(!rendered.contains("target-work.rs"), "{rendered}");
    let patchset_range = stdout(repo.arc(&repo.root).args(["diff", "ranged"]));
    assert!(
        patchset_range.contains("target-work.rs"),
        "{patchset_range}"
    );
    assert!(patchset_range.contains("ranged.rs"), "{patchset_range}");

    // Selectors that describe a different range are refused rather than
    // silently ignored — including --findings, whose anchors are a patchset
    // question, and --base, which would replace a range that was recorded.
    for selector in [
        vec!["diff", "ranged", "--integrated", "--since-approved"],
        vec!["diff", "ranged", "--integrated", "--findings"],
        vec!["diff", "ranged", "--integrated", "--base", "HEAD"],
    ] {
        repo.arc(&repo.root).args(selector).assert().failure();
    }

    // An abandoned change has no integration range, and says so.
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "dropped", "--no-worktree"]),
    );
    repo.arc(&repo.root)
        .args(["close", "dropped", "--abandoned"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["diff", "dropped", "--integrated"])
        .assert()
        .failure();

    // A change that never integrated has no range to render.
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "unmerged", "--no-worktree"]),
    );
    repo.arc(&repo.root)
        .args(["diff", "unmerged", "--integrated"])
        .assert()
        .failure();
}

#[test]
fn review_reports_an_approval_that_cannot_gate() {
    let repo = repo_forbidding_self_approval();
    stdout(repo.arc(&repo.root).args(["begin", "inert"]));
    let worktree = repo.home.join(".worktrees").join("repo-inert");
    repo.commit(&worktree, "work.txt", "work\n", "feat: work");
    stdout(
        repo.arc(&worktree)
            .env("ARC_ACTOR", "Solo")
            .args(["snapshot", "inert"]),
    );
    repo.arc(&worktree)
        .env("ARC_ACTOR", "Solo")
        .args(["review", "inert", "--verdict", "approved"])
        .assert()
        .success()
        .stdout(predicates::str::contains("does not gate"))
        .stdout(predicates::str::contains("--debt"));
}

/// Declaring the obligation is what unblocks integration. The requirement is
/// carried forward, not waived.
#[test]
fn declared_debt_lets_a_self_approved_change_integrate() {
    let repo = repo_forbidding_self_approval();
    let worktree = self_approved_change(&repo, "owed");

    repo.arc(&worktree).args(["check", "owed"]).assert().code(3);

    repo.arc(&worktree)
        .args(["debt", "owed", "--reason", "no second actor reachable"])
        .assert()
        .success();
    repo.arc(&worktree).args(["check", "owed"]).assert().code(0);
    repo.arc(&repo.root)
        .args(["integrate", "owed"])
        .assert()
        .success();

    let status = json_stdout(repo.arc(&repo.root).args(["status", "owed", "--json"]));
    assert_eq!(status["debt_outstanding"], true);
    assert_eq!(status["debt"]["reason"], "no second actor reachable");
}

/// A waiver authorizes a merge only when it is what let the approval stand.
/// Declared beside an approval that needed no waiver, it changed nothing, and
/// recording it would claim the merge rested on something it did not.
#[test]
fn the_basis_records_a_waiver_only_when_it_authorized_the_merge() {
    let repo = repo_forbidding_self_approval();
    self_approved_change(&repo, "owed-basis");
    repo.arc(&repo.root)
        .args(["integrate", "owed-basis", "--debt", "no reviewer reachable"])
        .assert()
        .success();
    let event: serde_json::Value = serde_json::from_str(
        stdout(repo.arc(&repo.root).args([
            "events",
            "--change",
            "owed-basis",
            "--type",
            "change-integrated",
        ]))
        .trim(),
    )
    .unwrap();
    assert!(
        event["authorization"]["audit_debt_event_id"]
            .as_str()
            .is_some(),
        "the waiver is what let this one ship: {event}"
    );
}

/// Only an approval can be waived into validity. A waiver declared beside a
/// verdict that approves nothing authorized nothing.
#[test]
fn a_waiver_beside_a_non_approval_authorizes_nothing() {
    let repo = repo_forbidding_self_approval();
    let worktree = self_approved_change(&repo, "not-approved");
    stdout(
        repo.arc(&repo.root)
            .args(["review", "not-approved", "--verdict", "comment-only"]),
    );
    repo.arc(&repo.root)
        .args(["debt", "not-approved", "--reason", "none reachable"])
        .assert()
        .success();
    let status = json_stdout(
        repo.arc(&worktree)
            .args(["status", "not-approved", "--json"]),
    );
    assert!(
        status
            .get("approval_waived_by_debt")
            .is_none_or(|waived| waived == false),
        "{status}"
    );
}

#[test]
fn integrate_declares_the_debt_in_one_step() {
    let repo = repo_forbidding_self_approval();
    self_approved_change(&repo, "onestep");
    repo.arc(&repo.root)
        .args(["integrate", "onestep", "--debt", "quota exhausted"])
        .assert()
        .success();
    let ids = stdout(repo.arc(&repo.root).args(["query", "--debt"]));
    assert!(ids.contains("onestep"), "{ids}");
}

/// Selection errors must be found before a policy-bearing waiver is written.
/// A refused command that leaves the self-approval gate open is worse than a
/// partial merge because its side effect is easy to miss.
#[test]
fn invalid_integrate_selection_does_not_declare_debt() {
    let repo = repo_forbidding_self_approval();
    self_approved_change(&repo, "bad-selection");

    repo.arc(&repo.root)
        .args([
            "integrate",
            "bad-selection",
            "--tag",
            "#bad-selection",
            "--debt",
            "must not persist",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("provide a change or --tag"));

    let status = json_stdout(
        repo.arc(&repo.root)
            .args(["status", "bad-selection", "--json"]),
    );
    assert!(status["debt"].is_null(), "{}", status["debt"]);
    repo.arc(&repo.root)
        .args(["check", "bad-selection"])
        .assert()
        .code(3);
}

#[test]
fn execution_roles_protect_audit_waivers_and_verdicts() {
    let repo = repo_forbidding_self_approval();
    let worktree = self_approved_change(&repo, "role-boundary");

    repo.arc(&worktree)
        .env("ARC_ROLE", "implementer")
        .args(["debt", "role-boundary", "--reason", "implementer waiver"])
        .assert()
        .code(9);
    repo.arc(&worktree)
        .env("ARC_ROLE", "reviewer")
        .args(["debt", "role-boundary", "--reason", "reviewer waiver"])
        .assert()
        .code(9);

    repo.arc(&repo.root)
        .args(["integrate", "role-boundary", "--debt", "lead waiver"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .env("ARC_ROLE", "implementer")
        .env("ARC_ACTOR", "Reviewer")
        .args(["audit", "role-boundary", "--verdict", "approved"])
        .assert()
        .code(9);

    let status = json_stdout(
        repo.arc(&repo.root)
            .args(["status", "role-boundary", "--json"]),
    );
    assert_eq!(status["debt_outstanding"], true);
}

/// An audit is a distinct event, so it never rewrites what shipped with what
/// review: the pre-closure verdict and the post-integration audit stay apart.
#[test]
fn audit_discharges_the_debt_without_rewriting_the_shipped_verdict() {
    let repo = repo_forbidding_self_approval();
    self_approved_change(&repo, "audited");
    repo.arc(&repo.root)
        .args(["integrate", "audited", "--debt", "quota exhausted"])
        .assert()
        .success();

    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Reviewer")
        .args([
            "audit",
            "audited",
            "--verdict",
            "approved",
            "--body",
            "clean",
        ])
        .assert()
        .success();

    let status = json_stdout(repo.arc(&repo.root).args(["status", "audited", "--json"]));
    assert_eq!(status["debt_outstanding"], false);
    assert_eq!(status["audit_verdicts"][0]["actor"], "Reviewer");
    assert_eq!(status["audit_verdicts"][0]["verdict"], "approved");
    // The shipped verdict is untouched: it is still the author's, on a patchset.
    assert_eq!(status["verdict"]["actor"], "Solo");
    assert!(status["verdict"]["patchset_id"].is_string());

    let remaining = stdout(repo.arc(&repo.root).args(["query", "--debt"]));
    assert!(!remaining.contains("audited"), "{remaining}");
}

/// The audit event is refused before integration, so it cannot be used to
/// pre-empt the review it is meant to follow.
#[test]
fn audit_is_refused_while_the_change_is_open() {
    let repo = repo_forbidding_self_approval();
    self_approved_change(&repo, "tooearly");
    repo.arc(&repo.root)
        .args(["audit", "tooearly", "--verdict", "approved"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("not closed"));
}

#[test]
fn audit_findings_are_recorded_and_kept_out_of_the_shipped_findings() {
    let repo = repo_forbidding_self_approval();
    self_approved_change(&repo, "withfindings");
    repo.arc(&repo.root)
        .args(["integrate", "withfindings", "--debt", "quota"])
        .assert()
        .success();

    let findings = json_file_bytes(&serde_json::json!([{
        "blocking": true,
        "severity": "major",
        "summary": "missed edge case"
    }]));
    let path = repo.home.join("audit-findings.json");
    fs::write(&path, findings).unwrap();

    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Reviewer")
        .args([
            "audit",
            "withfindings",
            "--verdict",
            "changes-requested",
            "--findings-json",
            path.to_str().unwrap(),
        ])
        .assert()
        .success();

    let status = json_stdout(
        repo.arc(&repo.root)
            .args(["status", "withfindings", "--json"]),
    );
    assert!(
        status["findings"].as_array().unwrap().is_empty(),
        "audit findings must not join the shipped findings: {}",
        status["findings"]
    );
    let log = stdout(repo.arc(&repo.root).args(["log", "withfindings"]));
    assert!(log.contains("audit-verdict-recorded"), "{log}");
}

/// The failure the review map exists to catch: a genuine independent reviewer
/// participated, approved an early patchset, and never saw what shipped. Any
/// identity comparison reads clean here; coverage does not.
#[test]
fn review_map_names_the_reviewer_that_never_saw_the_final_patchset() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "drifted"]));
    let worktree = repo.home.join(".worktrees").join("repo-drifted");

    repo.commit(&worktree, "a.txt", "a\n", "feat: first");
    stdout(
        repo.arc(&worktree)
            .env("ARC_ACTOR", "Author")
            .args(["snapshot", "drifted"]),
    );
    repo.arc(&worktree)
        .env("ARC_ACTOR", "Reviewer")
        .args(["review", "drifted", "--verdict", "approved"])
        .assert()
        .success();

    // Corrections land after the review, and nobody looks again.
    repo.commit(&worktree, "b.txt", "b\n", "fix: correction");
    stdout(
        repo.arc(&worktree)
            .env("ARC_ACTOR", "Author")
            .args(["snapshot", "drifted"]),
    );

    let status = json_stdout(repo.arc(&repo.root).args(["status", "drifted", "--json"]));
    let row = status["review_map"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["reviewer"] == "Reviewer")
        .expect("reviewer row");
    assert_eq!(row["covers_final"], false);
    assert_eq!(row["last_patchset"], "ps-01");

    let advisories = status["advisories"].as_array().unwrap();
    assert!(
        advisories.iter().any(|advisory| {
            advisory["code"] == "reviewer-behind-final-patchset"
                && advisory["detail"]
                    .as_str()
                    .unwrap()
                    .contains("Reviewer last saw ps-01")
        }),
        "{advisories:?}"
    );

    // Advisory only: thin coverage never becomes a blocker.
    let check = json_stdout_any_status(repo.arc(&repo.root).args(["check", "drifted", "--json"]));
    assert_eq!(check["schema"], "arc-check/4", "{check}");
    assert!(check["advisories"]
        .as_array()
        .unwrap()
        .iter()
        .any(|advisory| advisory["detail"].as_str().unwrap().contains("ps-01")));
    let text = stdout_any_status(repo.arc(&repo.root).args(["check", "drifted"]));
    assert!(text.contains("Advisories (never blocking):"), "{text}");
}

#[test]
fn review_map_attributes_findings_to_their_recorded_subject() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "attributed-findings"]));
    let worktree = repo
        .home
        .join(".worktrees")
        .join("repo-attributed-findings");
    repo.commit(&worktree, "work.txt", "work\n", "feat: work");
    stdout(
        repo.arc(&worktree)
            .env("ARC_ACTOR", "Author")
            .args(["snapshot", "attributed-findings"]),
    );
    let path = repo.home.join("attributed-findings.json");
    fs::write(
        &path,
        json_file_bytes(&serde_json::json!([{
            "blocking": false,
            "severity": "minor",
            "summary": "inline observation"
        }])),
    )
    .unwrap();
    repo.arc(&worktree)
        .env("ARC_ACTOR", "Lead")
        .args([
            "review",
            "attributed-findings",
            "--on-behalf-of",
            "Reviewer",
            "--verdict",
            "approved",
            "--findings-json",
            path.to_str().unwrap(),
        ])
        .assert()
        .success();
    repo.arc(&worktree)
        .env("ARC_ACTOR", "Lead")
        .args([
            "finding",
            "attributed-findings",
            "--on-behalf-of",
            "Reviewer",
            "--summary",
            "standalone observation",
            "--severity",
            "minor",
        ])
        .assert()
        .success();

    let status =
        json_stdout(
            repo.arc(&repo.root)
                .args(["status", "attributed-findings", "--json"]),
        );
    let rows = status["review_map"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["reviewer"], "Reviewer");
    assert_eq!(rows[0]["verdicts"], 1);
    assert_eq!(rows[0]["findings"], 2);
}

/// A reviewer indistinguishable from the author is reported as unknown
/// attribution, not silently counted as either independent or self-review.
#[test]
fn unattributed_reviewer_is_reported_as_unknown_not_as_independence() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "bare"]));
    let worktree = repo.home.join(".worktrees").join("repo-bare");
    repo.commit(&worktree, "a.txt", "a\n", "feat: work");
    stdout(
        repo.arc(&worktree)
            .env("ARC_ACTOR", "Solo")
            .args(["snapshot", "bare"]),
    );
    repo.arc(&worktree)
        .env("ARC_ACTOR", "Solo")
        .args(["review", "bare", "--verdict", "approved"])
        .assert()
        .success();

    let status = json_stdout(repo.arc(&repo.root).args(["status", "bare", "--json"]));
    let row = &status["review_map"][0];
    assert_eq!(row["reviewer"], "Solo");
    assert_eq!(row["covers_final"], true);
    assert_eq!(row["is_author"], true);
    assert_eq!(row["attribution_unknown"], true);
    let advisories = status["advisories"].as_array().unwrap();
    assert!(
        advisories.iter().any(|advisory| {
            advisory["code"] == "reviewer-attribution-unknown"
                && advisory["detail"]
                    .as_str()
                    .unwrap()
                    .contains("distinguishable")
        }),
        "{advisories:?}"
    );
}

/// `--dry-run` promises to write nothing, and a debt declaration is a write:
/// the plan shows the debt it would declare and leaves the change without one.
#[test]
fn dry_run_integrate_declares_no_debt() {
    let repo = repo_forbidding_self_approval();
    self_approved_change(&repo, "dry");
    repo.arc(&repo.root)
        .args(["integrate", "dry", "--dry-run", "--debt", "quota"])
        .assert()
        .success()
        .stdout(predicates::str::contains("would declare debt"));
    let status = json_stdout(repo.arc(&repo.root).args(["status", "dry", "--json"]));
    assert_eq!(status["debt_outstanding"], false);
    assert!(status["debt"].is_null(), "{}", status["debt"]);
}

/// The waiver expires the way an approval expires.
///
/// A debt declared for one patchset must not excuse a self-approval on the
/// next one; otherwise a single declaration disables the policy for the rest
/// of the change's life, and nothing about the second integration looks wrong.
#[test]
fn debt_stops_waiving_once_a_new_patchset_lands() {
    let repo = repo_forbidding_self_approval();
    let worktree = self_approved_change(&repo, "expiring");
    repo.arc(&worktree)
        .args(["debt", "expiring", "--reason", "no reviewer"])
        .assert()
        .success()
        .stdout(predicates::str::contains("declared for ps-01"));
    repo.arc(&worktree)
        .args(["check", "expiring"])
        .assert()
        .code(0);

    // New work lands and is self-approved again. The old waiver is spent.
    repo.commit(&worktree, "more.txt", "more\n", "feat: more");
    stdout(
        repo.arc(&worktree)
            .env("ARC_ACTOR", "Solo")
            .args(["snapshot", "expiring"]),
    );
    repo.arc(&worktree)
        .env("ARC_ACTOR", "Solo")
        .args(["review", "expiring", "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&worktree)
        .args(["check", "expiring"])
        .assert()
        .code(3)
        .stdout(predicates::str::contains("self-approval"));

    // Re-declaring against the new patchset is a deliberate act, and works.
    repo.arc(&worktree)
        .args(["debt", "expiring", "--reason", "still no reviewer"])
        .assert()
        .success()
        .stdout(predicates::str::contains("declared for ps-02"));
    repo.arc(&worktree)
        .args(["check", "expiring"])
        .assert()
        .code(0);
}

/// A debt discovered after integration records the obligation without
/// retroactively waiving anything.
#[test]
fn debt_declared_after_integration_carries_no_patchset() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "afterwards"]));
    complete_change(&repo, "afterwards");
    repo.arc(&repo.root)
        .args(["debt", "afterwards", "--reason", "found later"])
        .assert()
        .success();
    let status = json_stdout(
        repo.arc(&repo.root)
            .args(["status", "afterwards", "--json"]),
    );
    assert_eq!(status["debt_outstanding"], true);
    assert!(
        status["debt"]["patchset_id"].is_null(),
        "{}",
        status["debt"]
    );
}

/// The queue a session returns to when a reviewer becomes available. The
/// obligation belongs to an integrated change, so it must survive the closure
/// filter every other bucket applies.
#[test]
fn outstanding_debt_appears_in_the_inbox_and_catchup_after_closure() {
    let repo = repo_forbidding_self_approval();
    self_approved_change(&repo, "queued");
    repo.arc(&repo.root)
        .args(["integrate", "queued", "--debt", "quota exhausted"])
        .assert()
        .success();

    let inbox = json_stdout(repo.arc(&repo.root).args(["inbox", "--json"]));
    assert_eq!(inbox["schema"], "arc-inbox/11");
    let owed = inbox["debt-owed"].as_array().unwrap();
    assert_eq!(owed.len(), 1, "{owed:?}");
    assert_eq!(owed[0]["next_actor"], "reviewer");

    let status = json_stdout(repo.arc(&repo.root).args(["status", "queued", "--json"]));
    assert_eq!(status["schema"], "arc-status/27");
    assert!(status["debt"]["production"].is_object());
    assert_eq!(owed[0]["debt"], status["debt"]);
    for field in ["production", "missing", "coverage", "ineligible"] {
        assert_eq!(
            owed[0].get(format!("debt_{field}")),
            status["debt"].get(field)
        );
    }
    assert_eq!(
        owed[0]["debt_importance"],
        status["debt"]["importance"]["rank"]
    );
    assert_eq!(
        owed[0]["debt_importance_source"],
        status["debt"]["importance"]["source"]
    );
    let catchup = json_stdout(repo.arc(&repo.root).args(["catchup", "--json"]));
    assert_eq!(catchup["schema"], "arc-catchup/12");
    assert_eq!(catchup["ledger"]["debt-owed"][0]["debt"], status["debt"]);

    let text = stdout(repo.arc(&repo.root).args(["inbox"]));
    assert!(text.contains("## debt-owed"), "{text}");

    let filtered = json_stdout(repo.arc(&repo.root).args([
        "inbox",
        "--assigned-to",
        "somebody-else",
        "--json",
    ]));
    assert!(
        filtered["debt-owed"].as_array().unwrap().is_empty(),
        "{}",
        filtered["debt-owed"]
    );

    let catchup = stdout(repo.arc(&repo.root).args(["catchup"]));
    assert!(catchup.contains("debt-owed (1):"), "{catchup}");
    assert!(catchup.contains("1 outstanding"), "{catchup}");
    assert!(catchup.contains("surfaces (1): work.txt"), "{catchup}");
    assert!(catchup.contains("review subject: `ps-01`"), "{catchup}");
    assert!(catchup.contains("arc audit"), "{catchup}");

    // Discharging it empties the queue.
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Reviewer")
        .args(["audit", "queued", "--verdict", "approved"])
        .assert()
        .success();
    let inbox = json_stdout(repo.arc(&repo.root).args(["inbox", "--json"]));
    assert!(inbox["debt-owed"].as_array().unwrap().is_empty());
}

#[test]
fn doctor_reports_an_undischarged_obligation() {
    let repo = repo_forbidding_self_approval();
    self_approved_change(&repo, "unaudited");
    repo.arc(&repo.root)
        .args(["integrate", "unaudited", "--debt", "no reviewer"])
        .assert()
        .success();
    let report = json_stdout(repo.arc(&repo.root).args(["doctor", "--json"]));
    assert_eq!(report["schema"], "arc-doctor/6", "{report}");
    let codes: Vec<&str> = report["advice"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["code"].as_str().unwrap())
        .collect();
    assert!(codes.contains(&"debt-outstanding"), "{codes:?}");
}

#[test]
fn catchup_and_doctor_aggregate_outstanding_debt() {
    let repo = Repo::new();
    for index in 1..=10 {
        integrated_debt(
            &repo,
            &format!("summary-{index}"),
            &format!("surface-{index}.rs"),
            &format!("surface {index}\n"),
            &format!("reason {index}"),
        );
    }

    let catchup = stdout(repo.arc(&repo.root).args(["catchup"]));
    assert_eq!(
        catchup
            .lines()
            .filter(|line| line.starts_with("debt-owed ("))
            .count(),
        1,
        "{catchup}"
    );
    assert!(catchup.contains("10 outstanding"), "{catchup}");
    assert!(catchup.contains("oldest"), "{catchup}");
    assert!(catchup.contains("surfaces (10)"), "{catchup}");
    assert!(!catchup.contains("reason 1"), "{catchup}");

    let report = json_stdout(repo.arc(&repo.root).args(["doctor", "--json"]));
    let debts = report["advice"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|finding| finding["code"] == "debt-outstanding")
        .collect::<Vec<_>>();
    assert_eq!(debts.len(), 1, "{report}");
    assert!(debts[0]["detail"]
        .as_str()
        .unwrap()
        .contains("10 outstanding"));
}

#[test]
fn debt_summary_threshold_is_strict_and_opt_in() {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/policy.toml"),
        "[policy]\ndebt_count_threshold = 5\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/policy.toml"]);
    git(&repo.root, &["commit", "-m", "policy"]);

    for index in 1..=5 {
        integrated_debt(
            &repo,
            &format!("threshold-{index}"),
            &format!("threshold-{index}.rs"),
            &format!("threshold {index}\n"),
            "threshold debt",
        );
    }
    let at_limit = stdout(repo.arc(&repo.root).args(["catchup"]));
    assert!(!at_limit.contains("priority: advisory"), "{at_limit}");
    let at_limit_doctor = json_stdout(repo.arc(&repo.root).args(["doctor", "--json"]));
    assert!(!at_limit_doctor.to_string().contains("priority: advisory"));

    integrated_debt(
        &repo,
        "threshold-6",
        "threshold-6.rs",
        "threshold 6\n",
        "threshold debt",
    );
    let over_limit = stdout(repo.arc(&repo.root).args(["catchup"]));
    assert!(over_limit.contains("priority: advisory"), "{over_limit}");
    let over_limit_doctor = json_stdout(repo.arc(&repo.root).args(["doctor", "--json"]));
    assert!(over_limit_doctor.to_string().contains("priority: advisory"));
    fs::write(
        repo.root.join(".arc/policy.toml"),
        "[policy]\ndebt_count_threshold = 10\n",
    )
    .unwrap();
    let local_limit = stdout(repo.arc(&repo.root).args(["catchup"]));
    assert!(!local_limit.contains("priority: advisory"), "{local_limit}");

    let no_threshold = Repo::new();
    integrated_debt(
        &no_threshold,
        "no-threshold",
        "no-threshold.rs",
        "no threshold\n",
        "ordinary debt",
    );
    let ordinary = stdout(no_threshold.arc(&no_threshold.root).args(["catchup"]));
    assert!(!ordinary.contains("priority: advisory"), "{ordinary}");

    let age_threshold = Repo::new();
    fs::create_dir_all(age_threshold.root.join(".arc")).unwrap();
    fs::write(
        age_threshold.root.join(".arc/policy.toml"),
        "[policy]\ndebt_age_threshold_seconds = 5\n",
    )
    .unwrap();
    git(&age_threshold.root, &["add", ".arc/policy.toml"]);
    git(&age_threshold.root, &["commit", "-m", "policy"]);
    let aged = integrated_debt(
        &age_threshold,
        "age-threshold",
        "age-threshold.rs",
        "aged\n",
        "aged debt",
    );
    // Integration writes the typed record; the untyped one is only what
    // earlier builds left behind.
    age_event(&age_threshold, &aged, "debt-declared", 10);
    let over_age = stdout(age_threshold.arc(&age_threshold.root).args(["catchup"]));
    assert!(over_age.contains("priority: advisory"), "{over_age}");
}

#[test]
fn touched_debt_is_named_on_check_and_catchup_only_for_intersecting_diffs() {
    let repo = Repo::new();
    let debt = integrated_debt(
        &repo,
        "debt-source",
        "shared.rs",
        "source\n",
        "deferred shared invariant",
    );

    let touched = opened_change_id(&stdout(
        repo.arc(&repo.root).args(["begin", "touches-debt"]),
    ));
    let touched_worktree = repo.home.join(".worktrees/repo-touches-debt");
    repo.commit(
        &touched_worktree,
        "shared.rs",
        "source\ncandidate\n",
        "feat: touches debt",
    );
    stdout(
        repo.arc(&touched_worktree)
            .args(["snapshot", "touches-debt"]),
    );
    let touched_check =
        stdout_any_status(repo.arc(&touched_worktree).args(["check", "touches-debt"]));
    assert!(touched_check.contains(&touched), "{touched_check}");
    assert!(
        touched_check.contains("deferred shared invariant"),
        "{touched_check}"
    );
    assert!(touched_check.contains(&debt), "{touched_check}");

    let untouched = opened_change_id(&stdout(repo.arc(&repo.root).args(["begin", "untouched"])));
    let untouched_worktree = repo.home.join(".worktrees/repo-untouched");
    repo.commit(
        &untouched_worktree,
        "other.rs",
        "unrelated\n",
        "feat: untouched",
    );
    stdout(
        repo.arc(&untouched_worktree)
            .args(["snapshot", "untouched"]),
    );
    let untouched_check =
        stdout_any_status(repo.arc(&untouched_worktree).args(["check", "untouched"]));
    assert!(
        untouched_check.contains("1 outstanding"),
        "{untouched_check}"
    );
    assert!(
        !untouched_check.contains("deferred shared invariant"),
        "{untouched_check}"
    );
    assert!(!untouched_check.contains(&debt), "{untouched_check}");

    let catchup = stdout(repo.arc(&repo.root).args(["catchup"]));
    assert!(catchup.contains(&format!("debt {debt}")), "{catchup}");
    assert!(catchup.contains("deferred shared invariant"), "{catchup}");
    let untouched_line = catchup
        .lines()
        .position(|line| line.contains(&untouched))
        .expect("untouched change should be listed");
    assert!(!catchup
        .lines()
        .skip(untouched_line)
        .take(2)
        .any(|line| line.contains("deferred shared invariant")));
}

/// Audit findings must be readable, or an audit that raises them is
/// write-only. They stay out of the shipped set and are reachable by name.
#[test]
fn audit_findings_are_listed_separately_and_pointed_at() {
    let repo = repo_forbidding_self_approval();
    self_approved_change(&repo, "readable");
    repo.arc(&repo.root)
        .args(["integrate", "readable", "--debt", "quota"])
        .assert()
        .success();
    let path = repo.home.join("f.json");
    fs::write(
        &path,
        json_file_bytes(&serde_json::json!([{
            "blocking": true, "severity": "major", "summary": "missed edge case"
        }])),
    )
    .unwrap();
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Reviewer")
        .args([
            "audit",
            "readable",
            "--verdict",
            "changes-requested",
            "--findings-json",
            path.to_str().unwrap(),
        ])
        .assert()
        .success();

    // The shipped list stays clean but says where the others are.
    let shipped = stdout(repo.arc(&repo.root).args(["findings", "readable"]));
    assert!(!shipped.contains("missed edge case"), "{shipped}");
    assert!(shipped.contains("--audit"), "{shipped}");

    let audit = stdout(
        repo.arc(&repo.root)
            .args(["findings", "readable", "--audit"]),
    );
    assert!(audit.contains("missed edge case"), "{audit}");

    let json = json_stdout(
        repo.arc(&repo.root)
            .args(["findings", "readable", "--audit", "--format", "json"]),
    );
    assert_eq!(json["audit"], true);
    assert_eq!(json["findings"].as_array().unwrap().len(), 1);

    let finding_id = json["findings"][0]["id"].as_str().unwrap();
    repo.arc(&repo.root)
        .args([
            "reply",
            "readable",
            finding_id,
            "--body",
            "tracked in the repair change",
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "resolve", "readable", finding_id, "--status", "resolved", "--commit", "HEAD",
        ])
        .assert()
        .success();

    let resolved = json_stdout(
        repo.arc(&repo.root)
            .args(["findings", "readable", "--audit", "--format", "json"]),
    );
    assert_eq!(
        resolved["findings"][0]["replies"].as_array().unwrap().len(),
        1
    );
    assert_eq!(
        resolved["findings"][0]["dispositions"][0]["status"],
        "resolved"
    );
    let log = stdout(repo.arc(&repo.root).args(["log", "readable"]));
    assert!(log.contains("audit-disposition-recorded"), "{log}");
}

#[test]
fn a_finding_left_open_at_ship_takes_a_disposition_after_integration() {
    let repo = repo_forbidding_self_approval();
    let finding_id = finding_left_open_at_ship(&repo, "shipped-finding");

    repo.arc(&repo.root)
        .args([
            "resolve",
            "shipped-finding",
            &finding_id,
            "--status",
            "resolved",
            "--commit",
            "HEAD",
        ])
        .assert()
        .success();

    // What shipped stays as it shipped; the later disposition sits beside it.
    let json =
        json_stdout(
            repo.arc(&repo.root)
                .args(["findings", "shipped-finding", "--format", "json"]),
        );
    assert_eq!(json["schema"], "arc-findings/3");
    let finding = &json["findings"][0];
    assert_eq!(finding["dispositions"].as_array().unwrap().len(), 0);
    assert_eq!(finding["after_integration"][0]["status"], "resolved");
    assert!(finding["after_integration"][0]["commit"].is_string());

    let text = stdout(repo.arc(&repo.root).args(["findings", "shipped-finding"]));
    assert!(
        text.contains("open at ship; resolved after integration"),
        "{text}"
    );
    let review = stdout(repo.arc(&repo.root).args(["review", "shipped-finding"]));
    assert!(
        review.contains("open at ship; resolved after integration"),
        "{review}"
    );
    let log = stdout(repo.arc(&repo.root).args(["log", "shipped-finding"]));
    assert!(
        log.contains("post-integration-disposition-recorded"),
        "{log}"
    );
    // A finding filed on its own belongs to no verdict, so the review view's
    // open findings are where its later disposition has to show.
    let review_json =
        json_stdout(
            repo.arc(&repo.root)
                .args(["review", "shipped-finding", "--json"]),
        );
    assert_eq!(review_json["schema"], "arc-review/5");
    let open = &review_json["open_findings"][0];
    assert_eq!(open["id"], finding_id.as_str());
    assert_eq!(open["after_integration"][0]["status"], "resolved");
}

#[test]
fn sarif_hides_a_shipped_finding_only_once_a_later_disposition_releases_it() {
    let repo = repo_forbidding_self_approval();
    let finding_id = finding_left_open_at_ship(&repo, "sarif-later");
    let reported = |repo: &Repo| -> bool {
        let sarif = json_stdout(repo.arc(&repo.root).args([
            "findings",
            "sarif-later",
            "--format",
            "sarif",
        ]));
        sarif["runs"][0]["results"]
            .as_array()
            .unwrap()
            .iter()
            .any(|result| result["ruleId"] == finding_id.as_str())
    };
    assert!(reported(&repo));

    for status in ["still-open", "disputed"] {
        repo.arc(&repo.root)
            .args(["resolve", "sarif-later", &finding_id, "--status", status])
            .assert()
            .success();
        assert!(reported(&repo), "a later {status} still leaves it open");
    }
    repo.arc(&repo.root)
        .args([
            "resolve",
            "sarif-later",
            &finding_id,
            "--status",
            "resolved",
        ])
        .assert()
        .success();
    assert!(!reported(&repo));
}

#[test]
fn sarif_keeps_a_finding_its_own_history_leaves_unresolved() {
    let repo = repo_forbidding_self_approval();
    let worktree = self_approved_change(&repo, "sarif-own");
    let still_open = file_minor_finding(&repo, &worktree, "sarif-own", "marked still-open");
    let disputed = file_minor_finding(&repo, &worktree, "sarif-own", "marked disputed");
    let resolved = file_minor_finding(&repo, &worktree, "sarif-own", "resolved before integration");
    for (finding, status) in [
        (&still_open, "still-open"),
        (&disputed, "disputed"),
        (&resolved, "resolved"),
    ] {
        repo.arc(&repo.root)
            .args(["resolve", "sarif-own", finding, "--status", status])
            .assert()
            .success();
    }
    let assert_reported = |when: &str| {
        let reported = sarif_rule_ids(&repo, "sarif-own", false);
        assert!(
            reported.contains(&still_open),
            "still-open {when}: {reported:?}"
        );
        assert!(
            reported.contains(&disputed),
            "disputed {when}: {reported:?}"
        );
        assert!(
            !reported.contains(&resolved),
            "resolved {when}: {reported:?}"
        );
    };
    assert_reported("on the open change");
    repo.arc(&repo.root)
        .args(["integrate", "sarif-own", "--debt", "quota"])
        .assert()
        .success();
    assert_reported("after it shipped");
}

#[test]
fn sarif_keeps_an_audit_finding_its_dispositions_leave_unresolved() {
    let repo = repo_forbidding_self_approval();
    self_approved_change(&repo, "sarif-audit");
    repo.arc(&repo.root)
        .args(["integrate", "sarif-audit", "--debt", "quota"])
        .assert()
        .success();
    let path = repo.home.join("audit-findings.json");
    fs::write(
        &path,
        json_file_bytes(&serde_json::json!([
            { "severity": "minor", "summary": "marked still-open" },
            { "severity": "minor", "summary": "marked disputed" },
            { "severity": "minor", "summary": "resolved" },
        ])),
    )
    .unwrap();
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Reviewer")
        .args([
            "audit",
            "sarif-audit",
            "--verdict",
            "changes-requested",
            "--findings-json",
            path.to_str().unwrap(),
        ])
        .assert()
        .success();
    let listed = json_stdout(repo.arc(&repo.root).args([
        "findings",
        "sarif-audit",
        "--audit",
        "--format",
        "json",
    ]));
    let id_of = |summary: &str| -> String {
        listed["findings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|finding| finding["summary"] == summary)
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let still_open = id_of("marked still-open");
    let disputed = id_of("marked disputed");
    let resolved = id_of("resolved");
    for (finding, status) in [
        (&still_open, "still-open"),
        (&disputed, "disputed"),
        (&resolved, "resolved"),
    ] {
        repo.arc(&repo.root)
            .args(["resolve", "sarif-audit", finding, "--status", status])
            .assert()
            .success();
    }

    let reported = sarif_rule_ids(&repo, "sarif-audit", true);
    assert!(reported.contains(&still_open), "{reported:?}");
    assert!(reported.contains(&disputed), "{reported:?}");
    assert!(!reported.contains(&resolved), "{reported:?}");
}

#[test]
fn review_lists_every_finding_that_shipped_unresolved_with_its_later_history() {
    let repo = repo_forbidding_self_approval();
    let worktree = self_approved_change(&repo, "review-unresolved");
    let change = "review-unresolved";
    let still_open = file_minor_finding(&repo, &worktree, change, "marked still-open");
    let disputed = file_minor_finding(&repo, &worktree, change, "marked disputed");
    let accepted = file_minor_finding(&repo, &worktree, change, "accepted before integration");
    for (finding, status) in [
        (&still_open, "still-open"),
        (&disputed, "disputed"),
        (&accepted, "accepted-risk"),
    ] {
        repo.arc(&repo.root)
            .args(["resolve", change, finding, "--status", status])
            .assert()
            .success();
    }
    repo.arc(&repo.root)
        .args(["integrate", change, "--debt", "quota"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["resolve", change, &still_open, "--status", "resolved"])
        .assert()
        .success();

    let review = json_stdout(repo.arc(&repo.root).args(["review", change, "--json"]));
    assert_eq!(review["schema"], "arc-review/5");
    let listed = review["open_findings"].as_array().unwrap();
    let entry = |id: &str| listed.iter().find(|finding| finding["id"] == id);
    let still_open_entry = entry(&still_open).expect("a still-open finding shipped unresolved");
    assert_eq!(still_open_entry["status"], "stillopen");
    assert_eq!(
        still_open_entry["after_integration"][0]["status"],
        "resolved"
    );
    let disputed_entry = entry(&disputed).expect("a disputed finding shipped unresolved");
    assert_eq!(disputed_entry["status"], "disputed");
    assert!(disputed_entry.get("after_integration").is_none());
    assert!(entry(&accepted).is_none(), "{listed:?}");

    let text = stdout(repo.arc(&repo.root).args(["review", change]));
    assert!(
        text.contains("stillopen at ship; resolved after integration"),
        "{text}"
    );
}

#[test]
fn diff_findings_keep_a_finding_its_dispositions_leave_unresolved() {
    let repo = repo_forbidding_self_approval();
    let worktree = self_approved_change(&repo, "diff-unresolved");
    let change = "diff-unresolved";
    let still_open = file_minor_finding(&repo, &worktree, change, "marked still-open");
    let resolved = file_minor_finding(&repo, &worktree, change, "resolved before integration");
    for (finding, status) in [(&still_open, "still-open"), (&resolved, "resolved")] {
        repo.arc(&repo.root)
            .args(["resolve", change, finding, "--status", status])
            .assert()
            .success();
    }

    let diff = stdout(repo.arc(&repo.root).args(["diff", change, "--findings"]));
    assert!(diff.contains("marked still-open"), "{diff}");
    assert!(!diff.contains("resolved before integration"), "{diff}");
}

/// The rule IDs `arc findings --format sarif` reports, which are finding IDs.
fn sarif_rule_ids(repo: &Repo, change: &str, audit: bool) -> Vec<String> {
    let mut args = vec!["findings", change, "--format", "sarif"];
    if audit {
        args.push("--audit");
    }
    let sarif = json_stdout(repo.arc(&repo.root).args(args));
    sarif["runs"][0]["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|result| result["ruleId"].as_str().unwrap().to_string())
        .collect()
}

/// File a minor standalone finding and return its ID.
fn file_minor_finding(repo: &Repo, worktree: &Path, change: &str, summary: &str) -> String {
    stdout(repo.arc(worktree).args([
        "finding",
        change,
        "--summary",
        summary,
        "--severity",
        "minor",
    ]))
    .lines()
    .find_map(|line| line.strip_prefix("finding: "))
    .unwrap()
    .to_string()
}

#[test]
fn import_refuses_a_post_integration_disposition_its_change_could_not_take() {
    let source = repo_forbidding_self_approval();
    let worktree = self_approved_change(&source, "crafted");
    let file = |summary: &str| -> String {
        stdout(source.arc(&worktree).args([
            "finding",
            "crafted",
            "--summary",
            summary,
            "--severity",
            "minor",
        ]))
        .lines()
        .find_map(|line| line.strip_prefix("finding: "))
        .unwrap()
        .to_string()
    };
    let open_id = file("left open at ship");
    let released_id = file("accepted at ship");
    source
        .arc(&source.root)
        .args([
            "resolve",
            "crafted",
            &released_id,
            "--status",
            "accepted-risk",
        ])
        .assert()
        .success();
    source
        .arc(&source.root)
        .args(["integrate", "crafted", "--debt", "quota"])
        .assert()
        .success();
    source
        .arc(&source.root)
        .args(["resolve", "crafted", &open_id, "--status", "resolved"])
        .assert()
        .success();
    source
        .arc(&source.root)
        .env("ARC_ACTOR", "Reviewer")
        .args(["audit", "crafted", "--verdict", "comment-only"])
        .assert()
        .success();
    let bundle_path = source.home.join("crafted.json");
    source
        .arc(&source.root)
        .args([
            "export",
            "crafted",
            "--output",
            bundle_path.to_str().unwrap(),
        ])
        .assert()
        .success();
    let bundle: serde_json::Value =
        serde_json::from_slice(&fs::read(&bundle_path).unwrap()).unwrap();
    let change_id = bundle["change_id"].as_str().unwrap().to_string();
    let import = |name: &str, bundle: &serde_json::Value| {
        let path = source.home.join(name);
        fs::write(&path, json_file_bytes(bundle)).unwrap();
        let destination = Repo::new();
        deliver_git_objects(&source, &destination);
        let assert = destination
            .arc(&destination.root)
            .args(["import", path.to_str().unwrap()])
            .assert();
        (destination, assert)
    };

    // Untampered, the history imports: each refusal below is the tampering.
    let (_, assert) = import("untampered.json", &bundle);
    assert.success();

    let mut released = bundle.clone();
    released["events"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|event| event["event_type"] == "post-integration-disposition-recorded")
        .unwrap()["finding_id"] = serde_json::json!(released_id);
    refresh_bundle_checksum(&mut released);
    let (destination, assert) = import("released.json", &released);
    // Release eligibility is receiver-specific, not a replay constraint.
    // A post-integration record can refer to a finding another receiver
    // considered released; its permission is assessed in that receiver's view.
    assert.success();
    stdout(
        destination
            .arc(&destination.root)
            .args(["show", &change_id, "--json"]),
    );

    let mut unknown = released.clone();
    unknown["events"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|event| event["event_type"] == "post-integration-disposition-recorded")
        .unwrap()["finding_id"] = serde_json::json!("unknown-finding");
    refresh_bundle_checksum(&mut unknown);
    let (destination, assert) = import("unknown.json", &unknown);
    assert
        .failure()
        .stderr(predicates::str::contains("references unknown finding"));
    assert!(!destination.root.join(".git/arc/imports").exists());

    let unintegrated = |also_dropped: &[&str]| {
        let mut open = bundle.clone();
        open["events"].as_array_mut().unwrap().retain(|event| {
            let event_type = event["event_type"].as_str().unwrap();
            !["change-integrated", "change-closed", "integration-asserted"].contains(&event_type)
                && !also_dropped.contains(&event_type)
        });
        open["event_count"] = serde_json::json!(open["events"].as_array().unwrap().len());
        refresh_bundle_checksum(&mut open);
        open
    };
    let (destination, assert) = import("open.json", &unintegrated(&[]));
    assert
        .failure()
        .stderr(predicates::str::contains("before change"));
    assert!(!destination
        .root
        .join(".git/arc/changes")
        .join(&change_id)
        .exists());

    // Every integrated-only event is held to the same phase, an audit too.
    let (destination, assert) = import(
        "open-audit.json",
        &unintegrated(&["post-integration-disposition-recorded"]),
    );
    assert.failure().stderr(predicates::str::contains(
        "records post-integration work before",
    ));
    assert!(!destination
        .root
        .join(".git/arc/changes")
        .join(&change_id)
        .exists());
}

#[test]
fn a_post_integration_disposition_discharges_no_debt() {
    let repo = repo_forbidding_self_approval();
    let finding_id = finding_left_open_at_ship(&repo, "debt-stays");

    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Reviewer")
        .args(["resolve", "debt-stays", &finding_id, "--status", "obsolete"])
        .assert()
        .success();

    let status = json_stdout(
        repo.arc(&repo.root)
            .args(["status", "debt-stays", "--json"]),
    );
    assert_eq!(status["debt_outstanding"], true);
}

#[test]
fn open_only_events_still_refuse_after_integration() {
    let repo = repo_forbidding_self_approval();
    finding_left_open_at_ship(&repo, "frozen");

    repo.arc(&repo.root)
        .args(["finding", "frozen", "--summary", "raised too late"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("event is open-only"));
}

#[test]
fn a_finding_released_at_ship_takes_no_disposition_after_integration() {
    let repo = repo_forbidding_self_approval();
    let worktree = self_approved_change(&repo, "released");
    let output = stdout(repo.arc(&worktree).args([
        "finding",
        "released",
        "--summary",
        "accepted before integration",
        "--severity",
        "minor",
    ]));
    let finding_id = output
        .lines()
        .find_map(|line| line.strip_prefix("finding: "))
        .unwrap()
        .to_string();
    repo.arc(&repo.root)
        .args([
            "resolve",
            "released",
            &finding_id,
            "--status",
            "accepted-risk",
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["integrate", "released", "--debt", "quota"])
        .assert()
        .success();

    repo.arc(&repo.root)
        .args(["resolve", "released", &finding_id, "--status", "resolved"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("was accepted-risk when change"));
}

/// Claim: `explain` lists a disposition recorded after integration as later
/// knowledge, as `findings` and `show` display it, and the basis read at the
/// integration is unchanged by it. Rejects a later-knowledge slot that omits
/// it.
#[test]
fn explain_lists_a_post_integration_disposition_as_later_knowledge() {
    let repo = repo_forbidding_self_approval();
    let finding_id = finding_left_open_at_ship(&repo, "shipped-finding");
    let explain = |extra: &[&str]| {
        json_stdout(
            repo.arc(&repo.root)
                .args(["explain", "shipped-finding", "--json"])
                .args(extra),
        )
    };
    let before = explain(&[]);
    let integration = before["integration_event_id"].as_str().unwrap().to_string();
    let at_before = explain(&["--at", &integration]);

    repo.arc(&repo.root)
        .args([
            "resolve",
            "shipped-finding",
            &finding_id,
            "--status",
            "obsolete",
        ])
        .assert()
        .success();

    let now = explain(&[]);
    for slot in ["contract", "evaluation", "coverage_at_acceptance"] {
        assert_eq!(now[slot], before[slot], "{slot}");
    }
    let later = now["later_knowledge"]["rows"].as_array().unwrap();
    assert!(
        later
            .iter()
            .any(|row| row["item"] == "post-integration-disposition"
                && row["finding_id"] == finding_id.as_str()
                && row["status"] == "obsolete"
                && row["standing"] == "recorded"),
        "{later:?}"
    );
    let text = stdout(repo.arc(&repo.root).args(["explain", "shipped-finding"]));
    assert!(
        text.contains(&format!(
            "post-integration disposition obsolete on {finding_id}"
        )),
        "{text}"
    );
    assert_eq!(
        explain(&["--at", &integration]),
        at_before,
        "the read at the integration is unchanged"
    );
}

/// A minor finding raised before integration and still open when the change
/// shipped on a declared debt.
fn finding_left_open_at_ship(repo: &Repo, slug: &str) -> String {
    let worktree = self_approved_change(repo, slug);
    let output = stdout(repo.arc(&worktree).args([
        "finding",
        slug,
        "--summary",
        "known before integration",
        "--severity",
        "minor",
    ]));
    let finding_id = output
        .lines()
        .find_map(|line| line.strip_prefix("finding: "))
        .unwrap()
        .to_string();
    repo.arc(&repo.root)
        .args(["integrate", slug, "--debt", "quota"])
        .assert()
        .success();
    finding_id
}

/// Without this the mechanism is decorative: a change ships on a
/// self-approval and then clears its own obligation.
#[test]
fn an_author_cannot_discharge_its_own_debt_by_approving() {
    let repo = repo_forbidding_self_approval();
    self_approved_change(&repo, "selfaudit");
    repo.arc(&repo.root)
        .args(["integrate", "selfaudit", "--debt", "quota"])
        .assert()
        .success();

    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Solo")
        .args(["audit", "selfaudit", "--verdict", "approved"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("discharge its own obligation"))
        // The refusal is also where identity gets taught, so it must name the
        // exact command that records the reviewer who actually looked.
        .stderr(predicates::str::contains("--actor"));

    // The obligation survives the refusal.
    let status = json_stdout(repo.arc(&repo.root).args(["status", "selfaudit", "--json"]));
    assert_eq!(status["debt_outstanding"], true);

    // Raising problems needs no independence.
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Solo")
        .args(["audit", "selfaudit", "--verdict", "changes-requested"])
        .assert()
        .success();

    // And an independent identity can approve.
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Reviewer")
        .args(["audit", "selfaudit", "--verdict", "approved"])
        .assert()
        .success();
    let status = json_stdout(repo.arc(&repo.root).args(["status", "selfaudit", "--json"]));
    assert_eq!(status["debt_outstanding"], false);
}

/// Bundle import must classify audit events as typed so replay validation
/// includes them instead of reporting them as opaque future events.
#[test]
fn audit_events_survive_a_bundle_round_trip() {
    let repo = repo_forbidding_self_approval();
    self_approved_change(&repo, "roundtrip");
    repo.arc(&repo.root)
        .args(["integrate", "roundtrip", "--debt", "quota"])
        .assert()
        .success();
    let bundle = repo.home.join("bundle.json");
    repo.arc(&repo.root)
        .args(["export", "roundtrip", "--output", bundle.to_str().unwrap()])
        .assert()
        .success();

    // Unknown tags are preserved verbatim but excluded from import-time typed
    // replay validation. Same-build loading may still recognize the raw event,
    // so transferred state alone does not prove that import classified it.
    let destination = Repo::new();
    deliver_git_objects(&repo, &destination);
    destination
        .arc(&destination.root)
        .args(["import", bundle.to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicates::str::contains("unknown event type").not());

    // And the obligation itself survives the transfer into derived state.
    let status =
        json_stdout(
            destination
                .arc(&destination.root)
                .args(["status", "roundtrip", "--json"]),
        );
    assert_eq!(status["debt_outstanding"], true);
    assert_eq!(status["debt"]["reason"], "quota");
    assert_eq!(status["debt"]["patchset_id"], "ps-01");
    // A debt written today round-trips as the typed record, not as the
    // untyped one earlier builds wrote.
    let log = stdout(
        destination
            .arc(&destination.root)
            .args(["log", "roundtrip"]),
    );
    assert!(log.contains("debt-declared"), "{log}");
    assert!(!log.contains("audit-debt-declared"), "{log}");
}

/// A debt on an open change is a pending waiver, not owed work: `arc audit`
/// refuses an open change, so queueing one would offer an item that cannot be
/// actioned.
#[test]
fn an_open_change_with_a_debt_is_not_yet_owed_work() {
    let repo = repo_forbidding_self_approval();
    let worktree = self_approved_change(&repo, "pending");
    repo.arc(&worktree)
        .args(["debt", "pending", "--reason", "no reviewer"])
        .assert()
        .success();

    let inbox = json_stdout(repo.arc(&repo.root).args(["inbox", "--json"]));
    assert!(
        inbox["debt-owed"].as_array().unwrap().is_empty(),
        "{}",
        inbox["debt-owed"]
    );
    assert!(stdout(repo.arc(&repo.root).args(["query", "--debt"]))
        .trim()
        .is_empty());

    // The waiver is still visible where it matters: it is why check passes.
    let status = json_stdout(repo.arc(&worktree).args(["status", "pending", "--json"]));
    assert_eq!(status["debt"]["patchset_id"], "ps-01");
    repo.arc(&worktree)
        .args(["check", "pending"])
        .assert()
        .code(0);

    // Once it ships, the obligation becomes actionable.
    repo.arc(&repo.root)
        .args(["integrate", "pending"])
        .assert()
        .success();
    let inbox = json_stdout(repo.arc(&repo.root).args(["inbox", "--json"]));
    assert_eq!(inbox["debt-owed"].as_array().unwrap().len(), 1);
}

/// A change with no verdict at all, so the gate is unmet for want of a review
/// rather than because a reviewer refused.
fn unreviewed_change(repo: &Repo, slug: &str) -> PathBuf {
    stdout(repo.arc(&repo.root).args(["begin", slug]));
    let worktree = repo.home.join(".worktrees").join(format!("repo-{slug}"));
    repo.commit(&worktree, "work.txt", "work\n", "feat: work");
    stdout(
        repo.arc(&worktree)
            .env("ARC_ACTOR", "Solo")
            .args(["snapshot", slug]),
    );
    worktree
}

/// The waiver stands in for a verdict nobody recorded, in the same invocation
/// that declares it. Before this, `integrate --debt` recorded the
/// obligation and refused anyway, so the only way through was to first record a
/// self-approval nobody believed and waive that — a worse record than none.
#[test]
fn a_declared_debt_stands_in_for_a_verdict_nobody_recorded() {
    let repo = repo_forbidding_self_approval();
    let worktree = unreviewed_change(&repo, "unreviewed");

    // Blocked for want of an approval, which is the gate the waiver addresses.
    repo.arc(&worktree)
        .args(["check", "unreviewed"])
        .assert()
        .code(3);

    // One invocation: the merge happens and the obligation is recorded.
    repo.arc(&repo.root)
        .args(["integrate", "unreviewed", "--debt", "no reviewer reachable"])
        .assert()
        .success();

    let status = json_stdout(
        repo.arc(&repo.root)
            .args(["status", "unreviewed", "--json"]),
    );
    assert_eq!(status["debt_outstanding"], true, "{status}");
    assert_eq!(
        status["debt"]["reason"], "no reviewer reachable",
        "{status}"
    );
    // The merge rested on the waiver and the status says so, so a reader cannot
    // mistake it for a change that was independently approved.
    assert_eq!(status["approval_waived_by_debt"], true, "{status}");
}

/// A waiver defers a review nobody has done. It does not overrule one that was
/// done and came back negative: letting the author waive past `changes-requested`
/// would turn the mechanism into a way to ignore review rather than defer it.
#[test]
fn a_declared_debt_does_not_overrule_a_reviewer_who_refused() {
    let repo = repo_forbidding_self_approval();
    let worktree = unreviewed_change(&repo, "refused");

    repo.arc(&worktree)
        .env("ARC_ACTOR", "Reviewer")
        .args([
            "review",
            "refused",
            "--verdict",
            "changes-requested",
            "--cause",
            "executor",
        ])
        .assert()
        .success();

    repo.arc(&repo.root)
        .args(["debt", "refused", "--reason", "shipping anyway"])
        .assert()
        .success();

    // Still blocked: the gate is unmet because someone read this patchset and
    // asked for changes, which is not a missing verdict.
    repo.arc(&worktree)
        .args(["check", "refused"])
        .assert()
        .code(3);
    repo.arc(&repo.root)
        .args(["integrate", "refused"])
        .assert()
        .failure();

    let status = json_stdout(repo.arc(&repo.root).args(["status", "refused", "--json"]));
    // Absent or false — either way the waiver authorized nothing here.
    assert_ne!(status["approval_waived_by_debt"], true, "{status}");
    assert_eq!(status["ready_reason"], "no-valid-approval", "{status}");
}

/// The debt a refused `integrate --debt` recorded is the one its retry
/// reuses: the same judgment twice is one obligation, while a different
/// reason is a different judgment and records its own.
#[test]
fn a_refused_integration_retried_with_the_same_debt_records_it_once() {
    let repo = repo_forbidding_self_approval();
    let worktree = unreviewed_change(&repo, "retried");
    repo.arc(&worktree)
        .env("ARC_ACTOR", "Reviewer")
        .args([
            "review",
            "retried",
            "--verdict",
            "changes-requested",
            "--cause",
            "executor",
        ])
        .assert()
        .success();
    let debts = || {
        stdout(repo.arc(&repo.root).args([
            "events",
            "--change",
            "retried",
            "--type",
            "debt-declared",
        ]))
        .lines()
        .count()
    };

    for _ in 0..2 {
        repo.arc(&repo.root)
            .args(["integrate", "retried", "--debt", "shipping anyway"])
            .assert()
            .code(3);
    }
    assert_eq!(debts(), 1);
    repo.arc(&repo.root)
        .args(["debt", "retried", "--reason", "shipping anyway"])
        .assert()
        .success()
        .stdout(predicates::str::contains("debt already declared for"));
    assert_eq!(debts(), 1);

    repo.arc(&repo.root)
        .args(["integrate", "retried", "--debt", "another reason"])
        .assert()
        .code(3);
    assert_eq!(debts(), 2);
}

/// A waiver binds to the committed head inside its patchset, not only to the
/// patchset label. Moving the branch without snapshotting must stale both the
/// approval and the debt rather than integrating the older revision.
#[test]
fn a_declared_debt_does_not_overrule_a_stale_approval() {
    let repo = repo_forbidding_self_approval();
    let worktree = self_approved_change(&repo, "stale-waiver");
    repo.arc(&repo.root)
        .args([
            "debt",
            "stale-waiver",
            "--reason",
            "review the recorded patchset later",
        ])
        .assert()
        .success();

    repo.commit(
        &worktree,
        "work.txt",
        "moved after snapshot\n",
        "test: move past waived patchset",
    );

    let status = json_stdout(
        repo.arc(&worktree)
            .args(["status", "stale-waiver", "--json"]),
    );
    assert_eq!(status["head_matches_latest_patchset"], false, "{status}");
    assert_ne!(status["approval_waived_by_debt"], true, "{status}");
    assert_eq!(status["ready_reason"], "no-valid-approval", "{status}");
    repo.arc(&worktree)
        .args(["check", "stale-waiver"])
        .assert()
        .code(3);
    repo.arc(&repo.root)
        .args(["integrate", "stale-waiver"])
        .assert()
        .code(3);
}

fn repo_with_danger(paths: &str) -> Repo {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/policy.toml"),
        format!("[policy]\nforbid_self_approval = true\n\n[danger]\npaths = [{paths}]\n"),
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/policy.toml"]);
    git(&repo.root, &["commit", "-m", "policy"]);
    repo
}

/// The integration keeps the danger determination that made its review gate
/// necessary, even after the repository changes its declaration.
#[test]
fn integration_records_and_preserves_its_danger_determination() {
    let repo = repo_with_danger("\"dangerous.txt\"");
    stdout(repo.arc(&repo.root).args(["begin", "dangerous-change"]));
    let worktree = repo.home.join(".worktrees").join("repo-dangerous-change");
    repo.commit(
        &worktree,
        "dangerous.txt",
        "dangerous\n",
        "feat: dangerous change",
    );
    stdout(
        repo.arc(&worktree)
            .env("ARC_ACTOR", "author")
            .args(["snapshot", "dangerous-change"]),
    );
    repo.arc(&worktree)
        .env("ARC_ACTOR", "reviewer")
        .args(["review", "dangerous-change", "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["integrate", "dangerous-change"])
        .assert()
        .success();

    let integrated = stdout(repo.arc(&repo.root).args([
        "events",
        "--change",
        "dangerous-change",
        "--type",
        "change-integrated",
    ]));
    let event: serde_json::Value = serde_json::from_str(integrated.trim()).unwrap();
    assert_eq!(
        event["authorization"]["danger"],
        serde_json::json!({
            "dangerous": true,
            "rule": "declared-path",
            "paths": ["dangerous.txt"]
        }),
        "{event}"
    );

    fs::write(
        repo.root.join(".arc/policy.toml"),
        "[policy]\nforbid_self_approval = true\n\n[danger]\npaths = [\"other.txt\"]\n",
    )
    .unwrap();
    let reread = stdout(repo.arc(&repo.root).args([
        "events",
        "--change",
        "dangerous-change",
        "--type",
        "change-integrated",
    ]));
    let reread: serde_json::Value = serde_json::from_str(reread.trim()).unwrap();
    assert_eq!(
        reread["authorization"]["danger"]["paths"],
        serde_json::json!(["dangerous.txt"]),
        "{reread}"
    );
    let status = json_stdout(
        repo.arc(&repo.root)
            .args(["status", "dangerous-change", "--json"]),
    );
    assert_eq!(
        status["closure"]["authorization"]["danger"]["rule"], "declared-path",
        "{status}"
    );
}

/// A uniform gate over non-uniform risk produces a uniform workaround, used
/// most where it matters least. A change touching nothing the project called
/// dangerous ships on a self-recorded verdict.
#[test]
fn a_change_touching_no_declared_surface_ships_on_a_self_verdict() {
    let repo = repo_with_danger("\"src/store.rs\"");
    stdout(repo.arc(&repo.root).args(["begin", "docs-only"]));
    let worktree = repo.home.join(".worktrees").join("repo-docs-only");
    repo.commit(&worktree, "README.md", "docs\n", "docs: readme");
    stdout(
        repo.arc(&worktree)
            .env("ARC_ACTOR", "Solo")
            .args(["snapshot", "docs-only"]),
    );
    repo.arc(&worktree)
        .env("ARC_ACTOR", "Solo")
        .args(["review", "docs-only", "--verdict", "approved"])
        .assert()
        .success();

    let status = json_stdout(repo.arc(&repo.root).args(["status", "docs-only", "--json"]));
    assert_eq!(status["danger"]["dangerous"], false);
    assert_eq!(status["danger"]["rule"], "untouched");
    assert_eq!(
        status["verdict"]["valid_for_current_head"], true,
        "a self-verdict satisfies the gate off the declared surfaces"
    );
    repo.arc(&repo.root)
        .args(["integrate", "docs-only"])
        .assert()
        .success();
    let event: serde_json::Value = serde_json::from_str(
        stdout(repo.arc(&repo.root).args([
            "events",
            "--change",
            "docs-only",
            "--type",
            "change-integrated",
        ]))
        .trim(),
    )
    .unwrap();
    assert_eq!(
        event["authorization"]["danger"]["dangerous"], false,
        "{event}"
    );
    assert_eq!(
        event["authorization"]["danger"]["rule"], "untouched",
        "{event}"
    );
}

/// On a declared surface the rule still binds, and the advisory names which
/// path put the change in scope.
#[test]
fn a_change_touching_a_declared_surface_still_needs_an_independent_verdict() {
    let repo = repo_with_danger("\"*.rs\"");
    stdout(repo.arc(&repo.root).args(["begin", "touches-core"]));
    let worktree = repo.home.join(".worktrees").join("repo-touches-core");
    repo.commit(&worktree, "store.rs", "core\n", "feat: core");
    stdout(
        repo.arc(&worktree)
            .env("ARC_ACTOR", "Solo")
            .args(["snapshot", "touches-core"]),
    );
    repo.arc(&worktree)
        .env("ARC_ACTOR", "Solo")
        .args(["review", "touches-core", "--verdict", "approved"])
        .assert()
        .success();

    let status = json_stdout(
        repo.arc(&repo.root)
            .args(["status", "touches-core", "--json"]),
    );
    assert_eq!(status["danger"]["dangerous"], true);
    assert_eq!(status["danger"]["rule"], "declared-path");
    assert_eq!(status["danger"]["paths"][0], "store.rs");
    assert_eq!(
        status["verdict"]["valid_for_current_head"], false,
        "a self-approval on a declared surface is still rejected"
    );
}

/// Escalation is one-way: a change may raise itself, and nothing about what
/// it happens to touch lowers it again.
#[test]
fn begin_dangerous_raises_a_change_that_touches_nothing_declared() {
    let repo = repo_with_danger("\"src/store.rs\"");
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "raised", "--dangerous"]),
    );
    let worktree = repo.home.join(".worktrees").join("repo-raised");
    repo.commit(&worktree, "README.md", "docs\n", "docs: readme");
    stdout(
        repo.arc(&worktree)
            .env("ARC_ACTOR", "Solo")
            .args(["snapshot", "raised"]),
    );
    repo.arc(&worktree)
        .env("ARC_ACTOR", "Solo")
        .args(["review", "raised", "--verdict", "approved"])
        .assert()
        .success();

    let status = json_stdout(repo.arc(&repo.root).args(["status", "raised", "--json"]));
    assert_eq!(status["danger"]["rule"], "escalated");
    assert_eq!(
        status["verdict"]["valid_for_current_head"], false,
        "a change that raised itself cannot then self-approve"
    );
}

/// Adopting the feature must be opt-in: a repository that declares no
/// dangerous surfaces keeps the uniform gate it had before.
#[test]
fn an_undeclared_danger_list_keeps_the_uniform_gate() {
    let repo = repo_forbidding_self_approval();
    self_approved_change(&repo, "uniform");
    let status = json_stdout(repo.arc(&repo.root).args(["status", "uniform", "--json"]));
    assert_eq!(status["danger"]["rule"], "not-declared");
    assert_eq!(status["danger"]["dangerous"], true);
    assert_eq!(status["verdict"]["valid_for_current_head"], false);
}

/// A declared literal that names nothing reads as coverage while leaving the
/// surface on a self-verdict. A rename is enough to cause it, and nothing
/// else in the tool would ever say so.
#[test]
fn doctor_reports_a_declared_danger_path_that_matches_nothing() {
    let repo = repo_with_danger("\"gone.rs\", \"*.missing\"");
    let out = repo
        .arc(&repo.root)
        .args(["doctor", "--json"])
        .output()
        .unwrap();
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let problems = report["problems"].as_array().unwrap();
    let hits: Vec<_> = problems
        .iter()
        .filter(|p| p["code"] == "danger-path-matches-nothing")
        .collect();
    assert_eq!(hits.len(), 1, "only literals are checked: {problems:?}");
    assert!(
        hits[0]["detail"].as_str().unwrap().starts_with("gone.rs"),
        "{:?}",
        hits[0]
    );
}

#[test]
fn doctor_checks_uncommitted_local_danger_declarations() {
    let repo = repo_with_danger("\"README.md\"");
    fs::write(
        repo.root.join(".arc/policy.toml"),
        "[danger]\npaths = [\"missing.rs\"]\n",
    )
    .unwrap();
    let report = json_stdout_any_status(repo.arc(&repo.root).args(["doctor", "--json"]));
    assert!(
        report["problems"]
            .as_array()
            .unwrap()
            .iter()
            .any(|problem| problem["code"] == "danger-path-matches-nothing"
                && problem["detail"]
                    .as_str()
                    .unwrap()
                    .starts_with("missing.rs")),
        "{report}"
    );
}

/// Without a declared root the list is open-world, and a file nobody
/// classified matches nothing, looks healthy, and lands on a self-verdict.
/// Both observed misses failed in that direction, so `doctor` refuses a
/// tracked file inside a declared root that carries no classification — and
/// refuses one carrying both, where one of the two claims must be wrong.
#[test]
fn doctor_refuses_a_file_that_is_unclassified_or_classified_twice() {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::create_dir_all(repo.root.join("src")).unwrap();
    fs::write(
        repo.root.join(".arc/policy.toml"),
        "[policy]\nforbid_self_approval = true\n\n[danger]\n\
         paths = [\"src/gate.rs\", \"src/both.rs\"]\n\
         source_roots = [\"src/\"]\n\
         acknowledged_safe = [\"src/view.rs\", \"src/both.rs\"]\n",
    )
    .unwrap();
    for name in ["gate.rs", "view.rs", "both.rs", "stray.rs"] {
        fs::write(repo.root.join("src").join(name), "// file\n").unwrap();
    }
    // A file outside the declared root is not part of the closed world.
    fs::write(repo.root.join("elsewhere.rs"), "// file\n").unwrap();
    git(&repo.root, &["add", "-A"]);
    git(&repo.root, &["commit", "-m", "policy and sources"]);

    let out = repo
        .arc(&repo.root)
        .args(["doctor", "--json"])
        .output()
        .unwrap();
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let problems = report["problems"].as_array().unwrap();

    let unclassified: Vec<_> = problems
        .iter()
        .filter(|p| p["code"] == "danger-unclassified")
        .collect();
    assert_eq!(unclassified.len(), 1, "{problems:?}");
    assert!(
        unclassified[0]["detail"]
            .as_str()
            .unwrap()
            .starts_with("src/stray.rs"),
        "{:?}",
        unclassified[0]
    );

    let conflicts: Vec<_> = problems
        .iter()
        .filter(|p| p["code"] == "danger-classification-conflict")
        .collect();
    assert_eq!(conflicts.len(), 1, "{problems:?}");
    assert!(
        conflicts[0]["detail"]
            .as_str()
            .unwrap()
            .starts_with("src/both.rs"),
        "{:?}",
        conflicts[0]
    );
}

/// `git ls-files` lists the subtree it runs from, under names relative to it,
/// so a scan run from anywhere but the toplevel checks a subset against roots
/// that match nothing — and reports a clean bill of health for a world it
/// never looked at. The failure is silent by construction, so the regression
/// runs `doctor` from a subdirectory rather than asserting the call site.
#[test]
fn classification_is_checked_from_a_subdirectory_too() {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::create_dir_all(repo.root.join("src/commands")).unwrap();
    fs::write(
        repo.root.join(".arc/policy.toml"),
        "[policy]\nforbid_self_approval = true\n\n[danger]\n\
         paths = [\"src/gate.rs\"]\n\
         source_roots = [\"src/\"]\n\
         acknowledged_safe = [\"src/view.rs\"]\n",
    )
    .unwrap();
    for path in ["src/gate.rs", "src/view.rs", "src/stray.rs"] {
        fs::write(repo.root.join(path), "// file\n").unwrap();
    }
    fs::write(repo.root.join("src/commands/deep.rs"), "// file\n").unwrap();
    git(&repo.root, &["add", "-A"]);
    git(&repo.root, &["commit", "-m", "policy and sources"]);

    for dir in [
        repo.root.clone(),
        repo.root.join("src"),
        repo.root.join("src/commands"),
    ] {
        let out = repo.arc(&dir).args(["doctor", "--json"]).output().unwrap();
        let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let unclassified: Vec<&str> = report["problems"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|p| p["code"] == "danger-unclassified")
            .map(|p| p["detail"].as_str().unwrap())
            .collect();
        // The same two unclassified files, wherever the command was run.
        assert_eq!(unclassified.len(), 2, "from {}: {report}", dir.display());
        assert!(
            unclassified
                .iter()
                .any(|detail| detail.starts_with("src/stray.rs")),
            "from {}: {report}",
            dir.display()
        );
        assert!(
            unclassified
                .iter()
                .any(|detail| detail.starts_with("src/commands/deep.rs")),
            "from {}: {report}",
            dir.display()
        );
    }
}

/// Closing the world is opt-in: a project that declares no source root keeps
/// the open-world list it had, and `doctor` says nothing about files nobody
/// classified.
#[test]
fn an_undeclared_source_root_leaves_classification_open() {
    let repo = repo_with_danger("\"src/gate.rs\"");
    fs::create_dir_all(repo.root.join("src")).unwrap();
    fs::write(repo.root.join("src/gate.rs"), "// file\n").unwrap();
    fs::write(repo.root.join("src/stray.rs"), "// file\n").unwrap();
    git(&repo.root, &["add", "-A"]);
    git(&repo.root, &["commit", "-m", "sources"]);

    let out = repo
        .arc(&repo.root)
        .args(["doctor", "--json"])
        .output()
        .unwrap();
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let problems = report["problems"].as_array().unwrap();
    assert!(
        !problems.iter().any(|p| p["code"] == "danger-unclassified"),
        "{problems:?}"
    );
}

fn unclassified_advice(report: &serde_json::Value) -> Vec<&str> {
    report["advisories"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| row["code"] == "danger-unclassified")
        .map(|row| row["detail"].as_str().unwrap())
        .collect()
}

/// A new path without a classification warrants advice even before snapshot.
/// A self-verdict off the declared surfaces still satisfies readiness.
#[test]
fn unclassified_additions_advise_without_blocking_status_or_check() {
    let repo = repo_with_danger("\"src/core/**\"");
    fs::create_dir_all(repo.root.join("src")).unwrap();
    let policy = "[policy]\nforbid_self_approval = true\n[danger]\npaths = ['src/core/**']\n\
                  source_roots = ['src/']\nacknowledged_safe = ['src/view*.rs']\n";
    for name in ["edited.rs", "gone.rs", "old.rs"] {
        fs::write(repo.root.join("src").join(name), name).unwrap();
    }
    repo.commit(
        &repo.root,
        ".arc/policy.toml",
        policy,
        "test: close source root",
    );
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "new-path", "--tag", "paths"]),
    );
    let worktree = repo.home.join(".worktrees/repo-new-path");
    fs::remove_file(worktree.join("src/gone.rs")).unwrap();
    fs::rename(
        worktree.join("src/old.rs"),
        worktree.join("src/new name.rs"),
    )
    .unwrap();
    fs::write(worktree.join("src/edited.rs"), "edited").unwrap();
    fs::write(worktree.join("src/view1.rs"), "view").unwrap();
    repo.commit(&worktree, "other.rs", "outside", "feat: rename a source");
    let status = || json_stdout(repo.arc(&repo.root).args(["status", "new-path"]));
    let assert_advice = |report: &serde_json::Value| {
        let advice = unclassified_advice(report);
        assert_eq!(advice.len(), 1, "{advice:?}");
        assert!(advice[0].contains("src/new name.rs"), "{advice:?}");
    };
    assert_advice(&status());
    stdout(repo.arc(&worktree).args(["snapshot", "new-path"]));
    stdout(
        repo.arc(&worktree)
            .args(["review", "new-path", "--verdict", "approved"]),
    );
    let report = status();
    assert_advice(&report);
    assert_eq!(report["danger"]["rule"], "untouched");
    assert_eq!(report["verdict"]["valid_for_current_head"], true);
    let check = json_stdout(repo.arc(&repo.root).args(["check", "new-path", "--json"]));
    assert_advice(&check);
    assert_eq!(check["ready"], true);
    assert_eq!(check["exit_code"], 0);
    assert_eq!(check["blockers"], serde_json::json!([]));
    let text = stdout(repo.arc(&repo.root).args(["check", "new-path"]));
    assert!(
        text.contains("danger-unclassified") && text.contains("src/new name.rs"),
        "{text}"
    );

    let tagged = stdout(repo.arc(&repo.root).args(["check", "--tag", "paths"]));
    assert!(tagged.contains("danger-unclassified"), "{tagged}");

    // A classification on the branch resolves the advice from any checkout.
    repo.commit(
        &worktree,
        ".arc/policy.toml",
        &policy.replace("'src/view*.rs'", "'src/view*.rs', 'src/new name.rs'"),
        "fix: classify the renamed source",
    );
    assert!(unclassified_advice(&status()).is_empty());
}

/// The opening base may predate a target update incorporated by the branch.
/// Only additions in the patchset's own diff are candidates for advice.
#[test]
fn unclassified_advice_excludes_imported_and_dangerous_paths() {
    let repo = repo_with_danger("\"src/core/**\"");
    repo.declare_gates_locally("[danger]\nsource_roots = ['src/']\n");
    stdout(repo.arc(&repo.root).args(["begin", "own-path"]));
    let worktree = repo.home.join(".worktrees/repo-own-path");
    fs::create_dir_all(repo.root.join("src")).unwrap();
    repo.commit(
        &repo.root,
        "src/upstream.rs",
        "upstream",
        "feat: upstream source",
    );
    git(&worktree, &["merge", "--ff-only", "master"]);
    fs::create_dir_all(worktree.join("src/core")).unwrap();
    repo.commit(
        &worktree,
        "src/core/danger.rs",
        "danger",
        "feat: declared source",
    );
    stdout(repo.arc(&worktree).args(["snapshot", "own-path"]));
    stdout(
        repo.arc(&worktree)
            .args(["review", "own-path", "--verdict", "approved"]),
    );
    let status = json_stdout(repo.arc(&repo.root).args(["status", "own-path"]));
    assert!(unclassified_advice(&status).is_empty());
    assert_eq!(status["danger"]["rule"], "declared-path");
    assert_eq!(status["verdict"]["valid_for_current_head"], false);
    let check = json_stdout_any_status(repo.arc(&repo.root).args(["check", "own-path", "--json"]));
    assert!(unclassified_advice(&check).is_empty());
    assert_eq!(check["ready"], false);
    assert_eq!(check["exit_code"], 3);

    // A new branch commit must be evaluated even while the snapshot is stale.
    repo.commit(&worktree, "src/local.rs", "local", "feat: local source");
    let status = json_stdout(repo.arc(&repo.root).args(["status", "own-path"]));
    let advice = unclassified_advice(&status);
    assert_eq!(advice.len(), 1, "{advice:?}");
    assert!(advice[0].contains("src/local.rs"), "{advice:?}");
}

#[test]
fn unclassified_advice_requires_a_declared_source_root() {
    let repo = repo_with_danger("\"src/core/**\"");
    stdout(repo.arc(&repo.root).args(["begin", "open-root"]));
    let worktree = repo.home.join(".worktrees/repo-open-root");
    fs::create_dir_all(worktree.join("src")).unwrap();
    repo.commit(
        &worktree,
        "src/open.rs",
        "open",
        "feat: unclassified source",
    );
    for command in ["status", "check"] {
        let report =
            json_stdout_any_status(repo.arc(&repo.root).args([command, "open-root", "--json"]));
        assert!(unclassified_advice(&report).is_empty());
    }
}

/// Git quotes unusual pathnames in line-oriented listings. Both diagnostics
/// must match raw bytes and keep each path on one display line.
#[test]
fn unclassified_advice_and_doctor_agree_on_raw_paths() {
    use std::os::unix::ffi::OsStrExt;
    let repo = repo_with_danger("\"src/core/**\"");
    repo.declare_gates_locally(
        "[danger]\nsource_roots = ['src/']\nacknowledged_safe = ['src/�.rs']\n",
    );
    stdout(repo.arc(&repo.root).args(["begin", "raw-path"]));
    let worktree = repo.home.join(".worktrees/repo-raw-path");
    fs::create_dir_all(worktree.join("src")).unwrap();
    fs::write(
        worktree.join(std::ffi::OsStr::from_bytes(b"src/\xff.rs")),
        "raw",
    )
    .unwrap();
    repo.commit(
        &worktree,
        "src/line\nbreak.rs",
        "text",
        "feat: unusual names",
    );
    let status = json_stdout(repo.arc(&repo.root).args(["status", "raw-path"]));
    let doctor = json_stdout_any_status(repo.arc(&worktree).args(["doctor", "--json"]));
    let advice = unclassified_advice(&status);
    let problems = doctor["problems"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["code"] == "danger-unclassified")
        .map(|row| row["detail"].as_str().unwrap())
        .collect::<Vec<_>>();
    for details in [advice, problems] {
        assert_eq!(details.len(), 2, "{details:?}");
        assert!(
            details
                .iter()
                .any(|text| text.contains(r"src/line\nbreak.rs")),
            "{details:?}"
        );
        assert!(
            details.iter().any(|text| text.contains(r"src/\xFF.rs")),
            "{details:?}"
        );
    }
}

/// The debt records that no verdict existed, not that `arc audit`
/// specifically must supply one. An operator who reviewed before merging
/// otherwise had no honest move: leave a debt standing for a review that
/// happened, or file a post-integration audit that did not.
#[test]
fn an_independent_verdict_on_the_shipped_patchset_discharges_the_debt() {
    let repo = repo_forbidding_self_approval();
    let worktree = self_approved_change(&repo, "reviewed-early");

    // The debt is declared while no reviewer is reachable.
    repo.arc(&repo.root)
        .args(["debt", "reviewed-early", "--reason", "none reachable"])
        .assert()
        .success();

    // One then becomes reachable and reviews the same patchset, before merge.
    repo.arc(&worktree)
        .env("ARC_ACTOR", "Reviewer")
        .args([
            "--model",
            "gpt-5.6-premerge#high",
            "review",
            "reviewed-early",
            "--verdict",
            "approved",
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["integrate", "reviewed-early"])
        .assert()
        .success();

    let status = json_stdout(
        repo.arc(&repo.root)
            .args(["status", "reviewed-early", "--json"]),
    );
    assert_eq!(
        status["debt_outstanding"], false,
        "an independent verdict on the shipped patchset is the review the debt owed"
    );
    assert_eq!(
        status["debt"]["discharged_by"]["model"], "gpt-5.6-premerge#high",
        "{status}"
    );
    assert!(
        stdout(repo.arc(&repo.root).args(["show", "reviewed-early"]))
            .contains("Discharged by: Reviewer@high (gpt-5.6-premerge#high)")
    );
    let remaining = stdout(repo.arc(&repo.root).args(["query", "--debt"]));
    assert!(!remaining.contains("reviewed-early"), "{remaining}");
}

/// Discharge requires independence, not merely a verdict: the author's own
/// approval is what the debt was declared over in the first place.
#[test]
fn the_authors_own_verdict_does_not_discharge_the_debt() {
    let repo = repo_forbidding_self_approval();
    self_approved_change(&repo, "self-only");
    repo.arc(&repo.root)
        .args(["integrate", "self-only", "--debt", "none reachable"])
        .assert()
        .success();

    let status = json_stdout(repo.arc(&repo.root).args(["status", "self-only", "--json"]));
    assert_eq!(
        status["debt_outstanding"], true,
        "the author's approval is precisely what the debt stands in for"
    );
}

/// A corroborated session establishes provenance without claiming an auditor.
/// An assumed identity must leave the entire event stream intact by default.
#[test]
fn assumed_audits_require_an_explicit_record_only_choice() {
    let repo = Repo::new();
    let id = integrated_debt(&repo, "identity", "work.txt", "work", "unread");
    let events = || stdout(repo.arc(&repo.root).args(["events", "--change", &id]));
    let before = events();
    let session = "019f0000-0000-7000-8000-000000000002";
    codex_recording(&repo, session, "gpt-fixture");
    let bootstrap = |verdict: &str| {
        let mut cmd = repo.arc_shell(
            &repo.root,
            &format!(r#"eval "$(arc env)" && arc audit identity --verdict {verdict}"#),
        );
        cmd.env_remove("ARC_ACTOR")
            .env("CODEX_HOME", repo.home.join("codex-state"))
            .env("CODEX_THREAD_ID", session);
        cmd
    };
    for verdict in ["approved", "changes-requested", "comment-only"] {
        bootstrap(verdict)
            .assert()
            .failure()
            .stderr(predicates::str::contains("harness session"))
            .stderr(predicates::str::contains("--actor"))
            .stderr(predicates::str::contains("--record-undischarged"));
    }
    repo.arc(&repo.root)
        .env_remove("ARC_ACTOR")
        .env_remove("ARC_HARNESS")
        .env_remove("ARC_SESSION")
        .args(["audit", &id, "--verdict", "approved"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("git config user.name"));
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Reviewer")
        .args([
            "audit",
            &id,
            "--verdict",
            "approved",
            "--record-undischarged",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("--record-undischarged"));
    bootstrap("approved --record-undischarged --on-behalf-of Reviewer")
        .assert()
        .failure()
        .stderr(predicates::str::contains("--record-undischarged"));
    bootstrap("changes-requested --record-undischarged --role implementer")
        .assert()
        .code(9)
        .stderr(predicates::str::contains("role refusal"));
    assert_eq!(events(), before);
    bootstrap("approved --record-undischarged")
        .assert()
        .success();
    let status = json_stdout(repo.arc(&repo.root).args(["status", &id, "--json"]));
    assert_eq!(
        status["audit_verdicts"][0]["actor"],
        format!("codex:{session}")
    );
    assert_eq!(status["debt_outstanding"], true);
    bootstrap("approved --on-behalf-of Reviewer")
        .assert()
        .success();
    let status = json_stdout(repo.arc(&repo.root).args(["status", &id, "--json"]));
    assert_eq!(status["debt_outstanding"], false);
}

/// Opting in cannot override a self-approval ban or discharge a debt through
/// an assumed reviewer who requests changes.
#[test]
fn an_assumed_identity_does_not_discharge_the_debt() {
    let repo = repo_forbidding_self_approval();
    self_approved_change(&repo, "assumed-auditor");
    repo.arc(&repo.root)
        .args(["integrate", "assumed-auditor", "--debt", "none reachable"])
        .assert()
        .success();

    repo.arc(&repo.root)
        .env_remove("ARC_ACTOR")
        .args([
            "audit",
            "assumed-auditor",
            "--verdict",
            "approved",
            "--record-undischarged",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("assumed the auditing identity"));
    repo.arc(&repo.root)
        .env_remove("ARC_ACTOR")
        .args([
            "audit",
            "assumed-auditor",
            "--verdict",
            "changes-requested",
            "--record-undischarged",
            "--body",
            "found a problem",
        ])
        .assert()
        .success();

    let status = json_stdout(
        repo.arc(&repo.root)
            .args(["status", "assumed-auditor", "--json"]),
    );
    assert_eq!(
        status["debt_outstanding"], true,
        "an identity arc invented cannot settle a debt owed an independent review"
    );

    // A declared identity from outside the contributor set still can.
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "outsider")
        .args([
            "audit",
            "assumed-auditor",
            "--verdict",
            "approved",
            "--body",
            "read it",
        ])
        .assert()
        .success();
    let status = json_stdout(
        repo.arc(&repo.root)
            .args(["status", "assumed-auditor", "--json"]),
    );
    assert_eq!(status["debt_outstanding"], false, "{status}");
}

/// A verdict on an earlier draft judged something other than what shipped.
#[test]
fn a_verdict_on_a_superseded_patchset_does_not_discharge_the_debt() {
    let repo = repo_forbidding_self_approval();
    let worktree = self_approved_change(&repo, "moved-on");
    repo.arc(&worktree)
        .env("ARC_ACTOR", "Reviewer")
        .args(["review", "moved-on", "--verdict", "comment-only"])
        .assert()
        .success();

    // New work lands and is snapshotted; the reviewer never saw it.
    repo.commit(&worktree, "more.txt", "more\n", "feat: more");
    stdout(
        repo.arc(&worktree)
            .env("ARC_ACTOR", "Solo")
            .args(["snapshot", "moved-on"]),
    );
    repo.arc(&worktree)
        .env("ARC_ACTOR", "Solo")
        .args(["review", "moved-on", "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["integrate", "moved-on", "--debt", "shipping now"])
        .assert()
        .success();

    let status = json_stdout(repo.arc(&repo.root).args(["status", "moved-on", "--json"]));
    assert_eq!(
        status["debt_outstanding"], true,
        "the independent verdict judged an earlier revision than the one that shipped"
    );
}

/// Independence is a fact about the patchset a reviewer read. Judging it
/// against whatever is newest lets a later snapshot by someone else
/// retroactively launder a self-review into an independent one.
#[test]
fn a_later_patchset_by_another_author_does_not_relabel_an_earlier_self_review() {
    let repo = repo_forbidding_self_approval();
    let worktree = self_approved_change(&repo, "relabel");

    // Somebody else snapshots on top. The earlier verdict is still Solo's own.
    repo.commit(&worktree, "other.txt", "other\n", "feat: other");
    stdout(
        repo.arc(&worktree)
            .env("ARC_ACTOR", "Other")
            .args(["snapshot", "relabel"]),
    );

    let status = json_stdout(repo.arc(&repo.root).args(["status", "relabel", "--json"]));
    let solo = status["review_map"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["reviewer"] == "Solo")
        .expect("the author's verdict is still in the review map");
    assert_eq!(
        solo["is_author"], true,
        "Solo authored the patchset Solo reviewed; a newer snapshot cannot change that"
    );
}

/// Declared paths are matched against `git diff --name-only`, which names
/// files. A bare directory exists, passes an existence check, and still
/// matches nothing — the same silent widening the dead-path check prevents,
/// one level down.
#[test]
fn doctor_reports_a_declared_directory_that_can_never_match() {
    let repo = repo_with_danger("\"sub\", \"sub/\"");
    fs::create_dir_all(repo.root.join("sub")).unwrap();
    fs::write(repo.root.join("sub/file.rs"), "x\n").unwrap();
    git(&repo.root, &["add", "sub"]);
    git(&repo.root, &["commit", "-m", "sub"]);

    let out = repo
        .arc(&repo.root)
        .args(["doctor", "--json"])
        .output()
        .unwrap();
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let hits: Vec<&str> = report["problems"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["code"] == "danger-path-matches-nothing")
        .map(|p| p["detail"].as_str().unwrap())
        .collect();
    assert_eq!(hits.len(), 1, "the trailing-slash form is fine: {hits:?}");
    assert!(
        hits[0].starts_with("sub is declared dangerous by .arc/policy.toml but is a directory"),
        "{hits:?}"
    );
}

/// A report derived from the ledger alone still resolves the danger scope.
/// `git diff` needs the objects the recorded base and head name, not a working
/// tree, so assuming dangerous there over-reported the requirement.
#[test]
fn a_ledger_only_report_resolves_the_danger_scope() {
    let repo = repo_with_danger("\"*.rs\"");
    stdout(repo.arc(&repo.root).args(["begin", "ledger-only"]));
    let worktree = repo.home.join(".worktrees").join("repo-ledger-only");
    repo.commit(&worktree, "README.md", "docs\n", "docs: readme");
    let snapshot_out = stdout(
        repo.arc(&worktree)
            .env("ARC_ACTOR", "Solo")
            .args(["snapshot", "ledger-only"]),
    );

    // `--at` replays from the ledger alone, consulting no working tree.
    let snapshot = snapshot_out
        .lines()
        .find_map(|line| line.strip_prefix("event: "))
        .expect("snapshot reports its event id")
        .trim()
        .to_string();
    let as_of =
        json_stdout(
            repo.arc(&repo.root)
                .args(["status", "ledger-only", "--at", &snapshot]),
        );
    assert_eq!(
        as_of["danger"]["rule"], "untouched",
        "a ledger-only report must resolve the scope, not assume it: {:?}",
        as_of["danger"]
    );
    assert_eq!(as_of["danger"]["dangerous"], false);
}

/// A verdict answers what the reviewer concluded. Whether that conclusion
/// should be relied on yet is a different question, and collapsing the two
/// let a reviewer nobody had validated discharge the gate exactly as one
/// whose judgment had been.
#[test]
fn a_provisional_approval_gates_while_recording_what_it_still_owes() {
    let repo = Repo::new();
    let (change_id, worktree, _) = change_with_patchset(&repo, "provisional");

    repo.arc(&worktree)
        .env("ARC_ACTOR", "unproven-reviewer")
        .args([
            "review",
            "provisional",
            "--verdict",
            "approved",
            "--provisional",
            "reviewer is an unmeasured model",
        ])
        .assert()
        .success()
        .stdout(predicates::str::contains(
            "provisional: reviewer is an unmeasured model",
        ));

    let status = json_stdout(
        repo.arc(&worktree)
            .args(["status", "provisional", "--json"]),
    );
    let report = &status;
    assert_eq!(
        report["verdict"]["provisional"],
        "reviewer is an unmeasured model"
    );
    assert_eq!(report["provisional_approval_outstanding"], true);
    // It gates: the obligation is recorded, not a blocker.
    assert_eq!(report["integrate_ready"], true, "{report}");

    let check = stdout(repo.arc(&worktree).args(["check", "provisional"]));
    assert!(check.contains("provisional-approval"), "{check}");
    assert!(check.contains("reviewer is an unmeasured model"), "{check}");

    let owed = stdout(repo.arc(&repo.root).args(["query", "--provisional"]));
    assert!(owed.contains(&change_id), "{owed}");
}

/// `arc review` is where a lead reads what the review state actually is, and a
/// provisional approval that gates while owing corroboration must be
/// distinguishable there from an unqualified one. Reported once when the
/// verdict is recorded and never again, the qualification reaches only the
/// person who already knew it.
#[test]
fn review_history_names_a_provisional_approval_and_its_outstanding_corroboration() {
    let repo = Repo::new();
    let (_, worktree, _) = change_with_patchset(&repo, "provisional");

    repo.arc(&worktree)
        .env("ARC_ACTOR", "unproven-reviewer")
        .args([
            "review",
            "provisional",
            "--verdict",
            "approved",
            "--provisional",
            "reviewer is an unmeasured model",
        ])
        .assert()
        .success();

    let history = stdout(repo.arc(&worktree).args(["review", "provisional"]));
    assert!(
        history.contains("provisional, corroboration outstanding"),
        "{history}"
    );
    assert!(
        history.contains("reviewer is an unmeasured model"),
        "{history}"
    );

    let view = json_stdout(
        repo.arc(&worktree)
            .args(["review", "provisional", "--json"]),
    );
    assert_eq!(
        view["verdicts"][0]["provisional"],
        "reviewer is an unmeasured model"
    );
    assert_eq!(view["verdicts"][0]["provisional_outstanding"], true);
}

/// The obligation is legible from the record of the merge itself. An auditor
/// reading an authorization basis that names a verdict event must be able to
/// tell a validated reviewer from an unvalidated one without following the
/// pointer.
#[test]
fn the_authorization_basis_records_that_the_merge_rested_on_a_provisional_verdict() {
    let repo = Repo::new();
    let (change_id, worktree, _) = change_with_patchset(&repo, "basis-provisional");
    repo.arc(&worktree)
        .env("ARC_ACTOR", "unproven-reviewer")
        .args([
            "review",
            "basis-provisional",
            "--verdict",
            "approved",
            "--provisional",
            "third-party benchmark only",
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["integrate", "basis-provisional"])
        .assert()
        .success();

    let closed = stdout(repo.arc(&repo.root).args([
        "events",
        "--change",
        &change_id,
        "--type",
        "change-integrated",
    ]));
    let event: serde_json::Value = serde_json::from_str(closed.trim()).unwrap();
    let basis = &event["authorization"];
    assert!(basis["verdict_event_id"].is_string(), "{event}");
    assert_eq!(basis["verdict_provisional"], "third-party benchmark only");
}

/// An ordinary verdict carries none of this, and the schema stays quiet about
/// an obligation nobody declared.
#[test]
fn an_ordinary_verdict_records_no_obligation() {
    let repo = Repo::new();
    let (change_id, worktree, _) = change_with_patchset(&repo, "ordinary");
    repo.arc(&worktree)
        .env("ARC_ACTOR", "reviewer")
        .args(["review", "ordinary", "--verdict", "approved"])
        .assert()
        .success()
        .stdout(predicates::str::contains("provisional").not());

    let status = json_stdout(repo.arc(&worktree).args(["status", "ordinary", "--json"]));
    assert!(status["verdict"]["provisional"].is_null());
    assert_eq!(status["provisional_approval_outstanding"], false);
    assert!(!stdout(repo.arc(&repo.root).args(["query", "--provisional"])).contains(&change_id));
}

/// An audit discharges a provisional approval exactly as it discharges debt:
/// one obligation, one discharge, so a caller never has to learn two.
#[test]
fn an_audit_discharges_a_provisional_approval() {
    let repo = Repo::new();
    let (change_id, worktree, _) = change_with_patchset(&repo, "discharged");
    repo.arc(&worktree)
        .env("ARC_ACTOR", "unproven-reviewer")
        .args([
            "review",
            "discharged",
            "--verdict",
            "approved",
            "--provisional",
            "unmeasured model",
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["integrate", "discharged"])
        .assert()
        .success();
    assert!(stdout(repo.arc(&repo.root).args(["query", "--provisional"])).contains(&change_id));

    repo.arc(&repo.root)
        .env("ARC_ACTOR", "proven-auditor")
        .args(["audit", "discharged", "--verdict", "approved"])
        .assert()
        .success();

    let owed = stdout(repo.arc(&repo.root).args(["query", "--provisional"]));
    assert!(!owed.contains(&change_id), "{owed}");
}

/// An obligation nobody can knowingly discharge is worse than none: it reads
/// as tracked while saying nothing about what is owed.
#[test]
fn a_provisional_verdict_must_say_why() {
    let repo = Repo::new();
    let (_, worktree, _) = change_with_patchset(&repo, "empty-reason");
    repo.arc(&worktree)
        .args([
            "review",
            "empty-reason",
            "--verdict",
            "approved",
            "--provisional",
            "   ",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "must say why this verdict is owed corroboration",
        ));
}

/// The obligation must survive a later verdict of any kind. Deriving it from
/// the newest verdict let any subsequent record mask a provisional approval
/// that was still the one gating the change — the obligation vanished with no
/// audit, which is the silent under-report this whole surface exists to end.
#[test]
fn a_later_verdict_does_not_mask_a_provisional_approval_that_still_gates() {
    let repo = Repo::new();
    let (change_id, worktree, _) = change_with_patchset(&repo, "masked");
    repo.arc(&worktree)
        .env("ARC_ACTOR", "carol")
        .args([
            "review",
            "masked",
            "--verdict",
            "approved",
            "--provisional",
            "unmeasured model",
        ])
        .assert()
        .success();
    // A finding recorded by anyone is not corroboration of anything, and must
    // not clear the obligation the way any later verdict once did.
    repo.arc(&worktree)
        .env("ARC_ACTOR", "dave")
        .args(["finding", "masked", "--summary", "a passing note"])
        .assert()
        .success();

    let status = json_stdout(repo.arc(&worktree).args(["status", "masked", "--json"]));
    assert_eq!(status["provisional_approval_outstanding"], true, "{status}");
    assert!(stdout(repo.arc(&repo.root).args(["query", "--provisional"])).contains(&change_id));
    let check = stdout(repo.arc(&worktree).args(["check", "masked"]));
    assert!(check.contains("provisional-approval"), "{check}");
}

/// A provisional approval left behind by a new patchset gates nothing, so
/// reporting it as owed is an obligation nobody can act on. The JSON flag and
/// the advisory must agree about that, because they are one derivation.
#[test]
fn a_provisional_approval_stops_being_owed_once_a_new_patchset_strands_it() {
    let repo = Repo::new();
    let (change_id, worktree, _) = change_with_patchset(&repo, "stranded");
    repo.arc(&worktree)
        .env("ARC_ACTOR", "carol")
        .args([
            "review",
            "stranded",
            "--verdict",
            "approved",
            "--provisional",
            "unmeasured model",
        ])
        .assert()
        .success();
    repo.commit(&worktree, "more.txt", "more\n", "feat: more");
    stdout(repo.arc(&worktree).args(["snapshot", "stranded"]));

    let status = json_stdout(repo.arc(&worktree).args(["status", "stranded", "--json"]));
    assert_eq!(
        status["provisional_approval_outstanding"], false,
        "{status}"
    );
    assert!(!stdout(repo.arc(&repo.root).args(["query", "--provisional"])).contains(&change_id));
    // The stranded approval no longer approves anything, so check blocks on
    // that, and only a report that rendered its advisories can say the
    // provisional one is absent.
    let check = repo
        .arc(&worktree)
        .args(["check", "stranded"])
        .output()
        .unwrap();
    assert_eq!(check.status.code(), Some(3), "{check:?}");
    let check = String::from_utf8_lossy(&check.stdout);
    assert!(
        check.contains("Blocker 1: missing or stale approval"),
        "{check}"
    );
    assert!(check.contains("Advisories (never blocking):"), "{check}");
    assert!(!check.contains("provisional-approval"), "{check}");
}

/// A second independent approval of the same patchset is the corroboration
/// the obligation was for. Requiring an `arc audit` specifically would mean
/// the debt could not be discharged before the merge, which is exactly when
/// it is cheapest to discharge.
#[test]
fn an_independent_approval_of_the_same_patchset_corroborates() {
    let repo = Repo::new();
    let (change_id, worktree, _) = change_with_patchset(&repo, "corroborated");
    repo.arc(&worktree)
        .env("ARC_ACTOR", "carol")
        .args([
            "review",
            "corroborated",
            "--verdict",
            "approved",
            "--provisional",
            "unmeasured model",
        ])
        .assert()
        .success();
    repo.arc(&worktree)
        .env("ARC_ACTOR", "dave")
        .args(["review", "corroborated", "--verdict", "approved"])
        .assert()
        .success();

    let status = json_stdout(
        repo.arc(&worktree)
            .args(["status", "corroborated", "--json"]),
    );
    assert_eq!(
        status["provisional_approval_outstanding"], false,
        "{status}"
    );
    assert!(!stdout(repo.arc(&repo.root).args(["query", "--provisional"])).contains(&change_id));
}

/// A reviewer confirming its own unproven verdict is the one thing that
/// cannot be corroboration, whichever command it uses to do it.
#[test]
fn a_reviewer_cannot_corroborate_its_own_provisional_approval() {
    let repo = Repo::new();
    let (change_id, worktree, _) = change_with_patchset(&repo, "self-corroborated");
    repo.arc(&worktree)
        .env("ARC_ACTOR", "carol")
        .args([
            "review",
            "self-corroborated",
            "--verdict",
            "approved",
            "--provisional",
            "unmeasured model",
        ])
        .assert()
        .success();
    repo.arc(&worktree)
        .env("ARC_ACTOR", "carol")
        .args(["review", "self-corroborated", "--verdict", "approved"])
        .assert()
        .success();

    let status = json_stdout(
        repo.arc(&worktree)
            .args(["status", "self-corroborated", "--json"]),
    );
    assert_eq!(status["provisional_approval_outstanding"], true, "{status}");
    assert!(stdout(repo.arc(&repo.root).args(["query", "--provisional"])).contains(&change_id));
}

/// Only an approval discharges the review gate, so only an approval can owe
/// corroboration for having done so. Recording the marker elsewhere would
/// leave it tracked and invisible.
#[test]
fn provisional_is_refused_on_a_verdict_that_gates_nothing() {
    let repo = Repo::new();
    let (_, worktree, _) = change_with_patchset(&repo, "not-an-approval");
    repo.arc(&worktree)
        .args([
            "review",
            "not-an-approval",
            "--verdict",
            "comment-only",
            "--provisional",
            "unmeasured model",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "--provisional is only valid with --verdict approved",
        ));
}

/// User-facing text is part of the contract. A hard-wrapped literal that
/// loses its line continuation prints a run of spaces mid-sentence, and a
/// `contains` assertion never notices.
#[test]
fn the_provisional_refusals_and_advisory_read_as_sentences() {
    let repo = Repo::new();
    let (_, worktree, _) = change_with_patchset(&repo, "wrapping");
    let refusal = repo
        .arc(&worktree)
        .args([
            "review",
            "wrapping",
            "--verdict",
            "approved",
            "--provisional",
            "   ",
        ])
        .output()
        .unwrap();
    let refusal = String::from_utf8_lossy(&refusal.stderr).into_owned();
    assert!(!refusal.contains("  "), "double space in: {refusal}");

    repo.arc(&worktree)
        .env("ARC_ACTOR", "carol")
        .args([
            "review",
            "wrapping",
            "--verdict",
            "approved",
            "--provisional",
            "unmeasured model",
        ])
        .assert()
        .success();
    let check = stdout(repo.arc(&worktree).args(["check", "wrapping"]));
    let advisory = check
        .lines()
        .find(|line| line.contains("provisional-approval"))
        .unwrap()
        .trim();
    assert!(!advisory.contains("  "), "double space in: {advisory}");
}

/// The author of the change cannot corroborate a verdict on it. Excluding
/// only the provisional reviewer let an author clear the obligation by
/// approving their own change — the silent drop this surface exists to end.
#[test]
fn the_change_author_cannot_corroborate_a_provisional_approval() {
    let repo = Repo::new();
    let (change_id, worktree, _) = change_with_patchset(&repo, "author-corroborates");
    repo.arc(&worktree)
        .env("ARC_ACTOR", "carol")
        .args([
            "review",
            "author-corroborates",
            "--verdict",
            "approved",
            "--provisional",
            "unmeasured model",
        ])
        .assert()
        .success();
    // `change_with_patchset` snapshots as the default test actor, so that
    // actor is the change's author.
    repo.arc(&worktree)
        .args(["review", "author-corroborates", "--verdict", "approved"])
        .assert()
        .success();

    let status = json_stdout(
        repo.arc(&worktree)
            .args(["status", "author-corroborates", "--json"]),
    );
    assert_eq!(status["provisional_approval_outstanding"], true, "{status}");
    assert!(stdout(repo.arc(&repo.root).args(["query", "--provisional"])).contains(&change_id));
}

/// A superseding verdict leaves no approval gating the change, so there is no
/// approval left to owe corroboration. Reporting one would advise work on an
/// obligation that cannot be acted on.
#[test]
fn a_superseding_verdict_leaves_no_provisional_obligation() {
    let repo = Repo::new();
    let (change_id, worktree, _) = change_with_patchset(&repo, "superseded");
    repo.arc(&worktree)
        .env("ARC_ACTOR", "carol")
        .args([
            "review",
            "superseded",
            "--verdict",
            "approved",
            "--provisional",
            "unmeasured model",
        ])
        .assert()
        .success();
    repo.arc(&worktree)
        .env("ARC_ACTOR", "dave")
        .args(["review", "superseded", "--verdict", "comment-only"])
        .assert()
        .success();

    let status = json_stdout(repo.arc(&worktree).args(["status", "superseded", "--json"]));
    assert_eq!(status["integrate_ready"], false, "{status}");
    assert_eq!(
        status["provisional_approval_outstanding"], false,
        "{status}"
    );
    assert!(!stdout(repo.arc(&repo.root).args(["query", "--provisional"])).contains(&change_id));
}

/// A reviewer cannot launder its own obligation by re-approving without the
/// flag: the second verdict is the same judgment, not a second one.
#[test]
fn re_approving_without_the_flag_does_not_clear_the_obligation() {
    let repo = Repo::new();
    let (change_id, worktree, _) = change_with_patchset(&repo, "relaundered");
    repo.arc(&worktree)
        .env("ARC_ACTOR", "carol")
        .args([
            "review",
            "relaundered",
            "--verdict",
            "approved",
            "--provisional",
            "unmeasured model",
        ])
        .assert()
        .success();
    repo.arc(&worktree)
        .env("ARC_ACTOR", "carol")
        .args(["review", "relaundered", "--verdict", "approved"])
        .assert()
        .success();

    let status = json_stdout(
        repo.arc(&worktree)
            .args(["status", "relaundered", "--json"]),
    );
    assert_eq!(status["provisional_approval_outstanding"], true, "{status}");
    assert!(stdout(repo.arc(&repo.root).args(["query", "--provisional"])).contains(&change_id));
}

/// An audit by the reviewer whose verdict is owed corroboration is not
/// corroboration either — the audit path carries the same rule as the review
/// path, rather than a weaker one nobody noticed.
#[test]
fn an_audit_by_the_provisional_reviewer_does_not_discharge() {
    let repo = Repo::new();
    let (change_id, worktree, _) = change_with_patchset(&repo, "self-audited");
    repo.arc(&worktree)
        .env("ARC_ACTOR", "carol")
        .args([
            "review",
            "self-audited",
            "--verdict",
            "approved",
            "--provisional",
            "unmeasured model",
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["integrate", "self-audited"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "carol")
        .args(["audit", "self-audited", "--verdict", "approved"])
        .assert()
        .success();

    assert!(stdout(repo.arc(&repo.root).args(["query", "--provisional"])).contains(&change_id));
}

/// Corroboration is of one patchset. An approval of a different patchset is a
/// judgment about different code.
#[test]
fn an_approval_of_another_patchset_does_not_corroborate() {
    let repo = Repo::new();
    let (change_id, worktree, _) = change_with_patchset(&repo, "other-patchset");
    repo.arc(&worktree)
        .env("ARC_ACTOR", "dave")
        .args(["review", "other-patchset", "--verdict", "approved"])
        .assert()
        .success();
    repo.commit(&worktree, "more.txt", "more\n", "feat: more");
    stdout(repo.arc(&worktree).args(["snapshot", "other-patchset"]));
    repo.arc(&worktree)
        .env("ARC_ACTOR", "carol")
        .args([
            "review",
            "other-patchset",
            "--verdict",
            "approved",
            "--provisional",
            "unmeasured model",
        ])
        .assert()
        .success();

    // Dave approved ps-01; the provisional approval covers ps-02.
    let status = json_stdout(
        repo.arc(&worktree)
            .args(["status", "other-patchset", "--json"]),
    );
    assert_eq!(status["provisional_approval_outstanding"], true, "{status}");
    assert!(stdout(repo.arc(&repo.root).args(["query", "--provisional"])).contains(&change_id));
}

#[test]
fn integrate_debt_records_missing_review_and_model_coverage() {
    let repo = repo_forbidding_self_approval();
    let worktree = snapshotted_change(&repo, "typed-coverage");
    repo.arc(&worktree)
        .env("ARC_ACTOR", "Solo")
        .args([
            "--model",
            "gpt-5.6-luna#max",
            "review",
            "typed-coverage",
            "--verdict",
            "approved",
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "integrate",
            "typed-coverage",
            "--debt",
            "reviewer unavailable",
        ])
        .assert()
        .success();

    let event: serde_json::Value = serde_json::from_str(
        stdout(repo.arc(&repo.root).args([
            "events",
            "--change",
            "typed-coverage",
            "--type",
            "debt-declared",
        ]))
        .trim(),
    )
    .unwrap();
    assert_eq!(event["missing"], "independent-review", "{event}");
    assert_eq!(event["coverage"][0]["reviewer"], "Solo", "{event}");
    assert_eq!(event["coverage"][0]["model"], "gpt-5.6-luna#max", "{event}");

    let status = json_stdout(
        repo.arc(&repo.root)
            .args(["status", "typed-coverage", "--json"]),
    );
    assert_eq!(
        status["debt"]["coverage"][0]["model"], "gpt-5.6-luna#max",
        "{status}"
    );
    let human = stdout(repo.arc(&repo.root).args(["show", "typed-coverage"]));
    assert!(human.contains("Missing: independent-review"), "{human}");
    assert!(human.contains("Solo@max (gpt-5.6-luna#max)"), "{human}");
}

#[test]
fn debt_coverage_preserves_an_unrecorded_model() {
    let repo = repo_forbidding_self_approval();
    let worktree = snapshotted_change(&repo, "unrecorded-model");
    repo.arc(&worktree)
        .env("ARC_ACTOR", "Solo")
        .args(["review", "unrecorded-model", "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "integrate",
            "unrecorded-model",
            "--debt",
            "reviewer unavailable",
        ])
        .assert()
        .success();

    let status = json_stdout(
        repo.arc(&repo.root)
            .args(["status", "unrecorded-model", "--json"]),
    );
    let coverage = status["debt"]["coverage"].as_array().unwrap();
    assert_eq!(coverage.len(), 1, "{status}");
    assert_eq!(coverage[0]["reviewer"], "Solo", "{status}");
    assert!(coverage[0].get("model").is_none(), "{status}");
    let human = stdout(repo.arc(&repo.root).args(["show", "unrecorded-model"]));
    assert!(human.contains("Solo (model not recorded)"), "{human}");
    assert!(!human.contains("Coverage: none"), "{human}");
}

#[test]
fn legacy_debt_coverage_without_a_session_does_not_present_a_recording_key_as_a_model() {
    let repo = repo_forbidding_self_approval();
    let (change_id, worktree) = snapshotted_change_with_id(&repo, "legacy-coverage");
    repo.arc(&worktree)
        .env("ARC_ACTOR", "Solo")
        .args([
            "--model",
            "gpt-5.6-luna#max",
            "review",
            "legacy-coverage",
            "--verdict",
            "approved",
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "integrate",
            "legacy-coverage",
            "--debt",
            "reviewer unavailable",
        ])
        .assert()
        .success();
    // The declaration predates the coverage session field, and the verdict
    // it captured was recorded under a recording key where a model belongs.
    rewrite_event(&repo, &change_id, "verdict-recorded", |event| {
        event["model"] = "recording-key#high".into();
        event["session"] = "recording-key".into();
    });
    rewrite_event(&repo, &change_id, "debt-declared", |event| {
        let entry = &mut event["coverage"][0];
        entry["model"] = "recording-key#high".into();
        entry["effort"] = "high".into();
        entry.as_object_mut().unwrap().remove("session");
    });

    let status = json_stdout(
        repo.arc(&repo.root)
            .args(["status", "legacy-coverage", "--json"]),
    );
    let coverage = &status["debt"]["coverage"][0];
    assert_eq!(coverage["session"], "recording-key", "{status}");
    assert_eq!(coverage["model_recorded"], false, "{status}");
    let human = stdout(repo.arc(&repo.root).args(["show", "legacy-coverage"]));
    assert!(human.contains("Solo (model not recorded)"), "{human}");
    assert!(!human.contains("recording-key#high"), "{human}");
}

#[test]
fn debt_without_verdicts_has_empty_coverage() {
    let repo = repo_forbidding_self_approval();
    snapshotted_change(&repo, "empty-coverage");
    repo.arc(&repo.root)
        .args([
            "integrate",
            "empty-coverage",
            "--debt",
            "no reviewer reached the change",
        ])
        .assert()
        .success();

    let status = json_stdout(
        repo.arc(&repo.root)
            .args(["status", "empty-coverage", "--json"]),
    );
    assert_eq!(status["debt"]["missing"], "nothing-read", "{status}");
    assert!(
        status["debt"]["coverage"]
            .as_array()
            .is_some_and(Vec::is_empty),
        "{status}"
    );
    let human = stdout(repo.arc(&repo.root).args(["show", "empty-coverage"]));
    assert!(human.contains("Coverage: none"), "{human}");
}

#[test]
fn a_later_audit_discharge_records_its_model_beside_the_debt() {
    let repo = repo_forbidding_self_approval();
    snapshotted_change(&repo, "model-discharge");
    repo.arc(&repo.root)
        .args([
            "integrate",
            "model-discharge",
            "--debt",
            "reviewer unavailable",
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Reviewer")
        .args([
            "--model",
            "gpt-5.6-auditor#high",
            "audit",
            "model-discharge",
            "--verdict",
            "approved",
        ])
        .assert()
        .success();

    let status = json_stdout(
        repo.arc(&repo.root)
            .args(["status", "model-discharge", "--json"]),
    );
    assert_eq!(status["debt_outstanding"], false, "{status}");
    assert_eq!(
        status["debt"]["discharged_by"]["reviewer"], "Reviewer",
        "{status}"
    );
    assert_eq!(
        status["debt"]["discharged_by"]["model"], "gpt-5.6-auditor#high",
        "{status}"
    );
    assert_eq!(
        status["audit_verdicts"][0]["model"], "gpt-5.6-auditor#high",
        "{status}"
    );
    let human = stdout(repo.arc(&repo.root).args(["show", "model-discharge"]));
    assert!(
        human.contains("Discharged by: Reviewer@high (gpt-5.6-auditor#high)"),
        "{human}"
    );
}

#[test]
fn a_legacy_debt_event_still_discharge_and_render_without_typed_fields() {
    let repo = repo_forbidding_self_approval();
    let (change_id, _) = snapshotted_change_with_id(&repo, "legacy-debt");
    repo.arc(&repo.root)
        .args(["integrate", "legacy-debt", "--debt", "reviewer unavailable"])
        .assert()
        .success();

    rewrite_event(&repo, &change_id, "debt-declared", |event| {
        event["event_type"] = serde_json::json!("audit-debt-declared");
        event.as_object_mut().unwrap().remove("missing");
        event.as_object_mut().unwrap().remove("coverage");
    });

    let before = json_stdout(
        repo.arc(&repo.root)
            .args(["status", "legacy-debt", "--json"]),
    );
    assert_eq!(before["debt_outstanding"], true, "{before}");
    assert!(before["debt"].get("missing").is_none(), "{before}");
    assert!(before["debt"].get("coverage").is_none(), "{before}");
    let inbox = json_stdout(repo.arc(&repo.root).args(["inbox", "--json"]));
    let row = &inbox["debt-owed"][0];
    assert_eq!(row["debt"], before["debt"]);
    assert!(row.get("debt_missing").is_none());
    assert!(row.get("debt_coverage").is_none());
    let human_before = stdout(repo.arc(&repo.root).args(["show", "legacy-debt"]));
    assert!(human_before.contains("Record: legacy"), "{human_before}");
    assert!(!human_before.contains("Missing:"), "{human_before}");
    assert!(!human_before.contains("Coverage:"), "{human_before}");

    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Reviewer")
        .args([
            "--model",
            "gpt-5.6-legacy-auditor",
            "audit",
            "legacy-debt",
            "--verdict",
            "approved",
        ])
        .assert()
        .success();

    // A legacy event keeps no production record, but its shipped patchset
    // still records the ledger authorship: an independent auditor discharges
    // it exactly as before production summaries existed.
    let after = json_stdout(
        repo.arc(&repo.root)
            .args(["status", "legacy-debt", "--json"]),
    );
    assert_eq!(after["debt_outstanding"], false, "{after}");
    assert!(after["debt"].get("missing").is_none(), "{after}");
    assert!(after["debt"].get("coverage").is_none(), "{after}");
    assert_eq!(
        after["debt"]["discharged_by"]["reviewer"], "Reviewer",
        "{after}"
    );
    assert_eq!(
        after["audit_verdicts"][0]["model"], "gpt-5.6-legacy-auditor",
        "{after}"
    );
    let human_after = stdout(repo.arc(&repo.root).args(["show", "legacy-debt"]));
    assert!(human_after.contains("Record: legacy"), "{human_after}");
    assert!(human_after.contains("Discharged by:"), "{human_after}");
}

/// A snapshotted change whose file is its own, so successive integrations into
/// one repository do not leave a later change with nothing to commit.
fn snapshotted_own_file(repo: &Repo, slug: &str) -> PathBuf {
    stdout(repo.arc(&repo.root).args(["begin", slug]));
    let worktree = repo.home.join(".worktrees").join(format!("repo-{slug}"));
    repo.commit(
        &worktree,
        &format!("{slug}.txt"),
        &format!("{slug}\n"),
        "feat: work",
    );
    stdout(repo.arc(&worktree).args(["snapshot", slug]));
    worktree
}

/// A patchset by `tester`, with a brief recorded first by `Planner`.
fn briefed_change(repo: &Repo, slug: &str) -> PathBuf {
    stdout(repo.arc(&repo.root).args(["begin", slug]));
    let brief = repo.home.join(format!("{slug}-brief.md"));
    fs::write(&brief, "do the thing\n").unwrap();
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Planner")
        .env("ARC_MODEL", "gpt-5.6-sol#high")
        .args([
            "brief",
            slug,
            "--title",
            "Contract",
            "--body-file",
            brief.to_str().unwrap(),
        ])
        .assert()
        .success();
    let worktree = repo.home.join(".worktrees").join(format!("repo-{slug}"));
    repo.commit(
        &worktree,
        &format!("{slug}.txt"),
        &format!("{slug}\n"),
        "feat: work",
    );
    stdout(
        repo.arc(&worktree)
            .env("ARC_MODEL", "gpt-5.6-luna#max")
            .args(["snapshot", slug]),
    );
    worktree
}

/// A debt says which obligation it carries, and each shape of ledger names a
/// different one. One count over every debt cannot answer what any of them
/// owes, which is the question a reviewer picking the next one is asking.
#[test]
fn a_derived_debt_kind_follows_the_shape_of_the_ledger() {
    let repo = repo_forbidding_self_approval();

    snapshotted_own_file(&repo, "unread");
    repo.arc(&repo.root)
        .args(["integrate", "unread", "--debt", "nobody looked"])
        .assert()
        .success();

    let repaired = snapshotted_own_file(&repo, "repaired");
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Reviewer")
        .args(["review", "repaired", "--verdict", "approved"])
        .assert()
        .success();
    repo.commit(&repaired, "more.txt", "more\n", "fix: repair");
    stdout(repo.arc(&repaired).args(["snapshot", "repaired"]));
    repo.arc(&repo.root)
        .args([
            "integrate",
            "repaired",
            "--debt",
            "no reviewer for the repair",
        ])
        .assert()
        .success();

    let own = snapshotted_own_file(&repo, "own-read");
    repo.arc(&own)
        .args(["review", "own-read", "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["integrate", "own-read", "--debt", "only the author read it"])
        .assert()
        .success();

    snapshotted_own_file(&repo, "read-once");
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Reviewer")
        .args(["review", "read-once", "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["integrate", "read-once", "--debt", "a second pass is owed"])
        .assert()
        .success();

    for (slug, kind) in [
        ("unread", "nothing-read"),
        ("repaired", "repair-unread"),
        ("own-read", "contributor-only"),
        ("read-once", "independent-review"),
    ] {
        let status = json_stdout(repo.arc(&repo.root).args(["status", slug, "--json"]));
        assert_eq!(status["debt"]["missing"], kind, "{slug}: {status}");
    }
}

/// Arc cannot tell a merge resolution from a repair — both are authored work on
/// top of an approved patchset — so the caller's kind has to win.
#[test]
fn a_declared_debt_kind_beats_the_derived_one() {
    let repo = repo_forbidding_self_approval();

    snapshotted_own_file(&repo, "resolved");
    repo.arc(&repo.root)
        .args([
            "integrate",
            "resolved",
            "--debt",
            "the resolution went unread",
            "--kind",
            "merge-resolution-unread",
        ])
        .assert()
        .success();
    let status = json_stdout(repo.arc(&repo.root).args(["status", "resolved", "--json"]));
    assert_eq!(
        status["debt"]["missing"], "merge-resolution-unread",
        "{status}"
    );

    snapshotted_own_file(&repo, "late");
    repo.arc(&repo.root)
        .args(["integrate", "late"])
        .assert()
        .failure();
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Reviewer")
        .args(["review", "late", "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["integrate", "late"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "debt",
            "late",
            "--reason",
            "the resolution went unread",
            "--kind",
            "merge-resolution-unread",
        ])
        .assert()
        .success();
    let status = json_stdout(repo.arc(&repo.root).args(["status", "late", "--json"]));
    assert_eq!(
        status["debt"]["missing"], "merge-resolution-unread",
        "{status}"
    );
}

/// The effort a routed identity names rides inside the model string, where
/// nothing can read it without splitting a token. Coverage reads it out and
/// keeps the string whole, so neither reading loses the other.
#[test]
fn coverage_reads_the_effort_and_keeps_the_model_string_whole() {
    let repo = repo_forbidding_self_approval();
    snapshotted_change(&repo, "effort");
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Reviewer")
        .args([
            "--model",
            "gpt-5.6-sol#low",
            "review",
            "effort",
            "--verdict",
            "approved",
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["integrate", "effort", "--debt", "a second pass is owed"])
        .assert()
        .success();

    let status = json_stdout(repo.arc(&repo.root).args(["status", "effort", "--json"]));
    let coverage = &status["debt"]["coverage"][0];
    assert_eq!(coverage["model"], "gpt-5.6-sol#low", "{status}");
    assert_eq!(coverage["effort"], "low", "{status}");
    assert!(coverage.get("route_version").is_none(), "{status}");
    let human = stdout(repo.arc(&repo.root).args(["show", "effort"]));
    assert!(human.contains("Reviewer@low (gpt-5.6-sol#low)"), "{human}");
}

/// A verdict says who read the work; the route version says which roster
/// produced them. Arc records it and joins it against nothing, and an absent
/// one means unrouted rather than unknown-and-guessable.
#[test]
fn a_route_version_reaches_coverage_from_review_and_from_audit() {
    let repo = repo_forbidding_self_approval();
    snapshotted_change(&repo, "routed");
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Reviewer")
        .args([
            "--model",
            "gpt-5.6-sol#low",
            "review",
            "routed",
            "--verdict",
            "approved",
            "--route-version",
            "2026.09",
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["integrate", "routed", "--debt", "a second pass is owed"])
        .assert()
        .success();

    let status = json_stdout(repo.arc(&repo.root).args(["status", "routed", "--json"]));
    assert_eq!(status["debt"]["coverage"][0]["route_version"], "2026.09");
    let human = stdout(repo.arc(&repo.root).args(["show", "routed"]));
    assert!(
        human.contains("Reviewer@low [route 2026.09] (gpt-5.6-sol#low)"),
        "{human}"
    );

    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Auditor")
        .args([
            "--model",
            "gpt-5.6-terra#high",
            "audit",
            "routed",
            "--verdict",
            "approved",
            "--route-version",
            "2026.10",
        ])
        .assert()
        .success();
    let after = json_stdout(repo.arc(&repo.root).args(["status", "routed", "--json"]));
    assert_eq!(after["debt"]["discharged_by"]["route_version"], "2026.10");
    assert_eq!(after["debt"]["discharged_by"]["effort"], "high");
}

/// Who set the contract and who answered it are separate facts, and a reader
/// weighing a debt needs both. Nothing here ranks either identity.
#[test]
fn production_names_the_planner_and_the_implementer() {
    let repo = repo_forbidding_self_approval();
    briefed_change(&repo, "briefed");
    repo.arc(&repo.root)
        .args(["integrate", "briefed", "--debt", "nobody looked"])
        .assert()
        .success();

    let status = json_stdout(repo.arc(&repo.root).args(["status", "briefed", "--json"]));
    let production = &status["debt"]["production"];
    assert_eq!(production["planner"]["actor"], "Planner", "{status}");
    assert_eq!(
        production["planner"]["model"], "gpt-5.6-sol#high",
        "{status}"
    );
    assert_eq!(production["planner"]["effort"], "high", "{status}");
    assert_eq!(production["brief_version"], 1, "{status}");
    assert_eq!(production["implementer"]["actor"], "tester", "{status}");
    assert_eq!(production["implementer"]["effort"], "max", "{status}");
    assert_eq!(production["following_brief"], true, "{status}");
    let human = stdout(repo.arc(&repo.root).args(["show", "briefed"]));
    assert!(
        human.contains("Produced: planned by Planner@high (brief v1), implemented by tester@max"),
        "{human}"
    );

    snapshotted_own_file(&repo, "unbriefed");
    repo.arc(&repo.root)
        .args(["integrate", "unbriefed", "--debt", "nobody looked"])
        .assert()
        .success();
    let plain = json_stdout(repo.arc(&repo.root).args(["status", "unbriefed", "--json"]));
    let plain_production = &plain["debt"]["production"];
    assert!(plain_production.get("planner").is_none(), "{plain}");
    assert!(plain_production.get("brief_version").is_none(), "{plain}");
    assert_eq!(
        plain_production["implementer"]["actor"], "tester",
        "{plain}"
    );
    assert_eq!(plain_production["following_brief"], false, "{plain}");
}

/// A planner who implements their own brief is following nobody's contract but
/// their own, and recording otherwise would invent a delegation that never
/// happened.
#[test]
fn following_brief_is_false_when_the_brief_author_implemented() {
    let repo = repo_forbidding_self_approval();
    stdout(repo.arc(&repo.root).args(["begin", "solo-brief"]));
    let brief = repo.home.join("solo-brief.md");
    fs::write(&brief, "do the thing\n").unwrap();
    repo.arc(&repo.root)
        .args([
            "brief",
            "solo-brief",
            "--title",
            "Contract",
            "--body-file",
            brief.to_str().unwrap(),
        ])
        .assert()
        .success();
    let worktree = repo.home.join(".worktrees").join("repo-solo-brief");
    repo.commit(&worktree, "work.txt", "work\n", "feat: work");
    stdout(repo.arc(&worktree).args(["snapshot", "solo-brief"]));
    repo.arc(&repo.root)
        .args(["integrate", "solo-brief", "--debt", "nobody looked"])
        .assert()
        .success();

    let status = json_stdout(
        repo.arc(&repo.root)
            .args(["status", "solo-brief", "--json"]),
    );
    let production = &status["debt"]["production"];
    assert_eq!(production["planner"]["actor"], "tester", "{status}");
    assert_eq!(production["following_brief"], false, "{status}");
}

/// An obligation recorded before production was kept says nothing about how the
/// work was produced, and reads as the independent review it always meant.
#[test]
fn a_debt_recorded_before_production_replays_without_inventing_one() {
    let repo = repo_forbidding_self_approval();
    let (change_id, _) = snapshotted_change_with_id(&repo, "pre-production");
    repo.arc(&repo.root)
        .args(["integrate", "pre-production", "--debt", "nobody looked"])
        .assert()
        .success();

    rewrite_event(&repo, &change_id, "debt-declared", |event| {
        event["missing"] = serde_json::json!("independent-review");
        event.as_object_mut().unwrap().remove("production");
    });

    let status = json_stdout(
        repo.arc(&repo.root)
            .args(["status", "pre-production", "--json"]),
    );
    assert_eq!(status["debt"]["missing"], "independent-review", "{status}");
    assert!(status["debt"].get("production").is_none(), "{status}");
    let human = stdout(repo.arc(&repo.root).args(["show", "pre-production"]));
    assert!(human.contains("Missing: independent-review"), "{human}");
    assert!(!human.contains("Produced:"), "{human}");
}

/// A queue reporting one total says how much is owed and nothing about what any
/// of it owes, which is exactly what decides which obligation to take next.
#[test]
fn the_inbox_and_catchup_split_their_debt_count_by_kind() {
    let repo = repo_forbidding_self_approval();
    snapshotted_own_file(&repo, "none-read");
    repo.arc(&repo.root)
        .args(["integrate", "none-read", "--debt", "nobody looked"])
        .assert()
        .success();
    let own = snapshotted_own_file(&repo, "self-read");
    repo.arc(&own)
        .args(["review", "self-read", "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "integrate",
            "self-read",
            "--debt",
            "only the author read it",
        ])
        .assert()
        .success();

    let inbox = json_stdout(repo.arc(&repo.root).args(["inbox", "--json"]));
    let split = inbox["debt-owed-by-kind"].as_array().unwrap();
    assert_eq!(split.len(), 2, "{inbox}");
    assert_eq!(split[0]["kind"], "nothing-read", "{inbox}");
    assert_eq!(split[0]["count"], 1, "{inbox}");
    assert_eq!(split[1]["kind"], "contributor-only", "{inbox}");
    assert_eq!(split[1]["count"], 1, "{inbox}");

    let text = stdout(repo.arc(&repo.root).args(["inbox"]));
    assert!(
        text.contains("by kind: nothing-read 1, contributor-only 1"),
        "{text}"
    );
    assert!(
        text.contains("debt: nothing-read; implemented by test (model not recorded)"),
        "{text}"
    );

    let catchup = stdout(repo.arc(&repo.root).args(["catchup"]));
    assert!(
        catchup.contains("2 outstanding (nothing-read 1, contributor-only 1)"),
        "{catchup}"
    );
}

/// A change whose snapshot and verdict both took the identity from git config,
/// the shape a session that exports no actor produces, integrated carrying
/// debt so an audit has an obligation to answer.
fn assumed_identity_debt(repo: &Repo, slug: &str) -> String {
    let change_id = opened_change_id(&stdout(repo.arc(&repo.root).args(["begin", slug])));
    let worktree = repo.home.join(".worktrees").join(format!("repo-{slug}"));
    repo.commit(&worktree, "work.txt", "work\n", "feat: work");
    stdout(
        repo.arc(&worktree)
            .env_remove("ARC_ACTOR")
            .env_remove("ARC_HARNESS")
            .env_remove("ARC_SESSION")
            .args(["snapshot", slug]),
    );
    repo.arc(&repo.root)
        .env_remove("ARC_ACTOR")
        .env_remove("ARC_HARNESS")
        .env_remove("ARC_SESSION")
        .args(["review", slug, "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["integrate", slug, "--debt", "no reviewer reachable"])
        .assert()
        .success();
    change_id
}

/// Where policy permits self-approval the audit is recorded, so the record is
/// the only thing left to tell a reader it was not independent. It has to name
/// both facts that make it so — the identity arc invented, and the patchset
/// that identity wrote — because the debt line alone reads as a formality.
#[test]
fn an_audit_by_the_assumed_author_names_the_match_and_leaves_the_debt_owed() {
    let repo = Repo::new();
    let change_id = assumed_identity_debt(&repo, "assumed-audit");
    let audited = repo
        .arc(&repo.root)
        .env_remove("ARC_ACTOR")
        .env_remove("ARC_HARNESS")
        .env_remove("ARC_SESSION")
        .args([
            "audit",
            &change_id,
            "--verdict",
            "approved",
            "--record-undischarged",
        ])
        .assert()
        .success();
    let out = audited.get_output();
    let warning = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(warning.contains("recorded as \"Tester\""), "{warning}");
    assert!(warning.contains("who is the author of ps-01"), "{warning}");
    assert!(
        warning.contains("identity assumed from git config"),
        "{warning}"
    );
    let recorded = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        recorded.contains("the debt still owes an independent review"),
        "{recorded}"
    );
}

/// The policy that refuses to invent an identity binds to the audit like any
/// other write, so the verdict a permissive repository records is refused here
/// instead.
#[test]
fn require_declared_actor_refuses_an_audit_from_an_assumed_identity() {
    let repo = Repo::new();
    let change_id = assumed_identity_debt(&repo, "declared-audit");
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/policy.toml"),
        "[policy]\nrequire_declared_actor = true\n",
    )
    .unwrap();
    repo.arc(&repo.root)
        .env_remove("ARC_ACTOR")
        .args([
            "audit",
            &change_id,
            "--verdict",
            "approved",
            "--record-undischarged",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("requires a declared actor"));
    let status = stdout(repo.arc(&repo.root).args(["status", &change_id]));
    assert!(status.contains("debt"), "{status}");
}

/// A reviewer who declared themselves and wrote none of the work is exactly
/// what the warning exists to distinguish, so it says nothing about them.
#[test]
fn an_audit_by_a_declared_reviewer_of_someone_elses_work_is_not_warned_about() {
    let repo = Repo::new();
    let change_id = integrated_debt(
        &repo,
        "declared-reviewer",
        "work.txt",
        "work\n",
        "no reviewer reachable",
    );
    let audited = repo
        .arc(&repo.root)
        .env("ARC_ACTOR", "reviewer")
        .args(["audit", &change_id, "--verdict", "approved"])
        .assert()
        .success();
    let warning = String::from_utf8_lossy(&audited.get_output().stderr).into_owned();
    assert!(!warning.contains("recorded as"), "{warning}");
    assert!(!warning.contains("assumed"), "{warning}");
}

fn bucket_has(inbox: &serde_json::Value, bucket: &str, change_id: &str) -> bool {
    inbox[bucket]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["change_id"] == change_id)
}

/// A current changes-requested or comment-only verdict still blocks the
/// waiver from satisfying approval, and stale waiver coverage does not
/// travel to a new head. Preservation cases for the waiver routing.
#[test]
fn waiver_never_overrides_a_refusing_verdict_or_a_stale_head() {
    let repo = repo_forbidding_self_approval();

    // Comment-only verdict on the patchset: no approval, no waiver routing.
    let (_, _) = snapshotted_change_with_id(&repo, "comment-only");
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Commenter")
        .args([
            "review",
            "comment-only",
            "--verdict",
            "comment-only",
            "--body",
            "notes",
        ])
        .assert()
        .success();
    // The refusal boundary holds: a debt cannot stand in for an approval a
    // refusing verdict blocks, so integration refuses.
    repo.arc(&repo.root)
        .args([
            "integrate",
            "comment-only",
            "--debt",
            "reviewer unavailable",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("missing or stale approval"));
    // Declaring debt standalone does not route to integration either.
    repo.arc(&repo.root)
        .args(["debt", "comment-only", "--reason", "reviewer unavailable"])
        .assert()
        .success();
    let status = json_stdout(repo.arc(&repo.root).args(["status", "comment-only"]));
    assert_eq!(status["ready_to_integrate"], false, "{status}");
    assert_eq!(status["next_action"], "comment-only", "{status}");
    // Absent: the flag is skipped when false, and a refusing verdict keeps
    // the waiver from satisfying approval.
    assert!(
        !status["approval_waived_by_debt"].as_bool().unwrap_or(false),
        "{status}"
    );

    // Fresh open change with debt, then a new head: the old waiver stops
    // affecting guidance the moment the head moves.
    let (_, _) = snapshotted_change_with_id(&repo, "waived-then-moved");
    repo.arc(&repo.root)
        .args([
            "debt",
            "waived-then-moved",
            "--reason",
            "reviewer unavailable",
        ])
        .assert()
        .success();
    let status = json_stdout(repo.arc(&repo.root).args(["status", "waived-then-moved"]));
    assert_eq!(status["approval_waived_by_debt"], true, "{status}");

    let worktree = repo.home.join(".worktrees").join("repo-waived-then-moved");
    repo.commit(&worktree, "later.txt", "later\n", "feat: later");
    repo.arc(&worktree)
        .args(["snapshot", "waived-then-moved"])
        .assert()
        .success();
    let status = json_stdout(repo.arc(&repo.root).args(["status", "waived-then-moved"]));
    assert!(
        !status["approval_waived_by_debt"].as_bool().unwrap_or(false),
        "stale waiver still flags: {status}"
    );
    assert_eq!(status["next_action"], "request_review", "{status}");
    assert_eq!(status["ready_to_integrate"], false, "{status}");
}

/// A clean change whose approval requirement is already satisfied by an
/// in-force waiver routes to integration: status says integrate with the
/// waiver flagged, check attaches no review-queue advisory, the inbox keeps
/// the ready-to-integrate lead row without a reviewer assignment, and the
/// debt survives into the audit queue. A later snapshot restores the ordinary
/// request_review path.
#[test]
fn declared_debt_routes_ready_change_to_integration() {
    let repo = repo_forbidding_self_approval();
    let (change_id, _) = snapshotted_change_with_id(&repo, "waived-ready");

    // Before the debt: no valid approval and request_review.
    let status = json_stdout(repo.arc(&repo.root).args(["status", "waived-ready"]));
    assert_eq!(status["ready_to_integrate"], false, "{status}");
    assert_eq!(status["next_action"], "request_review", "{status}");

    // Declaring the debt is the routine next step; it writes no verdict.
    repo.arc(&repo.root)
        .args(["debt", "waived-ready", "--reason", "reviewer unavailable"])
        .assert()
        .success();
    let status = json_stdout(repo.arc(&repo.root).args(["status", "waived-ready"]));
    assert_eq!(status["ready_to_integrate"], true, "{status}");
    assert_eq!(status["integrate_ready"], true, "{status}");
    assert_eq!(status["next_action"], "integrate", "{status}");
    assert_eq!(status["approval_waived_by_debt"], true, "{status}");
    // The debt record still exists: the waiver did not erase the obligation.
    // While the change is open the outstanding flag reads false by
    // construction (it gates on a closed, integrated change); the record
    // itself is what survives, and after integration it lands in the audit
    // queue below.
    assert_eq!(status["debt"]["missing"], "nothing-read", "{status}");
    assert_eq!(status["approval_waived_by_debt"], true, "{status}");

    // Check: exit 0 and no review-queue advisory, because review is not the
    // current action.
    let check = json_stdout(
        repo.arc(&repo.root)
            .args(["check", "waived-ready", "--json"]),
    );
    assert_eq!(check["exit_code"], 0, "{check}");
    let advisories = check["advisories"].as_array().unwrap();
    assert!(
        !advisories
            .iter()
            .any(|advisory| advisory["code"] == "review-queue"),
        "{check}"
    );

    // Inbox: the lead-facing ready row appears and no reviewer is assigned.
    let inbox = json_stdout(repo.arc(&repo.root).args(["inbox", "--json"]));
    assert!(
        bucket_has(&inbox, "ready-to-integrate", &change_id),
        "{inbox}"
    );
    assert!(
        !inbox["needs-review"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["change_id"] == change_id),
        "reviewer assignment reappeared: {inbox}"
    );

    // Integration works and the debt survives into the audit queue.
    repo.arc(&repo.root)
        .args(["integrate", "waived-ready"])
        .assert()
        .success()
        .stdout(predicates::str::contains("integrated:"));
    let inbox = json_stdout(repo.arc(&repo.root).args(["inbox", "--json"]));
    assert!(bucket_has(&inbox, "debt-owed", &change_id), "{inbox}");
}

/// The optional-review choice: for a current, snapshotted, non-iterating
/// change with no higher-priority work and no valid approval, ordinary scope
/// names the lead with debt first, policy-required scope names review alone,
/// and every higher-priority action still wins. Status and check are
/// read-only: the ledger and journal event counts do not move.
#[test]
fn review_options_route_the_lead_without_writing() {
    let policy = |repo: &Repo, danger: bool| {
        fs::create_dir_all(repo.root.join(".arc")).unwrap();
        let table = if danger {
            "[danger]\npaths = [\"dangerous.rs\"]\n"
        } else {
            ""
        };
        fs::write(
            repo.root.join(".arc/policy.toml"),
            format!("[policy]\nforbid_self_approval = true\n\n{table}"),
        )
        .unwrap();
        git(&repo.root, &["add", ".arc/policy.toml"]);
        git(&repo.root, &["commit", "-m", "policy"]);
    };
    let journal_dir_of =
        |repo: &Repo| PathBuf::from(stdout(repo.arc(&repo.root).args(["journal", "dir"])).trim());

    // Ordinary surface (declared table, change touches none of it):
    // next_actor is the lead and debt comes first.
    let repo = Repo::new();
    policy(&repo, true);
    stdout(repo.arc(&repo.root).args(["begin", "ordinary"]));
    let worktree = repo.home.join(".worktrees").join("repo-ordinary");
    repo.commit(&worktree, "safe.txt", "safe\n", "feat: safe");
    repo.arc(&worktree)
        .args(["snapshot", "ordinary"])
        .assert()
        .success();
    let status = json_stdout(repo.arc(&repo.root).args(["status", "ordinary"]));
    assert_eq!(status["next_action"], "declare_debt", "{status}");
    assert_eq!(
        status["review_options"],
        serde_json::json!(["declare_debt", "request_review"]),
        "{status}"
    );
    let review = json_stdout(repo.arc(&repo.root).args(["review", "ordinary", "--json"]));
    assert_eq!(review["schema"], "arc-review/5");
    assert_eq!(
        review["review_options"], status["review_options"],
        "{review}"
    );
    let review_text = stdout(repo.arc(&repo.root).args(["review", "ordinary"]));
    assert!(
        review_text.contains("Review options: declare_debt, request_review"),
        "{review_text}"
    );
    assert_eq!(status["danger"]["dangerous"], false, "{status}");
    let inbox = json_stdout(repo.arc(&repo.root).args(["inbox", "--json"]));
    let row = inbox["needs-review"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["next_actor"] == "lead")
        .unwrap_or_else(|| panic!("no lead row: {inbox}"));
    assert_eq!(
        row["review_options"],
        serde_json::json!(["declare_debt", "request_review"]),
        "{row}"
    );

    // Declared dangerous surface: review alone, no debt option.
    let repo = Repo::new();
    policy(&repo, true);
    stdout(repo.arc(&repo.root).args(["begin", "dangerous-surface"]));
    let worktree = repo.home.join(".worktrees").join("repo-dangerous-surface");
    repo.commit(&worktree, "dangerous.rs", "danger\n", "feat: danger");
    repo.arc(&worktree)
        .args(["snapshot", "dangerous-surface"])
        .assert()
        .success();
    let status = json_stdout(repo.arc(&repo.root).args(["status", "dangerous-surface"]));
    assert_eq!(status["next_action"], "request_review", "{status}");
    assert_eq!(
        status["review_options"],
        serde_json::json!(["request_review"]),
        "{status}"
    );

    // Undeclared danger table: unknown danger stays dangerous.
    let repo = Repo::new();
    policy(&repo, false);
    stdout(repo.arc(&repo.root).args(["begin", "unknown-danger"]));
    let worktree = repo.home.join(".worktrees").join("repo-unknown-danger");
    repo.commit(&worktree, "anything.txt", "x\n", "feat: x");
    repo.arc(&worktree)
        .args(["snapshot", "unknown-danger"])
        .assert()
        .success();
    let status = json_stdout(repo.arc(&repo.root).args(["status", "unknown-danger"]));
    assert_eq!(status["danger"]["rule"], "not-declared", "{status}");
    assert_eq!(status["next_action"], "request_review", "{status}");
    assert_eq!(
        status["review_options"],
        serde_json::json!(["request_review"]),
        "{status}"
    );

    // Current valid approval: empty options; integrate is the one action.
    let repo = Repo::new();
    policy(&repo, false);
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "approved", "--dangerous"]),
    );
    let worktree = repo.home.join(".worktrees").join("repo-approved");
    repo.commit(&worktree, "x.txt", "x\n", "feat: x");
    repo.arc(&worktree)
        .args(["snapshot", "approved"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Reviewer")
        .args(["review", "approved", "--verdict", "approved"])
        .assert()
        .success();
    let status = json_stdout(repo.arc(&repo.root).args(["status", "approved"]));
    assert_eq!(status["next_action"], "integrate", "{status}");
    let options = status["review_options"].as_array().map_or(0, Vec::len);
    assert_eq!(options, 0, "{status}");

    // A higher-priority action wins and options stay empty: a hold.
    let repo = Repo::new();
    policy(&repo, false);
    stdout(repo.arc(&repo.root).args(["begin", "held"]));
    let worktree = repo.home.join(".worktrees").join("repo-held");
    repo.commit(&worktree, "x.txt", "x\n", "feat: x");
    repo.arc(&worktree)
        .args(["snapshot", "held"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["hold", "held", "--reason", "waiting on upstream"])
        .assert()
        .success();
    let status = json_stdout(repo.arc(&repo.root).args(["status", "held"]));
    assert!(
        status["next_action"]
            .as_str()
            .unwrap()
            .starts_with("release_hold"),
        "{status}"
    );
    let options = status["review_options"].as_array().map_or(0, Vec::len);
    assert_eq!(options, 0, "{status}");

    // Iterating keeps its own behavior and names no options.
    let repo = Repo::new();
    policy(&repo, false);
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "iterating", "--iterating"]),
    );
    let worktree = repo.home.join(".worktrees").join("repo-iterating");
    repo.commit(&worktree, "x.txt", "x\n", "feat: x");
    repo.arc(&worktree)
        .args(["snapshot", "iterating"])
        .assert()
        .success();
    let status = json_stdout(repo.arc(&repo.root).args(["status", "iterating"]));
    assert_eq!(status["iterating"], true, "{status}");
    let options = status["review_options"].as_array().map_or(0, Vec::len);
    assert_eq!(options, 0, "{status}");

    // No patchset: nothing to review or declare debt on; options are empty
    // and the action is work, not a verdict.
    let repo = Repo::new();
    policy(&repo, false);
    stdout(repo.arc(&repo.root).args(["begin", "no-patchset"]));
    let status = json_stdout(repo.arc(&repo.root).args(["status", "no-patchset"]));
    let options = status["review_options"].as_array().map_or(0, Vec::len);
    assert_eq!(options, 0, "{status}");

    // Guidance is read-only: repeated status, inbox, and check calls write
    // no ledger or journal events.
    let repo = Repo::new();
    policy(&repo, false);
    let change_id = opened_change_id(&stdout(repo.arc(&repo.root).args(["begin", "readonly"])));
    let worktree = repo.home.join(".worktrees").join("repo-readonly");
    repo.commit(&worktree, "x.txt", "x\n", "feat: x");
    repo.arc(&worktree)
        .args(["snapshot", "readonly"])
        .assert()
        .success();
    let journal_dir = journal_dir_of(&repo);
    let journal_before = fs::read_to_string(journal_dir.join("events.jsonl"))
        .unwrap_or_default()
        .lines()
        .count();
    let ledger_before = event_count(&repo, &change_id);
    for _ in 0..3 {
        repo.arc(&repo.root)
            .args(["status", "readonly", "--json"])
            .assert()
            .success();
        repo.arc(&repo.root)
            .args(["inbox", "--json"])
            .assert()
            .success();
        // Exit 3 is check's no-valid-approval answer — the guidance itself.
        repo.arc(&repo.root)
            .args(["check", "readonly"])
            .assert()
            .failure()
            .code(3);
        repo.arc(&repo.root)
            .args(["check", "readonly", "--json"])
            .assert()
            .code(3);
    }
    let journal_after = fs::read_to_string(journal_dir.join("events.jsonl"))
        .unwrap_or_default()
        .lines()
        .count();
    assert_eq!(ledger_before, event_count(&repo, &change_id), "ledger grew");
    assert_eq!(journal_before, journal_after, "journal grew");

    // The debt choice writes nothing by itself; only arc debt does.
    repo.arc(&repo.root)
        .args(["status", "readonly"])
        .assert()
        .success();
    assert_eq!(ledger_before, event_count(&repo, &change_id), "ledger grew");
}

/// The audit approval gate refuses blocking findings, so a misspelled
/// `blocking` in an audit's batch is refused rather than read as absent.
#[test]
fn an_audit_refuses_a_finding_with_a_misspelled_blocking_field() {
    let repo = repo_forbidding_self_approval();
    self_approved_change(&repo, "misspelled");
    repo.arc(&repo.root)
        .args(["integrate", "misspelled", "--debt", "quota"])
        .assert()
        .success();

    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Reviewer")
        .args(["audit", "misspelled", "--verdict", "approved"])
        .args(["--findings-json", "-"])
        .write_stdin(r#"[{"severity": "major", "summary": "missed", "blocker": true}]"#)
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "unknown field `blocker`, which looks like a misspelling of `blocking`",
        ));
    let log = stdout(repo.arc(&repo.root).args(["log", "misspelled"]));
    assert!(!log.contains("audit-verdict-recorded"), "{log}");
}

#[test]
fn equivalent_imported_debt_reuses_its_backing_publication() {
    let source = repo_forbidding_self_approval();
    let worktree = unreviewed_change(&source, "imported-debt");
    stdout(source.arc(&worktree).args([
        "debt",
        "imported-debt",
        "--reason",
        "review obligation retained",
    ]));
    let bundle = source.home.join("debt-bundle.json");
    stdout(source.arc(&source.root).args([
        "export",
        "imported-debt",
        "--output",
        bundle.to_str().unwrap(),
    ]));
    let receiver = Repo::new();
    deliver_git_objects(&source, &receiver);
    stdout(
        receiver
            .arc(&receiver.root)
            .args(["import", bundle.to_str().unwrap()]),
    );
    let before =
        json_stdout(
            receiver
                .arc(&receiver.root)
                .args(["show", "imported-debt", "--json"]),
        );
    let id = before["debt"]["event_id"].as_str().unwrap();
    let loose = receiver
        .root
        .join(".git/arc/changes")
        .join(before["change_id"].as_str().unwrap())
        .join("events")
        .join(format!("{id}.json"));
    assert!(!loose.exists());
    for _ in 0..2 {
        receiver
            .arc(&receiver.root)
            .args([
                "debt",
                "imported-debt",
                "--reason",
                "review obligation retained",
            ])
            .assert()
            .success()
            .stdout(predicates::str::contains("debt already declared"));
        let after =
            json_stdout(
                receiver
                    .arc(&receiver.root)
                    .args(["show", "imported-debt", "--json"]),
            );
        assert_eq!(after["debt"]["event_id"], id);
        assert!(!loose.exists());
    }
}

#[test]
fn historical_producer_models_are_flagged_and_never_displayed_as_placeholders() {
    let repo = repo_forbidding_self_approval();
    let change = integrated_debt(
        &repo,
        "recorded-models",
        "work.txt",
        "work\n",
        "review is owed",
    );
    for model in [
        Some("unknown"),
        Some("<synthetic>"),
        Some("recording-key#low"),
        None,
        Some("m#high"),
    ] {
        rewrite_event(&repo, &change, "debt-declared", |event| {
            let identity = serde_json::json!({
                "actor": "writer",
                "harness": "codex",
                "session": "recording-key",
            });
            event["production"]["implementer"] = identity.clone();
            event["production"]["planner"] = identity;
            if let Some(model) = model {
                event["production"]["implementer"]["model"] = model.into();
                event["production"]["planner"]["model"] = model.into();
            }
        });
        let recorded = model == Some("m#high");
        let check_identity = |identity: &serde_json::Value| {
            assert_eq!(
                identity.get("model").and_then(serde_json::Value::as_str),
                model
            );
            if recorded {
                assert!(identity.get("model_recorded").is_none(), "{identity}");
            } else {
                assert_eq!(identity["model_recorded"], false, "{identity}");
            }
        };
        let catchup = json_stdout(repo.arc(&repo.root).args(["catchup", "--json"]));
        assert_eq!(catchup["schema"], "arc-catchup/12");
        let production = &catchup["ledger"]["debt-owed"][0]["debt_production"];
        check_identity(&production["implementer"]);
        check_identity(&production["planner"]);
        let explain = json_stdout(repo.arc(&repo.root).args(["explain", &change, "--json"]));
        assert_eq!(explain["schema"], "arc-explain/2");
        let debt = explain["coverage_at_acceptance"]["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["item"] == "debt")
            .unwrap();
        check_identity(&debt["production"]["implementer"]);
        let report = json_stdout(repo.arc(&repo.root).args(["workspace", "report", "--json"]));
        assert_eq!(report["schema"], "arc-workspace-report/3");
        let row = &report["sections"]["review_owed"][0];
        assert_eq!(row["implementer"].as_str(), model.or(Some("writer")));
        if recorded {
            assert!(row.get("model_recorded").is_none(), "{row}");
        } else {
            assert_eq!(row["model_recorded"], false, "{row}");
            for args in [
                vec!["catchup"],
                vec!["explain", &change],
                vec!["workspace", "report"],
            ] {
                let text = stdout(repo.arc(&repo.root).args(args));
                assert!(text.contains("codex (model not recorded)"), "{text}");
            }
        }
    }
}

/// Claim: a model the `--on-behalf-of` subject declares reaches the verdict and
/// its independence check, for a verdict and an audit alike, over `ARC_MODEL`.
/// Rejects recording another model and staying silent about a contributor on
/// that model, which let this spelling evade the warning `--model` draws.
#[test]
fn a_subject_declared_model_reaches_the_independence_check() {
    for audit in [false, true] {
        let repo = Repo::new();
        let worktree = snapshotted_change(&repo, "subject-model");
        repo.arc(&worktree)
            .args([
                "snapshot",
                "subject-model",
                "--amend",
                "ps-01",
                "--contributors",
                "codex:gpt-6.1-sol#xhigh",
            ])
            .assert()
            .success();
        if audit {
            repo.arc(&repo.root)
                .args(["integrate", "subject-model", "--debt", "owed"])
                .assert()
                .success();
        }
        let verb = if audit { "audit" } else { "review" };
        let output = repo
            .arc(&worktree)
            .env("ARC_MODEL", "claude-opus-5-5#high")
            .args(["--on-behalf-of", "codex:rev1:gpt-6.1-sol#high"])
            .args([verb, "subject-model", "--verdict", "approved"])
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("recorded under model \"gpt-6.1-sol#high\""),
            "{verb}: {stderr}"
        );
        let events = stdout(
            repo.arc(&repo.root)
                .args(["events", "--change", "subject-model"]),
        );
        assert!(
            events.contains("\"model\":\"gpt-6.1-sol#high\""),
            "{verb}: {events}"
        );
    }
}

/// Claim: a subject's declared model meets the rule a declared `--model` does.
/// Rejects recording a placeholder through the subject spelling.
#[test]
fn a_subject_declared_model_cannot_be_a_placeholder() {
    let repo = Repo::new();
    let worktree = snapshotted_change(&repo, "subject-placeholder");
    repo.arc(&worktree)
        .args(["--on-behalf-of", "codex:rev1:unknown"])
        .args(["review", "subject-placeholder", "--verdict", "approved"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("unknown"));
}

/// Claim: an event recorded for a `harness:id` subject never credits the
/// invoker's model to it. Rejects `ARC_MODEL`, which describes the invoker,
/// landing on an audit recorded for another session, where it would read as
/// the reviewer's model and misjudge independence.
#[test]
fn a_bare_subject_session_does_not_take_the_invoker_model() {
    let repo = Repo::new();
    let worktree = snapshotted_change(&repo, "bare-subject");
    repo.arc(&repo.root)
        .args(["integrate", "bare-subject", "--debt", "owed"])
        .assert()
        .success();
    repo.arc(&worktree)
        .env("ARC_MODEL", "claude-opus-5-5#high")
        .args(["--on-behalf-of", "codex:rev1"])
        .args(["audit", "bare-subject", "--verdict", "approved"])
        .assert()
        .success();
    let events = stdout(
        repo.arc(&repo.root)
            .args(["events", "--change", "bare-subject"]),
    );
    let audit = events
        .lines()
        .find(|line| line.contains("codex:rev1"))
        .unwrap();
    assert!(!audit.contains("claude-opus-5-5"), "{audit}");
}

/// Claim: a debt's mapped extent can be reaffirmed after a signed role
/// addition, reusing the exact backing event. Rejects comparing persisted
/// revisions with their mapped projection and reporting an unconfirmed receipt.
#[test]
fn mapped_debt_reaffirmation_confirms_the_unchanged_backing_event() {
    let repo = Repo::new();
    let key = super::rewrite::signing_key(&repo)
        .expect("mapped debt acceptance requires a sandbox signing key");
    stdout(repo.arc(&repo.root).args(["begin", "mapped-debt"]));
    let worktree = repo.home.join(".worktrees/repo-mapped-debt");
    repo.commit(&worktree, "work.txt", "work\n", "feat: work");
    stdout(
        repo.arc(&worktree)
            .args(["snapshot", "mapped-debt", "--solo"]),
    );
    let args = [
        "debt",
        "mapped-debt",
        "--kind",
        "independent-review",
        "--extent",
        "whole",
        "--reason",
        "independent reader unavailable",
    ];
    stdout(repo.arc(&worktree).args(args));
    let before = json_stdout(repo.arc(&worktree).args(["show", "mapped-debt", "--json"]));
    let debt_id = before["debt"]["event_id"].as_str().unwrap();
    let backing = repo
        .root
        .join(".git/arc/changes")
        .join(before["change_id"].as_str().unwrap())
        .join("events")
        .join(format!("{debt_id}.json"));
    let persisted = fs::read(&backing).unwrap();
    let old_head = repo.head(&worktree);
    let old_tree = git_out(&worktree, &["rev-parse", "HEAD^{tree}"]);
    super::rewrite::arc_signing(&repo, &key, &worktree)
        .args([
            "rewrite",
            "trailers",
            "--from",
            "HEAD",
            "--key",
            &key.fingerprint,
            "--append",
            "Orchestrated-by: codex:fixture-lead#high",
        ])
        .assert()
        .success();
    let head = repo.head(&worktree);
    assert_ne!(head, old_head);
    assert_eq!(git_out(&worktree, &["rev-parse", "HEAD^{tree}"]), old_tree);
    super::rewrite::git_signing(&worktree, &key, &["verify-commit", "HEAD"]);
    repo.arc(&worktree)
        .args(["snapshot", "mapped-debt", "--solo"])
        .assert()
        .success()
        .stdout(predicates::str::contains("unchanged"));
    let mapped = json_stdout(
        repo.arc(&worktree)
            .args(["status", "mapped-debt", "--json"]),
    );
    assert_eq!(mapped["debt_standing"], "declared", "{mapped}");
    assert_eq!(mapped["debt"]["extent"]["revision"], head, "{mapped}");
    assert_eq!(mapped["approval_waived_by_debt"], true, "{mapped}");
    let events_before = stdout(
        repo.arc(&worktree)
            .args(["events", "--change", "mapped-debt"]),
    );
    for _ in 0..2 {
        repo.arc(&worktree)
            .args(args)
            .assert()
            .success()
            .stdout(predicates::str::contains("debt already declared for ps-01"))
            .stdout(predicates::str::contains(format!("event: {debt_id}")));
        assert_eq!(fs::read(&backing).unwrap(), persisted);
        assert_eq!(
            stdout(
                repo.arc(&worktree)
                    .args(["events", "--change", "mapped-debt"])
            ),
            events_before
        );
    }
}

#[test]
fn resolve_batch_distinguishes_shipped_and_audit_dispositions_atomically() {
    use serde_json::json;
    let repo = repo_forbidding_self_approval();
    let slug = "batch-shipped";
    let wt = self_approved_change(&repo, slug);
    let open = file_minor_finding(&repo, &wt, slug, "open at shipment");
    let released = file_minor_finding(&repo, &wt, slug, "already fixed");
    stdout(
        repo.arc(&wt)
            .args(["resolve", slug, &released, "--status", "resolved"]),
    );
    stdout(
        repo.arc(&repo.root)
            .args(["integrate", slug, "--debt", "quota"]),
    );
    stdout(
        repo.arc(&repo.root)
            .env("ARC_ACTOR", "Reviewer")
            .args([
                "audit",
                slug,
                "--verdict",
                "changes-requested",
                "--findings-json",
                "-",
            ])
            .write_stdin(r#"[{"summary":"audit edge","severity":"minor"}]"#),
    );
    let show = || json_stdout(repo.arc(&repo.root).args(["show", slug, "--json"]));
    let before = show();
    let audit = before["audit_findings"]
        .as_object()
        .unwrap()
        .keys()
        .next()
        .unwrap();
    let mut batch = json!([
        {"finding":audit,"status":"obsolete","reason":"path removed"},
        {"finding":released,"status":"resolved","reason":"follow-up","commit":"HEAD"}
    ]);
    repo.arc(&repo.root)
        .args(["resolve", slug, "--batch-json", "-"])
        .write_stdin(batch.to_string())
        .assert()
        .failure()
        .stderr(predicates::str::contains("was resolved when change"));
    assert_eq!(show()["audit_findings"], before["audit_findings"]);
    batch[1]["finding"] = json!(open);
    stdout(
        repo.arc(&repo.root)
            .args(["resolve", slug, "--batch-json", "-"])
            .write_stdin(batch.to_string()),
    );
    let after = show();
    assert_eq!(
        after["audit_findings"][audit]["dispositions"][0]["evidence"],
        "path removed"
    );
    assert_eq!(after["findings"][&open]["dispositions"], json!([]));
    assert_eq!(
        after["findings"][&open]["after_integration"][0]["evidence"],
        "follow-up"
    );
    assert_eq!(after["findings"][&released], before["findings"][&released]);
}

#[test]
fn audit_assumed_authoring_warning_skips_corroborated_derived_and_names_assumed_author() {
    let repo = repo_forbidding_self_approval();

    // Case (a): corroborated derived session with recorded model (from `eval "$(arc env)"`).
    let session = "77777777-8888-9999-aaaa-bbbbbbbbbbbb";
    let day = repo.home.join(".codex/sessions/2026/09/18");
    fs::create_dir_all(&day).unwrap();
    fs::write(
        day.join(format!("rollout-2026-09-18T00-00-00-{session}.jsonl")),
        "{\"type\":\"turn_context\",\"payload\":{\"model\":\"gpt-5.6-sol\"}}\n",
    )
    .unwrap();
    stdout(
        repo.arc(&repo.root)
            .env_remove("ARC_ACTOR")
            .env("ARC_HARNESS", "codex")
            .env("ARC_SESSION", session)
            .args(["begin", "corroborated-author"]),
    );
    let wt_corr = repo.home.join(".worktrees/repo-corroborated-author");
    repo.commit(&wt_corr, "corr.rs", "ok\n", "feat: corroborated work");
    repo.arc(&wt_corr)
        .env_remove("ARC_ACTOR")
        .env("ARC_HARNESS", "codex")
        .env("ARC_SESSION", session)
        .args(["snapshot", "corroborated-author"])
        .assert()
        .success();
    repo.arc(&wt_corr)
        .env_remove("ARC_ACTOR")
        .env("ARC_HARNESS", "codex")
        .env("ARC_SESSION", session)
        .args(["review", "corroborated-author", "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "integrate",
            "corroborated-author",
            "--debt",
            "no reviewer reachable",
        ])
        .assert()
        .success();

    let corr_audit = repo
        .arc(&repo.root)
        .args([
            "--actor",
            "claude:reviewer-1",
            "--harness",
            "claude",
            "--model",
            "claude-opus-4-7",
            "audit",
            "corroborated-author",
            "--verdict",
            "approved",
        ])
        .output()
        .unwrap();
    assert!(
        corr_audit.status.success(),
        "{}",
        String::from_utf8_lossy(&corr_audit.stderr)
    );
    let corr_out = String::from_utf8_lossy(&corr_audit.stdout);
    let corr_err = String::from_utf8_lossy(&corr_audit.stderr);
    assert!(corr_out.contains("debt discharged"), "{corr_out}");
    assert!(
        !corr_err.contains("assumed the authoring identity"),
        "corroborated derived author should not emit assumed-authoring warning: {corr_err}"
    );
    assert!(
        !corr_err.contains("shows that a review happened"),
        "corroborated derived author should not emit non-independence warning: {corr_err}"
    );

    // Case (b): genuinely assumed GitFallback author names actor, patchset, source, and discharge.
    stdout(repo.arc(&repo.root).args(["begin", "assumed-git-author"]));
    let wt_git = repo.home.join(".worktrees/repo-assumed-git-author");
    repo.commit(&wt_git, "git.rs", "ok\n", "feat: git-fallback work");
    repo.arc(&wt_git)
        .env_remove("ARC_ACTOR")
        .env_remove("ARC_HARNESS")
        .env_remove("ARC_SESSION")
        .args(["snapshot", "assumed-git-author"])
        .assert()
        .success();
    repo.arc(&wt_git)
        .env_remove("ARC_ACTOR")
        .env_remove("ARC_HARNESS")
        .env_remove("ARC_SESSION")
        .args(["review", "assumed-git-author", "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "integrate",
            "assumed-git-author",
            "--debt",
            "no reviewer reachable",
        ])
        .assert()
        .success();

    let git_audit = repo
        .arc(&repo.root)
        .args([
            "--actor",
            "auditor",
            "audit",
            "assumed-git-author",
            "--verdict",
            "approved",
        ])
        .output()
        .unwrap();
    assert!(
        git_audit.status.success(),
        "{}",
        String::from_utf8_lossy(&git_audit.stderr)
    );
    let git_out = String::from_utf8_lossy(&git_audit.stdout);
    let git_err = String::from_utf8_lossy(&git_audit.stderr);
    assert!(git_out.contains("debt discharged"), "{git_out}");
    assert!(
        git_err.contains(
            "warning: arc assumed the authoring identity \"Tester\" on ps-01 from git config user.name"
        ),
        "{git_err}"
    );
    assert!(
        git_err.contains("recorded without --actor, --contributors, or --on-behalf-of"),
        "{git_err}"
    );
    assert!(
        git_err.contains("shows that a review happened and not that it was independent"),
        "{git_err}"
    );
    assert!(
        git_err.contains("debt discharge still applies under policy for a declared auditor"),
        "{git_err}"
    );

    // Case (c): uncorroborated derived session without model still warns with exact source.
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "assumed-derived-author"]),
    );
    let wt_uncorr = repo.home.join(".worktrees/repo-assumed-derived-author");
    repo.commit(&wt_uncorr, "uncorr.rs", "ok\n", "feat: uncorroborated work");
    repo.arc(&wt_uncorr)
        .env_remove("ARC_ACTOR")
        .env("ARC_HARNESS", "test")
        .env("ARC_SESSION", "session-a")
        .args(["snapshot", "assumed-derived-author"])
        .assert()
        .success();
    repo.arc(&wt_uncorr)
        .env_remove("ARC_ACTOR")
        .env("ARC_HARNESS", "test")
        .env("ARC_SESSION", "session-a")
        .args(["review", "assumed-derived-author", "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "integrate",
            "assumed-derived-author",
            "--debt",
            "no reviewer reachable",
        ])
        .assert()
        .success();

    let uncorr_audit = repo
        .arc(&repo.root)
        .args([
            "--actor",
            "auditor",
            "audit",
            "assumed-derived-author",
            "--verdict",
            "approved",
        ])
        .output()
        .unwrap();
    assert!(uncorr_audit.status.success());
    let uncorr_err = String::from_utf8_lossy(&uncorr_audit.stderr);
    assert!(
        uncorr_err.contains(
            "warning: arc assumed the authoring identity \"test:session-a\" on ps-01 from the harness session"
        ),
        "{uncorr_err}"
    );
    assert!(
        uncorr_err.contains("debt discharge still applies under policy for a declared auditor"),
        "{uncorr_err}"
    );
}
