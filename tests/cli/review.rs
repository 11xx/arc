use super::common::*;

fn disposition_change(repo: &Repo, slug: &str) -> String {
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/gates.toml"),
        "[gates.unit]\ncommand = \"true\"\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/gates.toml"]);
    git(&repo.root, &["commit", "-m", "test: add verification gate"]);
    opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        slug,
        "--no-worktree",
    ])))
}

fn finding_target(repo: &Repo, slug: &str) -> (String, String) {
    let output = stdout(repo.arc(&repo.root).args([
        "rounds",
        "finding",
        slug,
        "--summary",
        "the recorded finding",
    ]));
    let finding_id = output
        .lines()
        .find_map(|line| line.strip_prefix("finding: "))
        .unwrap()
        .to_string();
    let finding_event_id = output
        .lines()
        .find_map(|line| line.strip_prefix("event: "))
        .unwrap()
        .to_string();
    (finding_id, finding_event_id)
}

fn verification_event_id(repo: &Repo, slug: &str) -> String {
    repo.arc(&repo.root)
        .args(["verify", slug, "--gate", "unit"])
        .assert()
        .success();
    let event = stdout(repo.arc(&repo.root).args([
        "events",
        "--change",
        slug,
        "--type",
        "verification-recorded",
    ]))
    .lines()
    .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
    .next()
    .unwrap();
    event["event_id"].as_str().unwrap().to_string()
}

#[test]
fn disposition_evidence_event_round_trips_through_replay_and_timeline() {
    let repo = Repo::new();
    let slug = "disposition-evidence";
    disposition_change(&repo, slug);
    let (finding_id, _) = finding_target(&repo, slug);
    let evidence_event_id = verification_event_id(&repo, slug);

    repo.arc(&repo.root)
        .args([
            "resolve",
            slug,
            &finding_id,
            "--status",
            "resolved",
            "--evidence",
            "the passing gate supports this disposition",
            "--evidence-event",
            &evidence_event_id,
        ])
        .assert()
        .success();

    let state = json_stdout(repo.arc(&repo.root).args(["show", slug, "--json"]));
    assert_eq!(
        state["findings"][finding_id.as_str()]["dispositions"][0]["evidence_event_id"],
        evidence_event_id
    );
    assert_eq!(
        state["findings"][finding_id.as_str()]["dispositions"][0]["evidence"],
        "the passing gate supports this disposition"
    );

    let timeline = stdout(repo.arc(&repo.root).args(["log", slug]));
    assert!(
        timeline.contains(&format!("evidence event {evidence_event_id}")),
        "{timeline}"
    );
}

#[test]
fn disposition_refuses_a_nonverification_evidence_event() {
    let repo = Repo::new();
    let slug = "disposition-bad-kind";
    let change_id = disposition_change(&repo, slug);
    let (finding_id, finding_event_id) = finding_target(&repo, slug);
    let before = event_count(&repo, &change_id);

    repo.arc(&repo.root)
        .args([
            "resolve",
            slug,
            &finding_id,
            "--status",
            "resolved",
            "--evidence-event",
            &finding_event_id,
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("finding-added"))
        .stderr(predicates::str::contains("not a verification"));

    assert_eq!(event_count(&repo, &change_id), before);
}

#[test]
fn disposition_refuses_an_evidence_event_absent_from_the_change() {
    let repo = Repo::new();
    let slug = "disposition-missing-event";
    let change_id = disposition_change(&repo, slug);
    let (finding_id, _) = finding_target(&repo, slug);
    let before = event_count(&repo, &change_id);
    let absent_event_id = "01J00000000000000000000000";

    repo.arc(&repo.root)
        .args([
            "resolve",
            slug,
            &finding_id,
            "--status",
            "resolved",
            "--evidence-event",
            absent_event_id,
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("no event"))
        .stderr(predicates::str::contains("on change"))
        .stderr(predicates::str::contains("--evidence-event"));

    assert_eq!(event_count(&repo, &change_id), before);
}

#[test]
fn read_view_prints_verdict_history_and_body() {
    let repo = Repo::new();
    let (_, worktree, _) = change_with_patchset(&repo, "review-read");
    repo.arc(&worktree)
        .args([
            "review",
            "review-read",
            "--verdict",
            "approved",
            "--body",
            "The implementation is sound.",
        ])
        .assert()
        .success();

    repo.arc(&worktree)
        .args(["review", "review-read"])
        .assert()
        .success()
        .stdout(predicates::str::contains("Approved on `ps-01`"))
        .stdout(predicates::str::contains("The implementation is sound."));
}

#[test]
fn read_view_plainly_reports_no_verdict() {
    let repo = Repo::new();
    let (_, worktree, _) = change_with_patchset(&repo, "review-empty");

    repo.arc(&worktree)
        .args(["review", "review-empty"])
        .assert()
        .success()
        .stdout(predicates::str::contains("No verdicts recorded."))
        .stdout(predicates::str::contains(
            "Valid approval for current head: no",
        ));
}

#[test]
fn read_view_marks_approval_stale_after_new_snapshot() {
    let repo = Repo::new();
    let (_, worktree, _) = change_with_patchset(&repo, "review-stale");
    repo.arc(&worktree)
        .args(["review", "review-stale", "--verdict", "approved"])
        .assert()
        .success();
    repo.commit(
        &worktree,
        "later.txt",
        "later\n",
        "test: add later revision",
    );
    stdout(repo.arc(&worktree).args(["snapshot", "review-stale"]));

    repo.arc(&worktree)
        .args(["review", "review-stale"])
        .assert()
        .success()
        .stdout(predicates::str::contains("STALE for current head"));
}

#[test]
fn active_changes_requested_and_comment_only_verdicts_are_not_marked_stale() {
    let repo = Repo::new();
    let (_, worktree, _) = change_with_patchset(&repo, "review-active-non-approval");

    repo.arc(&worktree)
        .args([
            "review",
            "review-active-non-approval",
            "--verdict",
            "changes-requested",
            "--cause",
            "executor",
        ])
        .assert()
        .success();

    let shown = stdout(
        repo.arc(&worktree)
            .args(["show", "review-active-non-approval"]),
    );
    assert!(
        shown.contains("active for current head (changes requested)"),
        "{shown}"
    );
    assert!(!shown.contains("STALE for current head"), "{shown}");

    let reviewed = stdout(
        repo.arc(&worktree)
            .args(["review", "review-active-non-approval"]),
    );
    assert!(
        reviewed.contains("active for current head (changes requested)"),
        "{reviewed}"
    );
    assert!(!reviewed.contains("STALE for current head"), "{reviewed}");

    let status =
        json_stdout(
            repo.arc(&worktree)
                .args(["status", "review-active-non-approval", "--json"]),
        );
    assert_eq!(status["verdict"]["matches_current_head"], true, "{status}");
    assert_eq!(
        status["verdict"]["valid_for_current_head"], false,
        "{status}"
    );

    repo.arc(&worktree)
        .args([
            "review",
            "review-active-non-approval",
            "--verdict",
            "comment-only",
        ])
        .assert()
        .success();
    let comment_shown = stdout(
        repo.arc(&worktree)
            .args(["show", "review-active-non-approval"]),
    );
    assert!(
        comment_shown.contains("current for this head (comment only)"),
        "{comment_shown}"
    );
    assert!(
        !comment_shown.contains("STALE for current head"),
        "{comment_shown}"
    );

    // Moving past the patchset makes the verdict genuinely stale.
    repo.commit(&worktree, "next.txt", "next\n", "test: next revision");
    stdout(
        repo.arc(&worktree)
            .args(["snapshot", "review-active-non-approval"]),
    );
    let stale_shown = stdout(
        repo.arc(&worktree)
            .args(["show", "review-active-non-approval"]),
    );
    assert!(
        stale_shown.contains("STALE for current head"),
        "{stale_shown}"
    );
}

#[test]
fn read_view_json_has_versioned_schema() {
    let repo = Repo::new();
    let (_, worktree, _) = change_with_patchset(&repo, "review-json");
    let output = repo
        .arc(&worktree)
        .args(["review", "review-json", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let view: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(view["schema"], "arc-review/5");
}

#[test]
fn review_write_path_still_records_a_verdict() {
    let repo = Repo::new();
    let (_, worktree, _) = change_with_patchset(&repo, "review-write");

    repo.arc(&worktree)
        .args(["review", "review-write", "--verdict", "approved"])
        .assert()
        .success()
        .stdout(predicates::str::contains("verdict: Approved on ps-01"));
}

#[test]
fn changes_requested_requires_typed_causes_and_stats_tallies_them() {
    let repo = Repo::new();
    let (change_id, worktree, _) = change_with_patchset(&repo, "review-causes");
    let before = event_count(&repo, &change_id);

    repo.arc(&worktree)
        .args(["review", "review-causes", "--verdict", "changes-requested"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("--cause"));
    assert_eq!(event_count(&repo, &change_id), before);

    repo.arc(&worktree)
        .args([
            "review",
            "review-causes",
            "--verdict",
            "changes-requested",
            "--cause",
            "executor",
            "--cause",
            "brief",
            "--cause",
            "executor",
        ])
        .assert()
        .success();
    assert_eq!(event_count(&repo, &change_id), before + 1);

    let review = json_stdout(
        repo.arc(&worktree)
            .args(["review", "review-causes", "--json"]),
    );
    assert_eq!(
        review["verdicts"][0]["causes"],
        serde_json::json!(["brief", "executor"])
    );

    let stats =
        json_stdout(
            repo.arc(&repo.root)
                .args(["stats", "--change", "review-causes", "--json"]),
        );
    assert_eq!(
        stats["changes"][0]["review_rounds_by_cause"],
        serde_json::json!({"brief": 1, "executor": 1})
    );
    assert_eq!(
        stats["aggregate"]["review_rounds_by_cause"],
        serde_json::json!({"brief": 1, "executor": 1})
    );

    for verdict in ["approved", "comment-only"] {
        repo.arc(&worktree)
            .args([
                "review",
                "review-causes",
                "--verdict",
                verdict,
                "--cause",
                "brief",
            ])
            .assert()
            .failure()
            .stderr(predicates::str::contains(
                "--cause is only valid with --verdict changes-requested",
            ));
    }
    assert_eq!(event_count(&repo, &change_id), before + 1);
}

/// A reviewer reports on a revision, not on arc's patchset numbering. Making
/// the lead translate by hand is where a verdict gets bound to work nobody
/// reviewed, so a revision names its patchset directly.
#[test]
fn a_verdict_can_name_the_revision_that_was_reviewed() {
    let repo = Repo::new();
    let (_, worktree, first_head) = change_with_patchset(&repo, "review-by-revision");

    // A second patchset lands before the verdict for the first is recorded.
    repo.commit(&worktree, "later.txt", "later\n", "feat: later");
    repo.arc(&worktree)
        .args(["snapshot", "review-by-revision"])
        .assert()
        .success();

    repo.arc(&worktree)
        .args([
            "review",
            "review-by-revision",
            "--verdict",
            "approved",
            "--patchset",
            &first_head[..8],
        ])
        .assert()
        .success()
        .stdout(predicates::str::contains("ps-01"));

    // Recorded against what was read, so the newer patchset is still unapproved.
    let status = json_stdout(repo.arc(&worktree).args(["status", "review-by-revision"]));
    assert_eq!(status["verdict"]["patchset_id"], "ps-01");
    assert!(!status["verdict"]["valid_for_current_head"]
        .as_bool()
        .unwrap());
}

/// An unknown revision is refused rather than silently falling back to the
/// latest, which is the failure this flag exists to prevent.
#[test]
fn an_unknown_revision_is_refused_not_defaulted() {
    let repo = Repo::new();
    let (_, worktree, _) = change_with_patchset(&repo, "review-bad-revision");
    repo.arc(&worktree)
        .args([
            "review",
            "review-bad-revision",
            "--verdict",
            "approved",
            "--patchset",
            "deadbeef",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "no patchset has that id or revision",
        ));
}

#[test]
fn stacked_base_floor() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "first"]));
    let first_worktree = repo.home.join(".worktrees/repo-first");
    repo.commit(
        &first_worktree,
        "predecessor.txt",
        "predecessor\n",
        "test: add predecessor",
    );
    let predecessor_head = repo.head(&first_worktree);

    stdout(
        repo.arc(&repo.root)
            .args(["begin", "second", "--base", "arc/first"]),
    );
    let second_worktree = repo.home.join(".worktrees/repo-second");
    repo.commit(
        &second_worktree,
        "member.txt",
        "member\n",
        "test: add member",
    );
    stdout(repo.arc(&second_worktree).args(["snapshot", "second"]));

    let state: serde_json::Value = serde_json::from_str(&stdout(
        repo.arc(&second_worktree)
            .args(["show", "second", "--json"]),
    ))
    .unwrap();
    let patchset = state["patchsets"].as_array().unwrap().last().unwrap();
    assert_eq!(patchset["base"], predecessor_head);
    repo.arc(&second_worktree)
        .args(["diff", "second", "--stat"])
        .assert()
        .success()
        .stdout(predicates::str::contains("member.txt"))
        .stdout(predicates::str::contains("predecessor.txt").not());

    stdout(repo.arc(&repo.root).args(["begin", "ordinary"]));
    let ordinary_worktree = repo.home.join(".worktrees/repo-ordinary");
    repo.commit(
        &ordinary_worktree,
        "ordinary.txt",
        "ordinary\n",
        "test: add ordinary change",
    );
    stdout(repo.arc(&ordinary_worktree).args(["snapshot", "ordinary"]));

    let ordinary_state: serde_json::Value = serde_json::from_str(&stdout(
        repo.arc(&ordinary_worktree)
            .args(["show", "ordinary", "--json"]),
    ))
    .unwrap();
    let ordinary_patchset = ordinary_state["patchsets"]
        .as_array()
        .unwrap()
        .last()
        .unwrap();
    let ordinary_merge_base = git_out(&ordinary_worktree, &["merge-base", "HEAD", "master"]);
    assert_eq!(ordinary_patchset["base"], ordinary_merge_base);
}

/// An approval the gate lets stand still has to say what it is. Where the
/// reviewer is the identity that wrote the patchset — or one arc invented from
/// git config — the verdict is a review that happened, and naming the match at
/// the moment it is written is the only place a reader is guaranteed to see it.
#[test]
fn a_verdict_from_the_assumed_author_names_the_patchset_it_wrote() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "assumed-verdict"]));
    let worktree = repo.home.join(".worktrees").join("repo-assumed-verdict");
    repo.commit(&worktree, "work.txt", "work\n", "feat: work");
    stdout(
        repo.arc(&worktree)
            .env_remove("ARC_ACTOR")
            .env_remove("ARC_HARNESS")
            .env_remove("ARC_SESSION")
            .args(["snapshot", "assumed-verdict"]),
    );
    let reviewed = repo
        .arc(&repo.root)
        .env_remove("ARC_ACTOR")
        .env_remove("ARC_HARNESS")
        .env_remove("ARC_SESSION")
        .args(["review", "assumed-verdict", "--verdict", "approved"])
        .assert()
        .success();
    let warning = String::from_utf8_lossy(&reviewed.get_output().stderr).into_owned();
    assert!(warning.contains("recorded as \"Tester\""), "{warning}");
    assert!(warning.contains("who is the author of ps-01"), "{warning}");
    assert!(
        warning.contains("identity assumed from git config"),
        "{warning}"
    );
}

/// The distinction the warning draws is between a reviewer and an author, so a
/// declared reviewer of work somebody else snapshotted hears nothing.
#[test]
fn a_verdict_from_a_declared_reviewer_of_someone_elses_work_is_not_warned_about() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "declared-verdict"]));
    let worktree = repo.home.join(".worktrees").join("repo-declared-verdict");
    repo.commit(&worktree, "work.txt", "work\n", "feat: work");
    stdout(repo.arc(&worktree).args(["snapshot", "declared-verdict"]));
    let reviewed = repo
        .arc(&repo.root)
        .env("ARC_ACTOR", "reviewer")
        .args(["review", "declared-verdict", "--verdict", "approved"])
        .assert()
        .success();
    let warning = String::from_utf8_lossy(&reviewed.get_output().stderr).into_owned();
    assert!(!warning.contains("recorded as"), "{warning}");
}

/// A findings batch is read for named fields, so a misspelled `blocking`
/// would record a non-blocking finding that an approval could carry. A field
/// that looks like a misspelling of one the finding omits refuses the batch;
/// any other unknown field is ignored with a warning; a supplied `id` is
/// ignored silently because arc assigns finding IDs.
#[test]
fn findings_json_refuses_a_misspelled_field_and_warns_on_other_unknown_fields() {
    let repo = Repo::new();
    let (change_id, worktree, _) = change_with_patchset(&repo, "findings-fields");
    let review = |verdict: &str, batch: &str| {
        let mut command = repo.arc(&worktree);
        command.args(["review", "findings-fields", "--verdict", verdict]);
        if verdict == "changes-requested" {
            command.args(["--cause", "executor"]);
        }
        command
            .args(["--findings-json", "-"])
            .write_stdin(batch.to_string());
        command
    };

    let before = event_count(&repo, &change_id);
    review(
        "approved",
        r#"[{"severity": "major", "summary": "a defect", "blocker": true}]"#,
    )
    .assert()
    .failure()
    .stderr(predicates::str::contains(
        "finding 1 has unknown field `blocker`, which looks like a misspelling of `blocking`",
    ));
    assert_eq!(event_count(&repo, &change_id), before);

    review(
        "changes-requested",
        r#"[{"severity": "minor", "summary": "noted", "tool": "lint"}]"#,
    )
    .assert()
    .success()
    .stderr(predicates::str::contains(
        "warning: finding 1 has unknown field `tool`, which arc ignores (a finding reads blocking, severity, summary, body, anchor, tags, forge_sources)",
    ));
    assert_eq!(event_count(&repo, &change_id), before + 1);
    let findings =
        json_stdout(
            repo.arc(&worktree)
                .args(["findings", "findings-fields", "--format", "json"]),
        );
    assert_eq!(findings["findings"][0]["summary"], "noted", "{findings}");

    review(
        "comment-only",
        r#"[{"id": "F-1", "blocking": false, "severity": "note", "summary": "plain"}]"#,
    )
    .assert()
    .success()
    .stderr(predicates::str::contains("warning").not());
    assert_eq!(event_count(&repo, &change_id), before + 2);
}

/// An anchor is read for named fields too, so `line` for `line_start` would
/// record an anchor with no line. A field that looks like a misspelling of one
/// the anchor omits refuses the batch; any other unknown anchor field is
/// ignored with a warning naming the finding.
#[test]
fn findings_json_refuses_a_misspelled_anchor_field_and_warns_on_other_unknown_ones() {
    let repo = Repo::new();
    let (change_id, worktree, _) = change_with_patchset(&repo, "anchor-fields");
    let review = |anchor: &str| {
        let mut command = repo.arc(&worktree);
        command
            .args(["review", "anchor-fields", "--verdict", "comment-only"])
            .args(["--findings-json", "-"])
            .write_stdin(format!(
                r#"[{{"severity": "note", "summary": "anchored", "anchor": {anchor}}}]"#
            ));
        command
    };

    let before = event_count(&repo, &change_id);
    review(r#"{"path": "anchor-fields.txt", "line": 1}"#)
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "the anchor of finding 1 has unknown field `line`, which looks like a misspelling of `line_start`; rename or remove it (an anchor reads path, side, line_start, line_end, context)",
        ));
    review(r#"{"path": "anchor-fields.txt", "lines": "1-2"}"#)
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "which looks like a misspelling of `line_start` and `line_end`",
        ));
    assert_eq!(event_count(&repo, &change_id), before);

    review(r#"{"path": "anchor-fields.txt", "line_start": 1, "note": "first line"}"#)
        .assert()
        .success()
        .stderr(predicates::str::contains(
            "warning: the anchor of finding 1 has unknown field `note`, which arc ignores (an anchor reads path, side, line_start, line_end, context)",
        ));
    assert_eq!(event_count(&repo, &change_id), before + 1);
    let findings =
        json_stdout(
            repo.arc(&worktree)
                .args(["findings", "anchor-fields", "--format", "json"]),
        );
    let anchor = &findings["findings"][0]["anchor"];
    assert_eq!(anchor["path"], "anchor-fields.txt", "{findings}");
    assert_eq!(anchor["line_start"], 1, "{findings}");

    review(r#"{"path": "anchor-fields.txt", "side": "head", "line_start": 1, "line_end": 1, "context": "anchor-fields"}"#)
        .assert()
        .success()
        .stderr(predicates::str::contains("warning").not());
    assert_eq!(event_count(&repo, &change_id), before + 2);
}

/// What a refused review must leave as it was: the change's events, its latest
/// patchset with its contributors, whether an approval stands, and the
/// retention refs.
fn recorded(
    repo: &Repo,
    change_id: &str,
    slug: &str,
) -> (usize, serde_json::Value, serde_json::Value, String) {
    let status = json_stdout(repo.arc(&repo.root).args(["status", slug, "--json"]));
    (
        event_count(repo, change_id),
        status["latest_patchset"].clone(),
        status["has_valid_approval"].clone(),
        git_out(
            &repo.root,
            &[
                "for-each-ref",
                "--format=%(refname) %(objectname)",
                "refs/arc/",
            ],
        ),
    )
}

/// `review --snapshot` validates the findings batch and the verdict before it
/// records anything: a refused review leaves the patchsets, their
/// contributors, the standing approval, and the retention refs as they were,
/// even when its attribution would have recorded a new patchset.
#[test]
fn a_refused_review_snapshot_records_no_patchset() {
    let repo = Repo::new();
    let (change_id, worktree, _) = change_with_patchset(&repo, "refused-snapshot");
    repo.arc(&worktree)
        .env("ARC_ACTOR", "reviewer")
        .args(["review", "refused-snapshot", "--verdict", "approved"])
        .assert()
        .success();
    let observed = || recorded(&repo, &change_id, "refused-snapshot");
    let before = observed();
    assert_eq!(before.1["id"], "ps-01", "{}", before.1);
    assert_eq!(before.2, true, "the fixture's approval must stand");

    for (batch, refusal) in [
        (
            r#"[{"severity": "major", "summary": "a defect", "blocker": true}]"#,
            "which looks like a misspelling of `blocking`",
        ),
        (
            r#"[{"severity": "major", "summary": "a defect", "blocking": true}]"#,
            "cannot approve while recording blocking findings",
        ),
    ] {
        repo.arc(&worktree)
            .env("ARC_ACTOR", "reviewer")
            .args([
                "review",
                "refused-snapshot",
                "--snapshot",
                "--contributors",
                "codex-luna",
                "--verdict",
                "approved",
                "--findings-json",
                "-",
            ])
            .write_stdin(batch.to_string())
            .assert()
            .failure()
            .stderr(predicates::str::contains(refusal));
        assert_eq!(observed(), before, "{batch}");
    }
}

/// A close attempted between the patchset `review --snapshot` records and the
/// verdict it records cannot strand that patchset: either the close finds the
/// change busy and the review records both, or the review refuses having
/// recorded neither.
#[test]
fn a_close_attempted_while_review_snapshots_cannot_strand_a_patchset() {
    let repo = Repo::new();
    let (change_id, worktree, _) = change_with_patchset(&repo, "raced-review");
    repo.commit(&worktree, "more.txt", "more\n", "test: move the head");
    let before = recorded(&repo, &change_id, "raced-review");
    let release = repo.home.join("release-review");

    let (out, closed) = thread::scope(|scope| {
        let closer = scope.spawn(|| {
            let deadline = Instant::now() + Duration::from_secs(30);
            while event_count(&repo, &change_id) == before.0 {
                assert!(Instant::now() < deadline, "the review recorded no patchset");
                thread::sleep(Duration::from_millis(10));
            }
            let closed = repo
                .arc(&repo.root)
                .env("ARC_ACTOR", "codex-luna")
                .args(["close", "raced-review", "--abandoned"])
                .output()
                .unwrap();
            fs::write(&release, "").unwrap();
            closed
        });
        let out = repo
            .arc(&worktree)
            .env("ARC_ACTOR", "reviewer")
            .env("ARC_REVIEW_PAUSE", &release)
            .args([
                "review",
                "raced-review",
                "--snapshot",
                "--verdict",
                "comment-only",
            ])
            .output()
            .unwrap();
        (out, closer.join().unwrap())
    });

    let stderr = String::from_utf8_lossy(&out.stderr);
    let after = recorded(&repo, &change_id, "raced-review");
    if out.status.success() {
        assert!(
            !closed.status.success(),
            "the change closed between the snapshot and the verdict"
        );
        assert_eq!(
            after.1["head"],
            repo.head(&worktree).as_str(),
            "{}",
            after.1
        );
        let status = json_stdout(
            repo.arc(&repo.root)
                .args(["status", "raced-review", "--json"]),
        );
        assert_eq!(status["verdict"]["patchset_id"], after.1["id"], "{status}");
    } else {
        assert_eq!(
            after.1, before.1,
            "a refused review recorded a patchset: {stderr}"
        );
        assert_eq!(
            after.3, before.3,
            "a refused review left a retention ref: {stderr}"
        );
    }
}

/// The type of every event recorded on `change_id`, oldest first. Read from
/// the ledger files, so it holds when the target's declarations do not parse.
fn event_types(repo: &Repo, change_id: &str) -> Vec<String> {
    let mut paths: Vec<_> = fs::read_dir(event_dir(repo, change_id))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    paths.sort();
    paths
        .into_iter()
        .map(|path| {
            let event: serde_json::Value =
                serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
            event["event_type"].as_str().unwrap().to_string()
        })
        .collect()
}

/// What a review prints after it records is advice about a verdict that
/// already stands. A target policy that does not parse leaves that advice
/// unknown, not the review refused: the patchset, its retention ref, and the
/// verdict stay recorded, the command says so, and it succeeds.
#[test]
fn an_unreadable_target_policy_warns_after_review_records() {
    let repo = Repo::new();
    let (change_id, worktree, _) = change_with_patchset(&repo, "advisory-policy");
    repo.commit(&worktree, "more.txt", "more\n", "test: move the head");
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    repo.commit(
        &repo.root,
        ".arc/policy.toml",
        "[policy\n",
        "test: break the target policy",
    );
    let before = event_types(&repo, &change_id);

    let out = repo
        .arc(&worktree)
        .env("ARC_ACTOR", "reviewer")
        .args([
            "review",
            "advisory-policy",
            "--snapshot",
            "--verdict",
            "comment-only",
        ])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("patchset: ps-02"), "{stdout}");
    assert!(stdout.contains("verdict: CommentOnly on ps-02"), "{stdout}");
    assert!(stderr.contains("warning: "), "{stderr}");
    assert!(stderr.contains(".arc/policy.toml"), "{stderr}");
    let after = event_types(&repo, &change_id);
    assert_eq!(
        after[before.len()..],
        ["patchset-added".to_string(), "verdict-recorded".to_string()],
        "{after:?}"
    );
    assert!(
        git_out(&repo.root, &["for-each-ref", "refs/arc/"]).contains("ps-02"),
        "the recorded patchset lost its retention ref"
    );
}

/// A misspelled anchor field refuses the batch before `--snapshot` records the
/// head that moved, whatever the verdict.
#[test]
fn a_misspelled_anchor_field_refuses_review_snapshot_before_it_records() {
    let repo = Repo::new();
    let (change_id, worktree, _) = change_with_patchset(&repo, "anchor-snapshot");
    repo.commit(&worktree, "more.txt", "more\n", "test: move the head");
    let before = recorded(&repo, &change_id, "anchor-snapshot");
    assert_eq!(before.1["id"], "ps-01", "{}", before.1);

    repo.arc(&worktree)
        .args([
            "review",
            "anchor-snapshot",
            "--snapshot",
            "--verdict",
            "comment-only",
            "--findings-json",
            "-",
        ])
        .write_stdin(
            r#"[{"severity": "minor", "summary": "a note", "anchor": {"path": "more.txt", "line": 1}}]"#,
        )
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "the anchor of finding 1 has unknown field `line`, which looks like a misspelling of `line_start`",
        ));
    assert_eq!(recorded(&repo, &change_id, "anchor-snapshot"), before);
}

#[test]
fn two_anchor_scope_drift_lifecycle_across_snapshot_review_show_status_catchup_and_stats() {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/policy.toml"),
        "[danger]\npaths = [\"danger.rs\"]\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/policy.toml"]);
    git(&repo.root, &["commit", "-m", "test: declare danger path"]);

    let begin = stdout(repo.arc(&repo.root).args(["begin", "drift-lifecycle"]));
    let change_id = begin
        .lines()
        .find_map(|line| line.strip_prefix("change: "))
        .unwrap()
        .to_string();
    let worktree = PathBuf::from(
        begin
            .lines()
            .find_map(|line| line.strip_prefix("worktree: "))
            .unwrap(),
    );

    let brief_v1 = "## Scope\nInitial brief.\n\n```siblings\nchanged a.rs\nunaffected excluded.txt -- stay out\n```\n";
    repo.arc(&worktree)
        .args(["brief", "drift-lifecycle", "--body-file", "-"])
        .write_stdin(brief_v1)
        .assert()
        .success();

    // ps-01: 10 lines in a.rs. Pre-CR: no anchor, only current footprint.
    let ten_lines = (1..=10).map(|i| format!("line {i}\n")).collect::<String>();
    repo.commit(&worktree, "a.rs", &ten_lines, "feat: initial 10 lines");
    let snap1 = stdout(repo.arc(&worktree).args(["snapshot", "drift-lifecycle"]));
    assert!(
        snap1.contains("footprint: 1 file, +10/-0 (10 lines)"),
        "{snap1}"
    );
    assert!(!snap1.contains("drift ("), "{snap1}");

    let status1 = json_stdout(repo.arc(&worktree).args(["status", "drift-lifecycle"]));
    assert_eq!(status1["schema"], "arc-status/27");
    assert_eq!(status1["scope_drift"]["current"]["patchset_id"], "ps-01");
    assert_eq!(status1["scope_drift"]["current"]["total_lines"], 10);
    assert!(status1["scope_drift"]["change_anchor"].is_null());
    assert!(status1["scope_drift"]["brief_anchor"].is_null());
    assert!(status1["scope_drift"]["scope_expanded"].is_null());

    // First changes-requested verdict on ps-01 establishes change anchor.
    let cr1 = stdout(repo.arc(&worktree).env("ARC_ACTOR", "reviewer").args([
        "review",
        "drift-lifecycle",
        "--verdict",
        "changes-requested",
        "--cause",
        "executor",
    ]));
    assert!(
        cr1.contains("scope drift: 1 file, +10/-0 (10 lines); brief v1, 1 patchset(s) since brief"),
        "{cr1}"
    );
    assert!(
        cr1.contains("change anchor `ps-01` (brief v1): 10 -> 10 lines"),
        "{cr1}"
    );

    // ps-02: expand diff across new paths including declared [danger] and excluded sibling.
    let twenty_lines = (1..=20)
        .map(|i| format!("b line {i}\n"))
        .collect::<String>();
    let five_lines = "1\n2\n3\n4\n5\n";
    repo.commit(&worktree, "b.rs", &twenty_lines, "feat: add b.rs");
    repo.commit(&worktree, "danger.rs", five_lines, "feat: touch danger.rs");
    repo.commit(
        &worktree,
        "excluded.txt",
        five_lines,
        "feat: touch excluded.txt",
    );
    let snap2 = stdout(repo.arc(&worktree).args(["snapshot", "drift-lifecycle"]));
    assert!(
        snap2.contains("footprint: 4 files, +40/-0 (40 lines)"),
        "{snap2}"
    );
    assert!(
        snap2.contains("drift (change anchor `ps-01` (brief v1): 10 -> 40 lines (+30, 4.00x), 1 -> 4 files (+3 new))"),
        "{snap2}"
    );
    assert!(snap2.contains("new [danger] paths: danger.rs"), "{snap2}");

    // Re-brief v2 and snapshot ps-03 (same head, new brief_ref -> scope-expanded).
    let brief_v2 = "## Scope\nExpanded brief.\n\n```siblings\nchanged a.rs\nchanged b.rs\nunaffected excluded.txt -- stay out\n```\n";
    repo.arc(&worktree)
        .args([
            "brief",
            "drift-lifecycle",
            "--cause-note",
            "expand after review",
            "--body-file",
            "-",
        ])
        .write_stdin(brief_v2)
        .assert()
        .success();
    let snap3 = stdout(repo.arc(&worktree).args(["snapshot", "drift-lifecycle"]));
    assert!(snap3.contains("scope-expanded: yes"), "{snap3}");

    // Second changes-requested verdict on ps-03 creates distinct brief anchor.
    let cr2 = stdout(repo.arc(&worktree).env("ARC_ACTOR", "reviewer").args([
        "review",
        "drift-lifecycle",
        "--verdict",
        "changes-requested",
        "--cause",
        "brief",
    ]));
    assert!(cr2.contains("brief v2, 1 patchset(s) since brief"), "{cr2}");
    assert!(
        cr2.contains("change anchor `ps-01` (brief v1): 10 -> 40 lines (+30, 4.00x)"),
        "{cr2}"
    );
    assert!(
        cr2.contains("brief anchor `ps-03` (brief v2): 40 -> 40 lines"),
        "{cr2}"
    );
    assert!(cr2.contains("new [danger] paths: danger.rs"), "{cr2}");
    assert!(
        cr2.contains("excluded scope touched: excluded.txt"),
        "{cr2}"
    );

    // ps-04: add c.rs (10 more lines) under v2 so both anchors show non-zero growth.
    repo.commit(&worktree, "c.rs", &ten_lines, "feat: add c.rs");
    let snap4 = stdout(repo.arc(&worktree).args(["snapshot", "drift-lifecycle"]));
    assert!(
        snap4.contains("change anchor `ps-01` (brief v1): 10 -> 50 lines (+40, 5.00x)"),
        "{snap4}"
    );
    assert!(
        snap4.contains("brief anchor `ps-03` (brief v2): 40 -> 50 lines (+10, 1.25x)"),
        "{snap4}"
    );

    // Verify arc show (text & JSON), arc status, arc review --json, arc catchup (text & JSON), arc stats.
    let show_md = stdout(repo.arc(&worktree).args(["show", "drift-lifecycle"]));
    assert!(show_md.contains("## Scope drift"), "{show_md}");
    assert!(show_md.contains("Change anchor `ps-01`"), "{show_md}");
    assert!(show_md.contains("Brief anchor `ps-03`"), "{show_md}");
    assert!(show_md.contains("Scope expanded: yes"), "{show_md}");

    let show_json = json_stdout(
        repo.arc(&worktree)
            .args(["show", "drift-lifecycle", "--json"]),
    );
    assert_eq!(show_json["schema"], "arc-state/3");
    assert_eq!(show_json["scope_drift"]["scope_expanded"], true);
    assert_eq!(show_json["scope_drift"]["brief_version"], 2);
    assert_eq!(show_json["scope_drift"]["patchsets_since_brief"], 2);
    assert_eq!(
        show_json["scope_drift"]["change_anchor"]["anchor_patchset_id"],
        "ps-01"
    );
    assert_eq!(
        show_json["scope_drift"]["brief_anchor"]["anchor_patchset_id"],
        "ps-03"
    );
    assert_eq!(show_json["patchsets"][0]["footprint"]["files"], 1);

    let review_json =
        json_stdout(
            repo.arc(&worktree)
                .args(["review", "drift-lifecycle", "--json"]),
        );
    assert_eq!(review_json["schema"], "arc-review/5");
    assert_eq!(
        review_json["scope_drift"]["change_anchor"]["new_danger_paths"],
        serde_json::json!(["danger.rs"])
    );
    assert_eq!(
        review_json["scope_drift"]["brief_anchor"]["new_paths"],
        serde_json::json!(["c.rs"])
    );

    let catchup_text = stdout(repo.arc(&repo.root).args(["catchup"]));
    assert!(
        catchup_text.contains(&change_id) && catchup_text.contains("[scope-expanded]"),
        "{catchup_text}"
    );
    let catchup_json = json_stdout(repo.arc(&repo.root).args(["catchup", "--json"]));
    assert_eq!(catchup_json["schema"], "arc-catchup/12");
    let needs_review = catchup_json["ledger"]["needs-review"].as_array().unwrap();
    assert!(
        needs_review
            .iter()
            .any(|row| row["change_id"] == change_id && row["scope_expanded"] == true),
        "{catchup_json}"
    );

    let stats_json =
        json_stdout(
            repo.arc(&repo.root)
                .args(["stats", "--change", "drift-lifecycle", "--json"]),
        );
    assert_eq!(stats_json["schema"], "arc-stats/2");
    let row = &stats_json["changes"][0];
    assert_eq!(row["first_reviewed_lines"], 10);
    assert_eq!(row["final_lines"], 50);
    assert_eq!(row["post_review_growth_factor"], 5.0);
    assert_eq!(row["post_review_new_files"], 4);
    assert_eq!(row["brief_updated_after_review"], true);
}

#[test]
fn legacy_patchset_without_footprint_falls_back_on_single_views_and_never_forks_diff_in_catchup() {
    let repo = Repo::new();
    let (change_id, worktree, _) = change_with_patchset(&repo, "legacy-fp");
    repo.arc(&worktree)
        .env("ARC_ACTOR", "reviewer")
        .args([
            "review",
            "legacy-fp",
            "--verdict",
            "changes-requested",
            "--cause",
            "executor",
        ])
        .assert()
        .success();
    repo.commit(&worktree, "extra.txt", "1\n2\n3\n4\n", "feat: expand");
    stdout(repo.arc(&worktree).args(["snapshot", "legacy-fp"]));

    // Strip recorded `footprint` from every `patchset-added` event file to simulate legacy patchsets.
    for entry in fs::read_dir(event_dir(&repo, &change_id)).unwrap() {
        let path = entry.unwrap().path();
        let mut value: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        if value["event_type"] == "patchset-added" {
            if let Some(payload) = value.get_mut("payload").and_then(|p| p.as_object_mut()) {
                payload.remove("footprint");
            }
            fs::write(&path, serde_json::to_vec_pretty(&value).unwrap()).unwrap();
        }
    }

    // Single-change views fall back to live Git diff.
    let status = json_stdout(repo.arc(&worktree).args(["status", "legacy-fp"]));
    assert_eq!(status["scope_drift"]["current"]["files"], 2);
    assert_eq!(
        status["scope_drift"]["change_anchor"]["anchor_patchset_id"],
        "ps-01"
    );
    let stats =
        json_stdout(
            repo.arc(&repo.root)
                .args(["stats", "--change", "legacy-fp", "--json"]),
        );
    assert_eq!(stats["changes"][0]["first_reviewed_lines"], 1);
    assert_eq!(stats["changes"][0]["final_lines"], 5);
    assert_eq!(stats["changes"][0]["post_review_new_files"], 1);

    // Catchup never runs `git diff` even for legacy patchsets lacking footprint.
    let trace = repo.home.join("legacy-catchup-trace2.jsonl");
    stdout(
        repo.arc(&repo.root)
            .env("GIT_TRACE2_EVENT", &trace)
            .args(["catchup", "--json"]),
    );
    let diff_runs = fs::read_to_string(&trace)
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|event| event["event"] == "cmd_name" && event["name"] == "diff")
        .count();
    assert_eq!(
        diff_runs, 0,
        "catchup must never spawn git diff for legacy patchsets"
    );
}

fn assert_lead_handoff(repo: &Repo, cid: &str, finding: Option<&str>, action: &str) {
    let status = json_stdout(repo.arc(&repo.root).args(["status", cid]));
    assert_eq!(status["next_action"], action);
    assert!(status["review_options"]
        .as_array()
        .is_none_or(Vec::is_empty));
    assert_eq!(status["verdict"]["verdict"], "changes-requested");
    assert_eq!(status["integrate_ready"], false);
    assert_eq!(
        status["open_blocking_findings"],
        serde_json::json!(finding.as_slice())
    );
    let blockers = if finding.is_some() {
        serde_json::json!(["blocking-findings", "no-valid-approval"])
    } else {
        serde_json::json!(["no-valid-approval"])
    };
    assert_eq!(status["blockers"], blockers);
    repo.arc(&repo.root)
        .args(["check", cid])
        .assert()
        .code(if finding.is_some() { 2 } else { 3 });

    let inbox = json_stdout(repo.arc(&repo.root).args(["catchup", "--json"]));
    assert_eq!(
        inbox["ledger"]["changes-requested"][0]["next_actor"],
        "lead"
    );
    let resume = json_stdout(repo.arc(&repo.root).args(["catchup", cid, "--json"]));
    assert_eq!(resume["status"]["next_action"], action);
    assert_eq!(resume["status"]["blockers"], blockers);
    for command in ["show", "catchup"] {
        let text = stdout(repo.arc(&repo.root).args([command, cid]));
        let step = text
            .lines()
            .find(|line| line.contains("Next step:"))
            .unwrap();
        assert!(
            step.contains(action)
                && step.contains("lead")
                && step.contains(&format!("arc findings {cid}")),
            "{step}"
        );
        if action == "triage_round_limit" {
            assert!(step.contains(&format!("arc review-rounds {cid}")), "{step}");
        }
        if status["scope_drift"]["brief_advisory_triggers"].is_array() {
            assert!(step.contains("scope growth"), "{step}");
        }
        assert!(!step.contains("ask for a fresh verdict"), "{step}");
    }
}

#[test]
fn round_limit_handoff_survives_disposition_and_respects_overrides() {
    let repo = Repo::new();
    let cid = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "round-handoff",
        "--review-rounds",
        "3",
        "--no-worktree",
    ])));
    repo.commit(&repo.root, "work.txt", "v1\n", "feat: work");
    stdout(repo.arc(&repo.root).args(["snapshot", &cid]));
    let review = stdout(
        repo.arc(&repo.root)
            .env("ARC_ACTOR", "reviewer")
            .args([
                "review",
                &cid,
                "--verdict",
                "changes-requested",
                "--cause",
                "executor",
                "--findings-json",
                "-",
            ])
            .write_stdin(r#"[{"summary":"Fix","severity":"major","blocking":true}]"#),
    );
    let finding = review
        .lines()
        .find_map(|line| line.strip_prefix("finding: "))
        .unwrap();
    let status = || json_stdout(repo.arc(&repo.root).args(["status", &cid]));
    assert_eq!(status()["next_action"], "resolve_findings");

    // The opening declared a cap even though the repository did not.
    stdout(repo.arc(&repo.root).args(["rounds", "limit", &cid, "1"]));
    assert_eq!(status()["review_rounds"], 1);
    assert_lead_handoff(&repo, &cid, Some(finding), "triage_round_limit");
    stdout(
        repo.arc(&repo.root)
            .args(["resolve", &cid, finding, "--status", "obsolete"]),
    );
    assert_lead_handoff(&repo, &cid, None, "triage_round_limit");

    stdout(
        repo.arc(&repo.root)
            .args(["rounds", "limit", &cid, "unlimited"]),
    );
    assert_eq!(status()["next_action"], "changes-requested");
    let inbox = json_stdout(repo.arc(&repo.root).args(["catchup", "--json"]));
    assert_eq!(
        inbox["ledger"]["changes-requested"][0]["next_actor"],
        "implementer"
    );
    stdout(repo.arc(&repo.root).args(["rounds", "limit", &cid, "1"]));
    stdout(
        repo.arc(&repo.root)
            .args(["hold", &cid, "--reason", "waiting on upstream"]),
    );
    assert!(status()["next_action"]
        .as_str()
        .unwrap()
        .starts_with("release_hold:"));
}

/// Claim: when a declared `[policy]` scope-growth advisory threshold trips
/// under the current brief, `arc status` reports `next_action =
/// triage_scope_growth` with empty `review_options` and `arc inbox` routes
/// `needs-review` and `changes-requested` to `lead`; recording a new brief
/// version and snapshot clears routing while keeping cumulative
/// `scope_expanded` visible; and approval/integration remain unblocked.
#[test]
fn scope_growth_advisory_routes_status_and_inbox_to_lead_and_resets_on_brief_update() {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/policy.toml"),
        "[policy]\nforbid_self_approval = true\nscope_growth_advisory_factor = 2.0\nscope_growth_advisory_lines = 20\n\n[danger]\npaths = [\"work.txt\"]\n",
    )
    .unwrap();
    fs::write(repo.root.join("work.txt"), "seed\n").unwrap();
    git(&repo.root, &["add", ".arc/policy.toml", "work.txt"]);
    git(&repo.root, &["commit", "-m", "chore: seed growth policy"]);

    let cid = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "growth-route",
        "--review-rounds",
        "3",
        "--no-worktree",
    ])));
    stdout(
        repo.arc(&repo.root)
            .args(["brief", &cid, "--body-file", "-"])
            .write_stdin("# Brief v1\n\nInitial bounded scope.\n"),
    );
    let ten_lines: String = (1..=10).map(|i| format!("l{i}\n")).collect();
    repo.commit(&repo.root, "work.txt", &ten_lines, "feat: v1");
    stdout(repo.arc(&repo.root).args(["snapshot", &cid]));

    // Round 1 CR on ps-01 (10 lines).
    let rev1 = stdout(
        repo.arc(&repo.root)
            .env("ARC_ACTOR", "reviewer")
            .args([
                "review",
                &cid,
                "--verdict",
                "changes-requested",
                "--cause",
                "executor",
                "--findings-json",
                "-",
            ])
            .write_stdin(r#"[{"summary":"Fix v1","severity":"major","blocking":true}]"#),
    );
    let f1 = rev1
        .lines()
        .find_map(|line| line.strip_prefix("finding: "))
        .unwrap();

    // Expand diff from 10 to 40 lines (+30 >= 20, 4.0x >= 2.0x) on ps-02.
    let forty_lines: String = (1..=40).map(|i| format!("l{i}\n")).collect();
    repo.commit(&repo.root, "work.txt", &forty_lines, "fix: expand diff");
    stdout(repo.arc(&repo.root).args([
        "resolve", &cid, f1, "--status", "resolved", "--commit", "HEAD",
    ]));
    stdout(repo.arc(&repo.root).args(["snapshot", &cid]));

    // (1) Post-repair bloated ps-02 -> status `triage_scope_growth`, inbox `lead` (not `reviewer`).
    let status_bloated = json_stdout(repo.arc(&repo.root).args(["status", &cid, "--json"]));
    assert_eq!(
        status_bloated["next_action"], "triage_scope_growth",
        "{status_bloated}"
    );
    assert!(
        status_bloated["review_options"]
            .as_array()
            .is_none_or(Vec::is_empty),
        "{status_bloated}"
    );
    assert!(
        !status_bloated["scope_drift"]["brief_advisory_triggers"]
            .as_array()
            .unwrap()
            .is_empty(),
        "{status_bloated}"
    );
    let inbox_bloated = json_stdout(repo.arc(&repo.root).args(["catchup", "--json"]));
    assert_eq!(
        inbox_bloated["ledger"]["needs-review"][0]["next_actor"], "lead",
        "{inbox_bloated}"
    );

    // (2) CR #2 on bloated ps-02 with open blocking finding -> still `triage_scope_growth`
    // and inbox `changes-requested` routes to `lead` (not `implementer`).
    let rev2 = stdout(
        repo.arc(&repo.root)
            .env("ARC_ACTOR", "reviewer")
            .args([
                "review",
                &cid,
                "--verdict",
                "changes-requested",
                "--cause",
                "executor",
                "--findings-json",
                "-",
            ])
            .write_stdin(r#"[{"summary":"Still bloated","severity":"major","blocking":true}]"#),
    );
    let f2 = rev2
        .lines()
        .find_map(|line| line.strip_prefix("finding: "))
        .unwrap();
    assert_lead_handoff(&repo, &cid, Some(f2), "triage_scope_growth");
    // Both guards apply at round two. Disposing the finding changes neither.
    stdout(repo.arc(&repo.root).args(["rounds", "limit", &cid, "2"]));
    assert_lead_handoff(&repo, &cid, Some(f2), "triage_round_limit");
    stdout(
        repo.arc(&repo.root)
            .args(["resolve", &cid, f2, "--status", "obsolete"]),
    );
    assert_lead_handoff(&repo, &cid, None, "triage_round_limit");
    stdout(repo.arc(&repo.root).args(["rounds", "limit", &cid, "3"]));
    assert_lead_handoff(&repo, &cid, None, "triage_scope_growth");

    stdout(
        repo.arc(&repo.root)
            .args(["rounds", "limit", &cid, "unlimited"]),
    );
    assert_eq!(
        json_stdout(repo.arc(&repo.root).args(["status", &cid]))["next_action"],
        "triage_scope_growth"
    );

    // (3) A fresh brief and snapshot clear routing but retain cumulative expansion.
    stdout(
        repo.arc(&repo.root)
            .args([
                "brief",
                &cid,
                "--cause-note",
                "Re-scoped after lead triage",
                "--body-file",
                "-",
            ])
            .write_stdin("# Brief v2\n\nExplicitly re-scoped after lead triage.\n"),
    );
    stdout(repo.arc(&repo.root).args(["snapshot", &cid]));

    let status_rebased = json_stdout(repo.arc(&repo.root).args(["status", &cid, "--json"]));
    assert_eq!(
        status_rebased["next_action"], "request_review",
        "{status_rebased}"
    );
    assert_eq!(
        status_rebased["scope_drift"]["scope_expanded"], true,
        "{status_rebased}"
    );
    assert!(
        status_rebased["scope_drift"]
            .get("brief_advisory_triggers")
            .is_none(),
        "{status_rebased}"
    );
    let inbox_rebased = json_stdout(repo.arc(&repo.root).args(["catchup", "--json"]));
    assert_eq!(
        inbox_rebased["ledger"]["needs-review"][0]["next_actor"], "reviewer",
        "{inbox_rebased}"
    );

    // (4) Approval on a growth-tripped change STILL allows integration unchanged.
    git(&repo.root, &["checkout", "master"]);
    let cid2 = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "growth-approved",
        "--no-worktree",
    ])));
    repo.commit(&repo.root, "work.txt", &ten_lines, "feat: v1");
    stdout(repo.arc(&repo.root).args(["snapshot", &cid2]));
    stdout(repo.arc(&repo.root).env("ARC_ACTOR", "reviewer").args([
        "review",
        &cid2,
        "--verdict",
        "changes-requested",
        "--cause",
        "executor",
    ]));
    repo.commit(&repo.root, "work.txt", &forty_lines, "fix: expand");
    stdout(repo.arc(&repo.root).args(["snapshot", &cid2]));
    let st_before = json_stdout(repo.arc(&repo.root).args(["status", &cid2, "--json"]));
    assert_eq!(
        st_before["next_action"], "triage_scope_growth",
        "{st_before}"
    );

    // Independent approval clears readiness and integrates without being blocked by scope drift.
    stdout(repo.arc(&repo.root).env("ARC_ACTOR", "reviewer").args([
        "review",
        &cid2,
        "--verdict",
        "approved",
    ]));
    let st_approved = json_stdout(repo.arc(&repo.root).args(["status", &cid2, "--json"]));
    assert_eq!(st_approved["next_action"], "integrate", "{st_approved}");
    assert_eq!(st_approved["integrate_ready"], true, "{st_approved}");
    repo.arc(&repo.root)
        .args(["check", &cid2])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["integrate", &cid2])
        .assert()
        .success();
}

#[test]
fn resolve_batch_refuses_bad_items_and_duplicate_aliases_before_writing() {
    use serde_json::json;
    let repo = Repo::new();
    let slug = "invalid-batch";
    let change = disposition_change(&repo, slug);
    let (first, alias) = finding_target(&repo, slug);
    let (second, _) = finding_target(&repo, slug);
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "closed-home", "--target", "master"]),
    );
    stdout(
        repo.arc(&repo.root)
            .args(["close", "closed-home", "--abandoned"]),
    );
    let good = json!({"finding": first, "status": "obsolete", "reason": "duplicate"});
    let before = event_count(&repo, &change);
    let reject = |input: String| {
        repo.arc(&repo.root)
            .args(["resolve", slug, "--batch-json", "-"])
            .write_stdin(input.clone())
            .assert()
            .failure()
            .stdout("");
        assert_eq!(event_count(&repo, &change), before, "{input}");
    };
    for input in [
        "[]",
        "{}",
        "[",
        "[null]",
        r#"[["id","obsolete","why",null,null,null,null]]"#,
    ] {
        reject(input.into());
    }
    for bad in [
        good.clone(),
        json!({"finding":alias, "status":"resolved", "reason":"same finding"}),
        json!({"finding":"absent", "status":"resolved", "reason":"typo"}),
        json!({"finding":second, "status":"closed", "reason":"unknown"}),
        json!({"finding":second, "status":"disputed"}),
        json!({"finding":second, "status":"resolved", "reason":" \t "}),
        json!({"finding":second, "status":"resolved", "reason":"why", "typo":true}),
        json!({"finding":second, "status":"resolved", "reason":"why", "commit":"missing-ref"}),
        json!({"finding":second, "status":"resolved", "reason":"why", "evidence_event":alias}),
        json!({"finding":second, "status":"obsolete", "reason":"why", "to":slug}),
        json!({"finding":second, "status":"deferred", "reason":"why"}),
        json!({"finding":second, "status":"deferred", "reason":"why", "to":slug}),
        json!({"finding":second, "status":"deferred", "reason":"why", "to":"missing-home"}),
        json!({"finding":second, "status":"deferred", "reason":"why", "to":"closed-home"}),
    ] {
        reject(json!([good, bad]).to_string());
    }
    for extra in [
        vec![&*first],
        vec!["--status", "obsolete"],
        vec!["--evidence", "shared"],
    ] {
        repo.arc(&repo.root)
            .args(["resolve", slug, "--batch-json", "-"])
            .args(extra)
            .write_stdin(json!([good]).to_string())
            .assert()
            .code(2);
    }
    assert_eq!(event_count(&repo, &change), before);
}

#[test]
fn resolve_batch_checks_each_role_and_deferral_and_preserves_local_evidence() {
    use serde_json::json;
    let repo = Repo::new();
    let slug = "batch-home";
    let change = disposition_change(&repo, slug);
    let (first, _) = finding_target(&repo, slug);
    let verified = verification_event_id(&repo, slug);
    let safety = stdout(repo.arc(&repo.root).args([
        "rounds",
        "finding",
        slug,
        "--summary",
        "protect data",
        "--blocking",
        "--tag",
        "data-safety",
    ]));
    let second = safety
        .lines()
        .find_map(|line| line.strip_prefix("finding: "))
        .unwrap();
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "later", "--target", "master"]),
    );
    let before = event_count(&repo, &change);
    let batch = json!([
        {"finding":first, "status":"accepted-risk", "reason":"gate covers the main case","evidence_event":verified},
        {"finding":second, "status":"deferred", "reason":"needs a migration","to":"later","override_data_safety":"isolated fixture"}
    ]);
    for role in ["implementer", "reviewer"] {
        repo.arc(&repo.root)
            .env("ARC_ROLE", role)
            .args(["resolve", slug, "--batch-json", "-"])
            .write_stdin(batch.to_string())
            .assert()
            .code(9);
    }
    for (key, value) in [
        ("override_data_safety", json!(null)),
        ("override_data_safety", json!(" ")),
        ("commit", json!("HEAD")),
    ] {
        let mut invalid = batch.clone();
        invalid[1][key] = value;
        repo.arc(&repo.root)
            .args(["resolve", slug, "--batch-json", "-"])
            .write_stdin(invalid.to_string())
            .assert()
            .failure();
    }
    assert_eq!(event_count(&repo, &change), before);
    let path = repo.home.join("batch.json");
    fs::write(&path, batch.to_string()).unwrap();
    let report = stdout(
        repo.arc(&repo.root)
            .args(["resolve", slug, "--batch-json"])
            .arg(&path),
    );
    assert_eq!(event_count(&repo, &change), before + 2);
    let ids: Vec<_> = report
        .lines()
        .filter_map(|line| line.strip_prefix("event: "))
        .collect();
    assert_eq!(ids.len(), 2);
    assert!(ids[0] < ids[1]);
    let state = json_stdout(repo.arc(&repo.root).args(["show", slug, "--json"]));
    for (i, id) in [first.as_str(), second].into_iter().enumerate() {
        let entry = &state["findings"][id]["dispositions"][0];
        assert_eq!(entry["event_id"], ids[i]);
        assert_eq!(entry["status"], batch[i]["status"]);
        assert_eq!(entry["evidence"], batch[i]["reason"]);
        assert_eq!(entry["gating_eligible"], true);
    }
    assert_eq!(
        state["findings"][&first]["dispositions"][0]["evidence_event_id"],
        verified
    );
    assert_eq!(
        state["findings"][second]["dispositions"][0]["deferral"]["data_safety_override"],
        "isolated fixture"
    );
}

pub(super) fn guarded_change() -> (Repo, std::path::PathBuf, String) {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    repo.commit(
        &repo.root,
        ".arc/policy.toml",
        "[policy]\nscope_growth_advisory_factor = 2.0\nscope_growth_advisory_lines = 10\n",
        "test: declare growth policy",
    );
    let id = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "guarded",
        "--review-rounds",
        "1",
    ])));
    let work = repo.home.join(".worktrees/repo-guarded");
    stdout(
        repo.arc(&work)
            .args(["brief", &id, "--body-file", "-"])
            .write_stdin("CANARY"),
    );
    repo.commit(&work, "work", "one\n", "test: first");
    stdout(repo.arc(&work).arg("snapshot"));
    stdout(
        repo.arc(&work)
            .env("ARC_ACTOR", "reviewer")
            .args([
                "review",
                &id,
                "--verdict",
                "changes-requested",
                "--cause",
                "executor",
                "--findings-json",
                "-",
            ])
            .write_stdin(r#"[{"summary":"CANARY","severity":"major","blocking":true}]"#),
    );
    repo.commit(&work, "work", &"two\n".repeat(40), "test: grow");
    stdout(repo.arc(&work).arg("snapshot"));
    (repo, work, id)
}

#[test]
fn guard_decisions_bind_independently_and_preserve_authority() {
    let (repo, work, id) = guarded_change();
    let before = json_stdout(repo.arc(&work).args(["status", &id]));
    assert_eq!(before["next_action"], "triage_round_limit");
    let guards = &before["review_guards"];
    assert_eq!(guards["round_limit"]["state"], "pending");
    assert_eq!(guards["scope_growth"]["state"], "pending");
    let rationale = keep_rationale(&repo, &work, &id);
    let token = guards["scope_growth"]["token"].as_str().unwrap();
    let decide = |basis: &str| {
        let mut cmd = repo.arc(&work);
        cmd.args([
            "rounds",
            "guard",
            &id,
            "scope-growth",
            "narrow-repair",
            "--basis",
            basis,
            "--rationale-event",
            &rationale,
        ]);
        cmd
    };
    for role in ["implementer", "reviewer"] {
        decide(token)
            .env("ARC_ROLE", role)
            .assert()
            .failure()
            .stderr(predicates::str::contains("requires lead"));
    }
    decide(guards["round_limit"]["token"].as_str().unwrap())
        .assert()
        .failure();
    decide(&token[..8]).assert().failure();
    let mut command = decide(token);
    let output = stdout(command.env("ARC_ACTOR", "first-lead"));
    let event = output.trim().strip_prefix("event: ").unwrap();
    decide(token).assert().failure();

    let next = |args: &[&str]| {
        json_stdout(
            repo.arc(&work)
                .env("ARC_HARNESS", "second")
                .env("ARC_SESSION", "session-b")
                .env("ARC_ACTOR", "new-lead")
                .args(args),
        )
    };
    let after = next(&["status", &id]);
    let choices = &after["review_guards"];
    assert_eq!(choices["round_limit"], guards["round_limit"]);
    assert_eq!(choices["scope_growth"]["actor"], "first-lead");
    assert_eq!(choices["scope_growth"]["state"], "decided");
    assert_eq!(
        choices["scope_growth"]["prerequisite"],
        "verify-narrower-repair"
    );
    assert_eq!(choices["history"][0]["rationale_event"], rationale);
    assert_eq!(choices["history"][0]["basis"], guards["basis"]);
    assert_eq!(choices["history"][0]["standing"], "current");
    assert_eq!(
        choices["history"][0]["performed_by_events"],
        serde_json::json!([])
    );
    for key in [
        "next_action",
        "review_options",
        "has_valid_approval",
        "ready_to_integrate",
        "integrate_ready",
        "blockers",
        "approval_waived_by_debt",
        "verdict",
        "findings",
        "open_blocking_findings",
        "reviewed_with_findings",
        "debt",
        "debt_outstanding",
        "review_rounds",
        "review_rounds_completed",
    ] {
        assert_eq!(after[key], before[key], "{key}");
    }
    assert_eq!(
        next(&["catchup", &id, "--json"])["status"]["review_guards"],
        *choices
    );
    assert_eq!(next(&["show", &id, "--json"])["review_guards"], *choices);
    assert_eq!(
        next(&["catchup", "--json"])["ledger"]["needs-review"][0]["review_guards"],
        *choices
    );
    for args in [
        vec!["catchup", "--startup", "--json"],
        vec!["catchup", "--startup", "--subject-only", &id, "--json"],
    ] {
        let view = next(&args);
        assert_eq!(view["guards"]["round_decision"]["state"], "pending");
        assert_eq!(view["guards"]["growth_decision"]["event"], event);
        assert_eq!(view["guards"]["growth_decision"]["action"], "narrow-repair");
        assert!(!view.to_string().contains("CANARY"));
        assert!(!view.to_string().contains("first-lead"));
        let text = stdout(repo.arc(&work).args(&args[..args.len() - 1]));
        assert!(text.len() <= 8192 && !text.contains("CANARY") && text.contains("narrow-repair"));
    }
    stdout(
        repo.arc(&work)
            .env("ARC_ACTOR", "reviewer")
            .args([
                "review",
                &id,
                "--verdict",
                "changes-requested",
                "--cause",
                "executor",
                "--findings-json",
                "-",
            ])
            .write_stdin(r#"[{"summary":"new refusal","severity":"major","blocking":true}]"#),
    );
    let fresh = next(&["status", &id]);
    assert_eq!(
        fresh["review_guards"]["history"][0]["standing"],
        "invalidated"
    );
    assert_eq!(fresh["review_guards"]["scope_growth"]["state"], "pending");
    assert_eq!(fresh["review_guards"]["round_limit"]["state"], "pending");
    assert_eq!(fresh["next_action"], "triage_round_limit");
    decide(token).assert().failure();
    for verb in ["show", "status"] {
        assert_eq!(
            next(&[verb, &id, "--json", "--at", event])["review_guards"],
            *choices
        );
    }
}

pub(super) fn keep_rationale(repo: &Repo, work: &Path, id: &str) -> String {
    stdout(repo.arc(work).args([
        "keep",
        id,
        "--kind",
        "constraint",
        "--body",
        "RATIONALE_CANARY",
    ]))
    .split_whitespace()
    .last()
    .unwrap()
    .to_string()
}

#[test]
fn guard_decisions_reject_replaced_scope_limit_snapshot_and_policy() {
    let (repo, work, id) = guarded_change();
    let rationale = keep_rationale(&repo, &work, &id);
    let status = || json_stdout(repo.arc(&work).args(["status", &id]));
    let mut previous = status();
    for kind in ["limit", "policy", "snapshot", "brief"] {
        let token = previous["review_guards"]["scope_growth"]["token"]
            .as_str()
            .unwrap();
        let decide = || {
            let mut cmd = repo.arc(&work);
            cmd.args([
                "rounds",
                "guard",
                &id,
                "scope-growth",
                "revise-scope",
                "--basis",
                token,
                "--rationale-event",
                &rationale,
            ]);
            cmd
        };
        decide().assert().success();
        match kind {
            "limit" => {
                stdout(repo.arc(&work).args(["rounds", "limit", &id, "1"]));
            }
            "policy" => repo.declare_gates_locally("[policy]\nscope_growth_advisory_lines=9\n"),
            "snapshot" => {
                repo.commit(&work, "work", &"three\n".repeat(40), "fix: equal footprint");
                stdout(repo.arc(&work).arg("snapshot"));
            }
            _ => {
                let verdict = previous["review_guards"]["basis"]["verdict_event"]
                    .as_str()
                    .unwrap();
                stdout(
                    repo.arc(&work)
                        .args([
                            "brief",
                            &id,
                            "--caused-by",
                            &format!("verdict:{verdict}"),
                            "--body-file",
                            "-",
                        ])
                        .write_stdin("Scope revision"),
                );
            }
        }
        decide().assert().failure();
        let current = status();
        let guards = &current["review_guards"];
        assert_eq!(
            guards["scope_growth"]["state"], "pending",
            "{kind}: {guards}"
        );
        assert_ne!(guards["scope_growth"]["token"], token);
        let last = guards["history"].as_array().unwrap().last().unwrap();
        assert_eq!(last["standing"], "invalidated");
        if kind == "brief" {
            assert!(guards["history"].as_array().unwrap()[..3]
                .iter()
                .all(|h| h["performed_by_events"] == serde_json::json!([])));
            assert_eq!(
                last["performed_by_events"][0],
                guards["basis"]["brief_event"]
            );
            assert!(last["prerequisite"].is_null());
        }
        previous = current;
    }
}

#[test]
fn guard_decisions_track_only_exact_effects_and_leave_the_other_guard_pending() {
    let (repo, work, id) = guarded_change();
    let home = opened_change_id(&stdout(repo.arc(&repo.root).args(["begin", "follow-up"])));
    let rationale = keep_rationale(&repo, &work, &id);
    let status = || json_stdout(repo.arc(&work).args(["status", &id]));
    let before = status();
    let basis = before["review_guards"]["scope_growth"]["token"]
        .as_str()
        .unwrap();
    let finding = before["findings"][0]["id"].as_str().unwrap();
    let decide = |target: &str, reason: &str| {
        let mut cmd = repo.arc(&work);
        cmd.args([
            "rounds",
            "guard",
            &id,
            "scope-growth",
            "split-follow-up",
            "--basis",
            basis,
            "--finding",
            target,
            "--home",
            &home,
            "--rationale-event",
            reason,
        ]);
        cmd
    };
    decide("not-a-finding", &rationale).assert().failure();
    decide(finding, &rationale[..8]).assert().failure();
    decide(finding, &rationale).assert().success();
    let intended = status();
    assert_eq!(intended["findings"], before["findings"]);
    assert_eq!(
        intended["review_guards"]["scope_growth"]["prerequisite"],
        "record-named-deferrals"
    );
    stdout(repo.arc(&work).args([
        "resolve", &id, finding, "--status", "deferred", "--to", &home,
    ]));
    let after = status();
    let history = &after["review_guards"]["history"][0];
    assert_eq!(history["home"]["reference"], home);
    assert_eq!(history["performed_by_events"].as_array().unwrap().len(), 1);
    assert!(history["prerequisite"].is_null());
    assert_eq!(after["review_guards"]["round_limit"]["state"], "pending");
    assert_eq!(after["next_action"], "triage_round_limit");
}

#[test]
fn guard_decisions_leave_debt_and_review_equal_to_an_undecided_twin() {
    fn run(decided: bool) -> Vec<serde_json::Value> {
        let (repo, work, id) = guarded_change();
        let rationale = keep_rationale(&repo, &work, &id);
        stdout(
            repo.arc(&work)
                .args(["debt", &id, "--reason", "independent review outstanding"]),
        );
        let status = || json_stdout(repo.arc(&work).args(["status", &id]));
        let initial = status();
        assert_eq!(initial["debt"]["reason"], "independent review outstanding");
        if decided {
            for (guard, key) in [
                ("scope-growth", "scope_growth"),
                ("round-limit", "round_limit"),
            ] {
                let basis = initial["review_guards"][key]["token"].as_str().unwrap();
                stdout(repo.arc(&work).args([
                    "rounds",
                    "guard",
                    &id,
                    guard,
                    "further-review",
                    "--basis",
                    basis,
                    "--rationale-event",
                    &rationale,
                ]));
            }
            let view = json_stdout(repo.arc(&work).args(["catchup", "--startup", "--json"]));
            assert_eq!(view["guards"]["decision"], "lead-decided");
        }
        let capture = || {
            let report = status();
            let mut row = serde_json::json!({});
            for field in [
                "ready_to_integrate",
                "blockers",
                "review_rounds_completed",
                "has_valid_approval",
                "approval_waived_by_debt",
                "debt_outstanding",
                "debt_standing",
                "next_action",
                "review_options",
            ] {
                row[field] = report[field].clone();
            }
            row["reason"] = report["debt"]["reason"].clone();
            row["verdict"] = report["verdict"]["verdict"].clone();
            row["findings"] = serde_json::json!(report["findings"]
                .as_array()
                .unwrap()
                .iter()
                .map(|f| &f["status"])
                .collect::<Vec<_>>());
            row
        };
        let before = capture();
        stdout(
            repo.arc(&work)
                .env("ARC_ACTOR", "reviewer")
                .args([
                    "review",
                    &id,
                    "--verdict",
                    "changes-requested",
                    "--cause",
                    "executor",
                    "--findings-json",
                    "-",
                ])
                .write_stdin(r#"[{"summary":"new refusal","severity":"major","blocking":true}]"#),
        );
        let after = capture();
        if decided {
            let current = status();
            for history in current["review_guards"]["history"].as_array().unwrap() {
                assert_eq!(history["standing"], "invalidated");
                assert_eq!(
                    history["performed_by_events"][0],
                    current["review_guards"]["basis"]["verdict_event"]
                );
            }
        }
        vec![before, after]
    }
    assert_eq!(run(true), run(false));
}

#[cfg(debug_assertions)]
#[test]
fn guard_decisions_recheck_the_threshold_after_waiting_for_the_transition_lock() {
    let (repo, work, id) = guarded_change();
    let rationale = keep_rationale(&repo, &work, &id);
    let status = json_stdout(repo.arc(&work).args(["status", &id]));
    let token = status["review_guards"]["scope_growth"]["token"]
        .as_str()
        .unwrap();
    let before = event_count(&repo, &id);
    let lock = hold_transition_lock(&repo, &id);
    let mut child = spawn_arc_paused_on_lock(
        &repo,
        &work,
        &[
            "rounds",
            "guard",
            &id,
            "scope-growth",
            "narrow-repair",
            "--basis",
            token,
            "--rationale-event",
            &rationale,
        ],
        &id,
        &[],
    );
    repo.declare_gates_locally("[policy]\nscope_growth_advisory_lines=9\n");
    drop(lock);
    release_lock_wait(&mut child);
    assert!(!wait_for_exit(&mut child).success());
    assert!(child_stderr(&mut child).contains("stale"));
    assert_eq!(event_count(&repo, &id), before);
}

// --- Independent first verdicts (A2) end-to-end CLI suite ---

struct SiblingBundle {
    name: String,
    replica_id: String,
    path: PathBuf,
}

fn replica_id_of(repo: &Repo) -> String {
    let out = json_stdout(repo.arc(&repo.root).args(["replica", "id", "--json"]));
    out["repository_id"].as_str().unwrap().to_string()
}

fn export_change_bundle(repo: &Repo, out_dir: &Path, change: &str, name: &str) -> SiblingBundle {
    let path = out_dir.join(format!("{name}.json"));
    stdout(repo.arc(&repo.root).args([
        "replica",
        "bundle",
        "export",
        change,
        "--output",
        path.to_str().unwrap(),
    ]));
    SiblingBundle {
        name: name.to_string(),
        replica_id: replica_id_of(repo),
        path,
    }
}

fn enroll_publishers(
    receiver: &Repo,
    sources: &[(&str, &str)],
    trusted_ids: &[&str],
    roles_by_origin: &[(&str, &[&str])],
) {
    let _ = replica_id_of(receiver);
    let mut policy = String::from("[replica]\n");
    policy.push_str(&format!(
        "trusted_review_replicas = {}\n",
        serde_json::to_string(trusted_ids).unwrap()
    ));
    let default_roles = [
        "facts",
        "review-input",
        "review-authority",
        "waiver",
        "rewrite",
    ];
    let actors = ["author", "reader", "reader2", "reader3", "local-reviewer"];
    for (principal, source_id) in sources {
        policy.push_str("[[replica.publishers]]\n");
        policy.push_str(&format!("principal = \"{principal}\"\n"));
        policy.push_str(&format!("source_replica_id = \"{source_id}\"\n"));
        for (_, origin_id) in sources {
            let roles = roles_by_origin
                .iter()
                .find(|(id, _)| id == origin_id)
                .map(|(_, roles)| *roles)
                .unwrap_or(&default_roles[..]);
            policy.push_str("[[replica.publishers.origins]]\n");
            policy.push_str(&format!("replica_id = \"{origin_id}\"\n"));
            policy.push_str(&format!(
                "roles = {}\n",
                serde_json::to_string(roles).unwrap()
            ));
            policy.push_str(&format!(
                "actors = {}\n",
                serde_json::to_string(&actors).unwrap()
            ));
        }
    }
    receiver.declare_gates_locally(&policy);
}

fn import_bundle_from(receiver: &Repo, bundle: &SiblingBundle) {
    let digest = hex::encode(Sha256::digest(fs::read(&bundle.path).unwrap()));
    receiver
        .arc(&receiver.root)
        .args([
            "replica",
            "bundle",
            "import",
            bundle.path.to_str().unwrap(),
            "--publisher",
            &bundle.name,
            "--received-sha256",
            &digest,
        ])
        .assert()
        .success();
}

fn setup_subject_source() -> (Repo, String, String, SiblingBundle) {
    let source = Repo::new();
    let change_id = opened_change_id(&stdout(
        source
            .arc(&source.root)
            .env("ARC_ACTOR", "author")
            .args(["begin", "subject"]),
    ));
    let work = source.home.join(".worktrees/repo-subject");
    source.commit(&work, "edit.txt", "value\n", "feat: edit");
    stdout(
        source
            .arc(&work)
            .env("ARC_ACTOR", "author")
            .args(["snapshot", "subject", "--solo"]),
    );
    let head = source.head(&work);
    let snap = export_change_bundle(&source, &source.home, "subject", "src");
    (source, change_id, head, snap)
}

fn prepare_receiver(
    source: &Repo,
    branch_head: &str,
    src_bundle: &SiblingBundle,
    deliveries: &[&SiblingBundle],
    trusted: Option<&[&str]>,
    roles_by_origin: &[(&str, &[&str])],
) -> Repo {
    let receiver = Repo::new();
    deliver_git_objects(source, &receiver);
    git(
        &receiver.root,
        &["update-ref", "refs/heads/arc/subject", branch_head],
    );
    let mut sources: Vec<(&str, &str)> =
        vec![(src_bundle.name.as_str(), src_bundle.replica_id.as_str())];
    for bundle in deliveries {
        if !sources
            .iter()
            .any(|(_, id)| *id == bundle.replica_id.as_str())
        {
            sources.push((bundle.name.as_str(), bundle.replica_id.as_str()));
        }
    }
    let all_ids: Vec<&str> = sources.iter().map(|(_, id)| *id).collect();
    let trusted_ids = trusted.unwrap_or(&all_ids);
    enroll_publishers(&receiver, &sources, trusted_ids, roles_by_origin);
    for bundle in deliveries {
        import_bundle_from(&receiver, bundle);
    }
    receiver
}

fn review_on(repo: &Repo, verdict: &str, actor: &str, extra: &[&str]) -> String {
    std::thread::sleep(Duration::from_millis(5));
    let mut args = vec!["review", "subject", "--verdict", verdict];
    if verdict == "changes-requested" {
        args.extend(["--cause", "executor"]);
    }
    args.extend(extra);
    let out = stdout(repo.arc(&repo.root).env("ARC_ACTOR", actor).args(args));
    out.lines()
        .find_map(|line| line.strip_prefix("event: "))
        .unwrap()
        .to_string()
}

fn make_reviewed_sibling(
    source: &Repo,
    branch_head: &str,
    src_bundle: &SiblingBundle,
    name: &str,
    verdict: &str,
    actor: &str,
    extra: &[&str],
) -> (SiblingBundle, String) {
    let sib = prepare_receiver(source, branch_head, src_bundle, &[src_bundle], None, &[]);
    let event_id = review_on(&sib, verdict, actor, extra);
    (
        export_change_bundle(&sib, &source.home, "subject", name),
        event_id,
    )
}

#[test]
fn first_verdict_emits_empty_supersedes_and_refuses_corroborates_without_standing_tips() {
    let repo = Repo::new();
    let (change_id, work, _) = change_with_patchset(&repo, "first-rel");
    let before = event_count(&repo, &change_id);

    // Refuses --relation corroborates when no eligible verdict stands yet.
    repo.arc(&work)
        .env("ARC_ACTOR", "reviewer")
        .args([
            "review",
            &change_id,
            "--verdict",
            "approved",
            "--relation",
            "corroborates",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "--relation corroborates requires a standing eligible verdict to corroborate",
        ));
    assert_eq!(event_count(&repo, &change_id), before);

    // Default first verdict writes explicit Supersedes { observed: [] } and renders clearly.
    let write_out = stdout(repo.arc(&work).env("ARC_ACTOR", "reviewer").args([
        "review",
        &change_id,
        "--verdict",
        "approved",
    ]));
    assert!(
        write_out.contains("relation: initial (no prior verdicts observed)"),
        "{write_out}"
    );
    let shown = json_stdout(repo.arc(&work).args(["show", &change_id, "--json"]));
    assert_eq!(
        shown["verdicts"][0]["relation"],
        serde_json::json!({"kind": "supersedes", "observed": []})
    );
    let read_out = stdout(repo.arc(&work).args(["review", &change_id]));
    assert!(
        read_out.contains("relation: initial (no prior verdicts observed)"),
        "{read_out}"
    );

    // Receipt ingestion on a fresh change also emits Supersedes { observed: [] }.
    let (rec_change, rec_work, _) = change_with_patchset(&repo, "first-receipt");
    let template_raw =
        stdout(
            repo.arc(&rec_work)
                .args(["receipt", "template", "--verdict", &rec_change]),
        );
    let mut receipt: serde_json::Value = serde_json::from_str(&template_raw).unwrap();
    receipt["reviewer"] = serde_json::json!({
        "harness": "codex",
        "session": "01a12b77-6c25-7c01-b325-6e5e44523cc4",
        "model": "fixture-other#high",
    });
    receipt["items"][0]["verdict"] = serde_json::json!("approved");
    receipt["items"][0]["body"] = serde_json::json!("read the whole change");
    let receipt_path = repo.home.join("first-verdict-receipt.json");
    fs::write(&receipt_path, serde_json::to_vec_pretty(&receipt).unwrap()).unwrap();
    stdout(
        repo.arc(&rec_work)
            .args(["review", "--receipt", receipt_path.to_str().unwrap()]),
    );
    let rec_shown = json_stdout(repo.arc(&rec_work).args(["show", &rec_change, "--json"]));
    assert_eq!(
        rec_shown["verdicts"][0]["relation"],
        serde_json::json!({"kind": "supersedes", "observed": []})
    );
}

#[test]
fn independent_first_verdicts_across_trusted_stores_require_explicit_resolution() {
    let (source, _change_id, head, snap) = setup_subject_source();

    // Strict chronological (ULID) order:
    // 1. left_app (approved)
    // 2. right_app (approved)
    // 3. neg_req (changes-requested)
    // 4. later_app (approved)
    // 5. neg_req2 (changes-requested)
    let (left_app, _left_id) =
        make_reviewed_sibling(&source, &head, &snap, "left-app", "approved", "reader", &[]);
    let (right_app, _right_id) = make_reviewed_sibling(
        &source,
        &head,
        &snap,
        "right-app",
        "approved",
        "reader2",
        &[],
    );
    let (neg_req, neg_req_id) = make_reviewed_sibling(
        &source,
        &head,
        &snap,
        "neg-req",
        "changes-requested",
        "reader",
        &[],
    );
    let (later_app, later_app_id) = make_reviewed_sibling(
        &source,
        &head,
        &snap,
        "later-app",
        "approved",
        "reader2",
        &[],
    );
    let (neg_req2, _neg_req2_id) = make_reviewed_sibling(
        &source,
        &head,
        &snap,
        "neg-req2",
        "changes-requested",
        "reader2",
        &[],
    );

    // 1. roots-approved (both import orders): contested, normal refuses, debt lands on waiver basis.
    for order in [[&left_app, &right_app], [&right_app, &left_app]] {
        let r_normal = prepare_receiver(&source, &head, &snap, &order, None, &[]);
        let st = json_stdout(
            r_normal
                .arc(&r_normal.root)
                .args(["status", "subject", "--json"]),
        );
        assert_eq!(st["recorded_verdict_tips"].as_array().unwrap().len(), 2);
        assert_eq!(st["eligible_verdict_tips"].as_array().unwrap().len(), 2);
        assert_eq!(st["verdict_contested"], true);
        assert!(st["verdict"].is_null());
        r_normal
            .arc(&r_normal.root)
            .args(["check", "subject"])
            .assert()
            .code(3);
        r_normal
            .arc(&r_normal.root)
            .args(["integrate", "subject", "--dry-run", "--json"])
            .assert()
            .code(3);
        let master_before = r_normal.head(&r_normal.root);
        r_normal
            .arc(&r_normal.root)
            .args(["integrate", "subject"])
            .assert()
            .code(3);
        assert_eq!(r_normal.head(&r_normal.root), master_before);

        let plan_debt = json_stdout(r_normal.arc(&r_normal.root).args([
            "integrate",
            "subject",
            "--debt",
            "read owed",
            "--dry-run",
            "--json",
        ]));
        assert!(plan_debt["authorization"]["verdict_event_id"].is_null());

        let r_debt = prepare_receiver(&source, &head, &snap, &order, None, &[]);
        let debt_before = r_debt.head(&r_debt.root);
        r_debt
            .arc(&r_debt.root)
            .args(["integrate", "subject", "--debt", "read owed"])
            .assert()
            .success();
        assert_ne!(r_debt.head(&r_debt.root), debt_before);
        let closed = json_stdout(r_debt.arc(&r_debt.root).args(["show", "subject", "--json"]));
        assert!(closed["closure"]["authorization"]["verdict_event_id"].is_null());
        assert!(closed["closure"]["authorization"]["audit_debt_event_id"].is_string());
    }

    // 2. roots-request, roots-request-first (both import orders), roots-two-requests:
    //    all contested 2/2, normal AND debt refused, target unmoved.
    for order in [
        [&left_app, &neg_req],
        [&neg_req, &left_app],
        [&neg_req, &later_app],
        [&later_app, &neg_req],
        [&neg_req, &neg_req2],
    ] {
        let r = prepare_receiver(&source, &head, &snap, &order, None, &[]);
        let st = json_stdout(r.arc(&r.root).args(["status", "subject", "--json"]));
        assert_eq!(st["recorded_verdict_tips"].as_array().unwrap().len(), 2);
        assert_eq!(st["eligible_verdict_tips"].as_array().unwrap().len(), 2);
        assert_eq!(st["verdict_contested"], true);
        assert!(st["verdict"].is_null());
        r.arc(&r.root).args(["check", "subject"]).assert().code(3);
        r.arc(&r.root)
            .args(["integrate", "subject", "--dry-run", "--json"])
            .assert()
            .code(3);
        r.arc(&r.root)
            .args([
                "integrate",
                "subject",
                "--debt",
                "read owed",
                "--dry-run",
                "--json",
            ])
            .assert()
            .code(3);
        let master_before = r.head(&r.root);
        r.arc(&r.root)
            .args(["integrate", "subject"])
            .assert()
            .code(3);
        assert_eq!(r.head(&r.root), master_before);
        r.arc(&r.root)
            .args(["integrate", "subject", "--debt", "read owed"])
            .assert()
            .code(3);
        assert_eq!(r.head(&r.root), master_before);
    }

    // 3. Repeat import is idempotent and preserves contested refusal-first state.
    let r_rep = prepare_receiver(&source, &head, &snap, &[&neg_req, &later_app], None, &[]);
    let before_events = stdout(
        r_rep
            .arc(&r_rep.root)
            .args(["events", "--change", "subject"]),
    );
    import_bundle_from(&r_rep, &neg_req);
    import_bundle_from(&r_rep, &later_app);
    let after_events = stdout(
        r_rep
            .arc(&r_rep.root)
            .args(["events", "--change", "subject"]),
    );
    assert_eq!(before_events, after_events);
    let st_rep = json_stdout(r_rep.arc(&r_rep.root).args(["status", "subject", "--json"]));
    assert_eq!(st_rep["verdict_contested"], true);
    assert_eq!(st_rep["eligible_verdict_tips"].as_array().unwrap().len(), 2);

    // 4. External approval beside roots-request-first is blocked by contested_request (Finding #3),
    //    whereas external approval beside roots-approved (non-dangerous) authorizes the head.
    let r_ext_req = prepare_receiver(&source, &head, &snap, &[&neg_req, &later_app], None, &[]);
    stdout(r_ext_req.arc(&r_ext_req.root).args([
        "rounds",
        "external",
        "verdict",
        "subject",
        "--verdict",
        "approved",
        "--decided-by",
        "maintainer",
        "--reference",
        "PR#1",
        "--revision",
        &head,
    ]));
    let st_ext_req = json_stdout(
        r_ext_req
            .arc(&r_ext_req.root)
            .args(["status", "subject", "--json"]),
    );
    assert_eq!(st_ext_req["has_valid_approval"], false);
    assert_eq!(
        st_ext_req["external_verdicts"][0]["gates_current_head"],
        false
    );
    r_ext_req
        .arc(&r_ext_req.root)
        .args(["check", "subject"])
        .assert()
        .code(3);

    // 5. Explicit resolution on roots-request-first supersedes both tips and restores approval.
    let r_res = prepare_receiver(&source, &head, &snap, &[&neg_req, &later_app], None, &[]);
    let res_id = review_on(&r_res, "approved", "local-reviewer", &[]);
    let shown_res = json_stdout(r_res.arc(&r_res.root).args(["show", "subject", "--json"]));
    let last_verdict = shown_res["verdicts"].as_array().unwrap().last().unwrap();
    assert_eq!(
        last_verdict["relation"],
        serde_json::json!({
            "kind": "supersedes",
            "observed": [neg_req_id, later_app_id],
        })
    );
    let st_res = json_stdout(r_res.arc(&r_res.root).args(["status", "subject", "--json"]));
    assert_eq!(st_res["eligible_verdict_tips"].as_array().unwrap().len(), 1);
    assert!(st_res.get("verdict_contested").is_none());
    assert_eq!(st_res["verdict"]["event_id"], res_id);
    r_res
        .arc(&r_res.root)
        .args(["check", "subject"])
        .assert()
        .success();
    r_res
        .arc(&r_res.root)
        .args(["integrate", "subject"])
        .assert()
        .success();

    // 6. Loss of review trust drops revoked sibling from eligible_verdict_tips while keeping it recorded.
    let r_trust = prepare_receiver(
        &source,
        &head,
        &snap,
        &[&neg_req, &later_app],
        Some(&[snap.replica_id.as_str(), later_app.replica_id.as_str()]),
        &[],
    );
    let st_trust = json_stdout(
        r_trust
            .arc(&r_trust.root)
            .args(["status", "subject", "--json"]),
    );
    assert_eq!(
        st_trust["recorded_verdict_tips"].as_array().unwrap().len(),
        2
    );
    assert_eq!(
        st_trust["eligible_verdict_tips"].as_array().unwrap().len(),
        1
    );
    assert!(st_trust.get("verdict_contested").is_none());
    assert_eq!(st_trust["verdict"]["event_id"], later_app_id);
    r_trust
        .arc(&r_trust.root)
        .args(["check", "subject"])
        .assert()
        .success();
    r_trust
        .arc(&r_trust.root)
        .args(["integrate", "subject"])
        .assert()
        .success();
}

#[test]
fn corroboration_ineligible_sibling_and_local_precedence_controls() {
    let (source, _change_id, head, snap) = setup_subject_source();
    let (left_app, left_id) =
        make_reviewed_sibling(&source, &head, &snap, "left-app", "approved", "reader", &[]);
    let (neg_req, _neg_req_id) = make_reviewed_sibling(
        &source,
        &head,
        &snap,
        "neg-req",
        "changes-requested",
        "reader",
        &[],
    );
    let (later_app, later_app_id) = make_reviewed_sibling(
        &source,
        &head,
        &snap,
        "later-app",
        "approved",
        "reader2",
        &[],
    );

    // Corroboration: single-store
    let r_corr_single = prepare_receiver(&source, &head, &snap, &[&snap], None, &[]);
    let v1 = review_on(&r_corr_single, "approved", "reader", &[]);
    review_on(
        &r_corr_single,
        "approved",
        "reader2",
        &["--relation", "corroborates"],
    );
    let st = json_stdout(
        r_corr_single
            .arc(&r_corr_single.root)
            .args(["status", "subject", "--json"]),
    );
    assert_eq!(st["recorded_verdict_tips"].as_array().unwrap().len(), 1);
    assert_eq!(st["eligible_verdict_tips"].as_array().unwrap().len(), 1);
    assert_eq!(st["verdict"]["event_id"], v1);
    r_corr_single
        .arc(&r_corr_single.root)
        .args(["integrate", "subject"])
        .assert()
        .success();

    // Corroboration: foreign-on-foreign
    let sib_corr = prepare_receiver(&source, &head, &snap, &[&left_app], None, &[]);
    review_on(
        &sib_corr,
        "approved",
        "reader2",
        &["--relation", "corroborates"],
    );
    let corr_bundle = export_change_bundle(&sib_corr, &source.home, "subject", "corr-foreign");
    let r_corr_foreign =
        prepare_receiver(&source, &head, &snap, &[&left_app, &corr_bundle], None, &[]);
    let st = json_stdout(
        r_corr_foreign
            .arc(&r_corr_foreign.root)
            .args(["status", "subject", "--json"]),
    );
    assert_eq!(st["recorded_verdict_tips"].as_array().unwrap().len(), 1);
    assert_eq!(st["eligible_verdict_tips"].as_array().unwrap().len(), 1);
    assert_eq!(st["verdict"]["event_id"], left_id);
    r_corr_foreign
        .arc(&r_corr_foreign.root)
        .args(["integrate", "subject"])
        .assert()
        .success();

    // Corroboration: local-on-foreign (Finding #1) preserves the corroborated foreign tip!
    let r_corr_local = prepare_receiver(&source, &head, &snap, &[&left_app], None, &[]);
    review_on(
        &r_corr_local,
        "approved",
        "local-reviewer",
        &["--relation", "corroborates"],
    );
    let st = json_stdout(
        r_corr_local
            .arc(&r_corr_local.root)
            .args(["status", "subject", "--json"]),
    );
    assert_eq!(st["recorded_verdict_tips"].as_array().unwrap().len(), 1);
    assert_eq!(st["eligible_verdict_tips"].as_array().unwrap().len(), 1);
    assert!(st.get("verdict_contested").is_none());
    assert_eq!(st["verdict"]["event_id"], left_id);
    r_corr_local
        .arc(&r_corr_local.root)
        .args(["check", "subject"])
        .assert()
        .success();
    r_corr_local
        .arc(&r_corr_local.root)
        .args(["integrate", "subject"])
        .assert()
        .success();

    // Ineligible sibling controls (both orders): rec_tips=2, el_tips=1, eligible approval wins.
    let review_input_only: &[&str] = &["facts", "review-input"];
    for (deliveries, expected_id, trusted_origin) in [
        (
            [&neg_req, &later_app],
            later_app_id.as_str(),
            later_app.replica_id.as_str(),
        ),
        (
            [&left_app, &neg_req],
            left_id.as_str(),
            left_app.replica_id.as_str(),
        ),
    ] {
        let r = prepare_receiver(
            &source,
            &head,
            &snap,
            &deliveries,
            Some(&[snap.replica_id.as_str(), trusted_origin]),
            &[(neg_req.replica_id.as_str(), review_input_only)],
        );
        let st = json_stdout(r.arc(&r.root).args(["status", "subject", "--json"]));
        assert_eq!(st["recorded_verdict_tips"].as_array().unwrap().len(), 2);
        assert_eq!(st["eligible_verdict_tips"].as_array().unwrap().len(), 1);
        assert!(st.get("verdict_contested").is_none());
        assert_eq!(st["verdict"]["event_id"], expected_id);
        r.arc(&r.root)
            .args(["integrate", "subject"])
            .assert()
            .success();
    }

    // Local precedence controls: early local app vs later foreign req, late local app vs early foreign req, local req vs foreign app.
    let r_loc_early = prepare_receiver(&source, &head, &snap, &[&snap], None, &[]);
    let local_early_id = review_on(&r_loc_early, "approved", "local-reviewer", &[]);
    let (late_foreign_req, _) = make_reviewed_sibling(
        &source,
        &head,
        &snap,
        "late-foreign-req",
        "changes-requested",
        "reader",
        &[],
    );
    enroll_publishers(
        &r_loc_early,
        &[
            (snap.name.as_str(), snap.replica_id.as_str()),
            (
                late_foreign_req.name.as_str(),
                late_foreign_req.replica_id.as_str(),
            ),
        ],
        &[
            snap.replica_id.as_str(),
            late_foreign_req.replica_id.as_str(),
        ],
        &[],
    );
    import_bundle_from(&r_loc_early, &late_foreign_req);
    let st = json_stdout(
        r_loc_early
            .arc(&r_loc_early.root)
            .args(["status", "subject", "--json"]),
    );
    assert_eq!(st["recorded_verdict_tips"].as_array().unwrap().len(), 2);
    assert_eq!(st["eligible_verdict_tips"].as_array().unwrap().len(), 1);
    assert_eq!(st["verdict"]["event_id"], local_early_id);
    r_loc_early
        .arc(&r_loc_early.root)
        .args(["integrate", "subject"])
        .assert()
        .success();

    let r_loc_late = prepare_receiver(&source, &head, &snap, &[&snap], None, &[]);
    let local_late_id = review_on(&r_loc_late, "approved", "local-reviewer", &[]);
    enroll_publishers(
        &r_loc_late,
        &[
            (snap.name.as_str(), snap.replica_id.as_str()),
            (neg_req.name.as_str(), neg_req.replica_id.as_str()),
        ],
        &[snap.replica_id.as_str(), neg_req.replica_id.as_str()],
        &[],
    );
    import_bundle_from(&r_loc_late, &neg_req);
    let st = json_stdout(
        r_loc_late
            .arc(&r_loc_late.root)
            .args(["status", "subject", "--json"]),
    );
    assert_eq!(st["recorded_verdict_tips"].as_array().unwrap().len(), 2);
    assert_eq!(st["eligible_verdict_tips"].as_array().unwrap().len(), 1);
    assert_eq!(st["verdict"]["event_id"], local_late_id);
    r_loc_late
        .arc(&r_loc_late.root)
        .args(["integrate", "subject"])
        .assert()
        .success();

    let r_loc_req = prepare_receiver(&source, &head, &snap, &[&snap], None, &[]);
    let local_req_id = review_on(&r_loc_req, "changes-requested", "local-reviewer", &[]);
    enroll_publishers(
        &r_loc_req,
        &[
            (snap.name.as_str(), snap.replica_id.as_str()),
            (later_app.name.as_str(), later_app.replica_id.as_str()),
        ],
        &[snap.replica_id.as_str(), later_app.replica_id.as_str()],
        &[],
    );
    import_bundle_from(&r_loc_req, &later_app);
    let st = json_stdout(
        r_loc_req
            .arc(&r_loc_req.root)
            .args(["status", "subject", "--json"]),
    );
    assert_eq!(st["recorded_verdict_tips"].as_array().unwrap().len(), 2);
    assert_eq!(st["eligible_verdict_tips"].as_array().unwrap().len(), 1);
    assert_eq!(st["verdict"]["event_id"], local_req_id);
    assert_eq!(st["verdict"]["verdict"], "changes-requested");
    r_loc_req
        .arc(&r_loc_req.root)
        .args(["check", "subject"])
        .assert()
        .code(3);
    r_loc_req
        .arc(&r_loc_req.root)
        .args(["integrate", "subject", "--debt", "read owed"])
        .assert()
        .code(3);
}

#[test]
fn common_predecessor_forks_and_waived_contested_status_agreement() {
    let (source, _change_id, head, _snap_no_verdict) = setup_subject_source();
    review_on(&source, "approved", "reader", &[]);
    let snap_fork = export_change_bundle(&source, &source.home, "subject", "src-fork");
    let (fork_a, _) = make_reviewed_sibling(
        &source,
        &head,
        &snap_fork,
        "fork-a",
        "approved",
        "reader",
        &[],
    );
    let (fork_b, _) = make_reviewed_sibling(
        &source,
        &head,
        &snap_fork,
        "fork-b",
        "approved",
        "reader2",
        &[],
    );
    let (fork_req, _) = make_reviewed_sibling(
        &source,
        &head,
        &snap_fork,
        "fork-req",
        "changes-requested",
        "reader2",
        &[],
    );

    // Approved fork without debt: contested, check 3, normal integrate 3, debt integrate 0.
    let r_app = prepare_receiver(&source, &head, &snap_fork, &[&fork_a, &fork_b], None, &[]);
    let st = json_stdout(r_app.arc(&r_app.root).args(["status", "subject", "--json"]));
    assert_eq!(st["verdict_contested"], true);
    assert_eq!(st["eligible_verdict_tips"].as_array().unwrap().len(), 2);
    r_app
        .arc(&r_app.root)
        .args(["check", "subject"])
        .assert()
        .code(3);
    r_app
        .arc(&r_app.root)
        .args(["integrate", "subject"])
        .assert()
        .code(3);

    // Approved fork WITH declared debt (Finding #2): check exits 0 AND status.next_action == "integrate"!
    let r_app_debt = prepare_receiver(&source, &head, &snap_fork, &[&fork_a, &fork_b], None, &[]);
    stdout(
        r_app_debt
            .arc(&r_app_debt.root)
            .args(["debt", "subject", "--reason", "read owed"]),
    );
    let st_debt = json_stdout(
        r_app_debt
            .arc(&r_app_debt.root)
            .args(["status", "subject", "--json"]),
    );
    assert_eq!(st_debt["verdict_contested"], true);
    assert_eq!(st_debt["approval_waived_by_debt"], true);
    assert!(st_debt.get("approval_rejection_reason").is_none());
    assert_eq!(st_debt["next_action"], "integrate");
    r_app_debt
        .arc(&r_app_debt.root)
        .args(["check", "subject"])
        .assert()
        .success();
    r_app_debt
        .arc(&r_app_debt.root)
        .args(["integrate", "subject"])
        .assert()
        .success();

    // Request fork: debt refused, target unmoved.
    let r_req = prepare_receiver(&source, &head, &snap_fork, &[&fork_a, &fork_req], None, &[]);
    let target_before = r_req.head(&r_req.root);
    r_req
        .arc(&r_req.root)
        .args(["check", "subject"])
        .assert()
        .code(3);
    r_req
        .arc(&r_req.root)
        .args(["integrate", "subject", "--debt", "read owed"])
        .assert()
        .code(3);
    assert_eq!(r_req.head(&r_req.root), target_before);

    // Explicit resolution of request fork restores single authoritative approval.
    let res_id = review_on(&r_req, "approved", "local-reviewer", &[]);
    let st_res = json_stdout(r_req.arc(&r_req.root).args(["status", "subject", "--json"]));
    assert!(st_res.get("verdict_contested").is_none());
    assert_eq!(st_res["verdict"]["event_id"], res_id);
    r_req
        .arc(&r_req.root)
        .args(["integrate", "subject"])
        .assert()
        .success();
}

#[test]
fn single_store_modern_legacy_sv1_pre_a2_relationless_and_closed_historical_controls() {
    let (source, change_id, head, snap) = setup_subject_source();

    // 1. Single-store modern sequential verdicts (changes-requested then approved -> supersedes).
    let r_mod = prepare_receiver(&source, &head, &snap, &[&snap], None, &[]);
    let v1 = review_on(&r_mod, "changes-requested", "reader", &[]);
    let v2 = review_on(&r_mod, "approved", "reader2", &[]);
    let shown = json_stdout(r_mod.arc(&r_mod.root).args(["show", "subject", "--json"]));
    assert_eq!(
        shown["verdicts"][1]["relation"],
        serde_json::json!({"kind": "supersedes", "observed": [v1]})
    );
    let st = json_stdout(r_mod.arc(&r_mod.root).args(["status", "subject", "--json"]));
    assert_eq!(st["verdict"]["event_id"], v2);
    r_mod
        .arc(&r_mod.root)
        .args(["integrate", "subject"])
        .assert()
        .success();

    // 2. Legacy single-store relationless verdicts (same origin, schema_version=1): latest wins.
    for (first_v, second_v, expect_exit) in [
        ("changes-requested", "approved", 0),
        ("approved", "changes-requested", 3),
    ] {
        let r_leg = prepare_receiver(&source, &head, &snap, &[&snap], None, &[]);
        let local_id = replica_id_of(&r_leg);
        let ev_dir = event_dir(&r_leg, &change_id);
        fs::create_dir_all(&ev_dir).unwrap();
        let existing: Vec<String> = stdout(
            r_leg
                .arc(&r_leg.root)
                .args(["events", "--change", "subject"]),
        )
        .lines()
        .map(|line| {
            serde_json::from_str::<serde_json::Value>(line).unwrap()["event_id"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect();
        let prefix = &existing.last().unwrap()[..22];
        let e1_id = format!("{prefix}ZZZ1");
        let e2_id = format!("{prefix}ZZZ2");
        for (eid, actor, v) in [(&e1_id, "reader", first_v), (&e2_id, "reader2", second_v)] {
            let ev = serde_json::json!({
                "schema_version": 1,
                "event_id": eid,
                "repository_id": local_id,
                "change_id": change_id,
                "actor": actor,
                "created_at": "2026-07-16T00:00:01Z",
                "event_type": "verdict-recorded",
                "patchset_id": "ps-01",
                "verdict": v,
            });
            fs::write(ev_dir.join(format!("{eid}.json")), json_file_bytes(&ev)).unwrap();
        }
        std::thread::sleep(Duration::from_millis(10));
        let st = json_stdout(r_leg.arc(&r_leg.root).args(["status", "subject", "--json"]));
        assert!(st.get("verdict_contested").is_none());
        assert_eq!(st["eligible_verdict_tips"].as_array().unwrap().len(), 1);
        assert_eq!(st["verdict"]["event_id"], e2_id);
        r_leg
            .arc(&r_leg.root)
            .args(["check", "subject"])
            .assert()
            .code(expect_exit);
        r_leg
            .arc(&r_leg.root)
            .args(["integrate", "subject"])
            .assert()
            .code(expect_exit);
    }

    // 3. Pre-A2 distinct-origin relationless verdicts (schema_version=7, relation omitted)
    //    on an open change stay contested and block debt when refusal came first (C3).
    let (mut pre_req, _) = make_reviewed_sibling(
        &source,
        &head,
        &snap,
        "pre-a2-req",
        "changes-requested",
        "reader",
        &[],
    );
    let (mut pre_app, _) = make_reviewed_sibling(
        &source,
        &head,
        &snap,
        "pre-a2-app",
        "approved",
        "reader2",
        &[],
    );
    for bundle in [&mut pre_req, &mut pre_app] {
        let mut raw: serde_json::Value =
            serde_json::from_slice(&fs::read(&bundle.path).unwrap()).unwrap();
        for ev in raw["events"].as_array_mut().unwrap() {
            if ev["event_type"] == "verdict-recorded" {
                ev.as_object_mut().unwrap().remove("relation");
            }
        }
        refresh_bundle_checksum(&mut raw);
        fs::write(&bundle.path, json_file_bytes(&raw)).unwrap();
    }
    let r_pre = prepare_receiver(&source, &head, &snap, &[&pre_req, &pre_app], None, &[]);
    let st_pre = json_stdout(r_pre.arc(&r_pre.root).args(["status", "subject", "--json"]));
    assert_eq!(st_pre["verdict_contested"], true);
    assert_eq!(st_pre["eligible_verdict_tips"].as_array().unwrap().len(), 2);
    r_pre
        .arc(&r_pre.root)
        .args(["integrate", "subject", "--debt", "read owed"])
        .assert()
        .code(3);

    // 4. Closed historical change with pre-A2 distinct-origin relationless verdicts preserves
    //    its original closure and tip projection without reclassification (C8).
    let r_hist = prepare_receiver(&source, &head, &snap, &[&pre_req, &pre_app], None, &[]);
    let shown_hist = json_stdout(r_hist.arc(&r_hist.root).args(["show", "subject", "--json"]));
    let second_verdict_id = shown_hist["verdicts"][1]["event_id"]
        .as_str()
        .unwrap()
        .to_string();
    let master_before = r_hist.head(&r_hist.root);
    let ev_dir = event_dir(&r_hist, &change_id);
    fs::create_dir_all(&ev_dir).unwrap();
    let closure_id = format!("{}ZZZ9", &second_verdict_id[..22]);
    let closure = serde_json::json!({
        "schema_version": 7,
        "event_id": closure_id,
        "repository_id": replica_id_of(&r_hist),
        "change_id": change_id,
        "actor": "integrator",
        "created_at": "2026-07-16T00:05:00Z",
        "event_type": "change-integrated",
        "source_patchset_id": "ps-01",
        "source_head": head,
        "integrated_commit": head,
        "target_branch": "master",
        "target_before": master_before,
        "authorization": {
            "verdict_event_id": second_verdict_id,
            "gate_evidence": {},
            "prerequisites": [],
            "blocking_findings": [],
            "holds": [],
            "gates": {},
            "policy": {
                "forbid_self_approval": true,
                "require_declared_actor": false,
                "provenance_git_identity": "per-actor"
            }
        }
    });
    fs::write(
        ev_dir.join(format!("{closure_id}.json")),
        json_file_bytes(&closure),
    )
    .unwrap();
    let st_hist = json_stdout(
        r_hist
            .arc(&r_hist.root)
            .args(["status", "subject", "--json"]),
    );
    assert_eq!(st_hist["state"], "closed");
    assert!(st_hist.get("verdict_contested").is_none());
    assert_eq!(
        st_hist["eligible_verdict_tips"].as_array().unwrap().len(),
        1
    );
    assert_eq!(st_hist["eligible_verdict_tips"][0], second_verdict_id);
    let explain = json_stdout(
        r_hist
            .arc(&r_hist.root)
            .args(["explain", "subject", "--json"]),
    );
    assert_eq!(
        explain["coverage_at_acceptance"]["rows"][0]["event_id"], second_verdict_id,
        "{explain}"
    );
}

#[test]
fn contested_request_still_blocks_external_approval_after_reword() {
    let (source, _change_id, head, snap) = setup_subject_source();
    let (sib_req, _) = make_reviewed_sibling(
        &source,
        &head,
        &snap,
        "req-reword",
        "changes-requested",
        "reader",
        &[],
    );
    let (sib_app, _) = make_reviewed_sibling(
        &source,
        &head,
        &snap,
        "app-reword",
        "approved",
        "reader2",
        &[],
    );
    let r = prepare_receiver(&source, &head, &snap, &[&sib_req, &sib_app], None, &[]);
    let master_before = r.head(&r.root);

    // Reword the commit on the change branch and record the rewrite mapping so
    // `approved_head` falls behind `head` while `ps-01` remains the latest patchset.
    git(&r.root, &["checkout", "arc/subject"]);
    git(&r.root, &["commit", "--amend", "-m", "reworded subject"]);
    let reworded_head = r.head(&r.root);
    assert_ne!(reworded_head, head);
    git(&r.root, &["checkout", "master"]);

    let map_path = r.home.join("rewrite.map");
    fs::write(&map_path, format!("{head} {reworded_head}\n")).unwrap();
    r.arc(&r.root)
        .args([
            "history",
            "rewrite",
            "--map",
            map_path.to_str().unwrap(),
            "--reason",
            "reword subject commit",
            "--actor",
            "maintainer",
        ])
        .assert()
        .success();

    // Record an external approval on the reworded head.
    r.arc(&r.root)
        .args([
            "rounds",
            "external",
            "verdict",
            "subject",
            "--revision",
            &reworded_head,
            "--verdict",
            "approved",
            "--decided-by",
            "ci-reviewer",
            "--reference",
            "pr-reword-1",
            "--actor",
            "recorder",
        ])
        .assert()
        .success();

    // A standing contested request on the latest patchset must still block both
    // `check` and `integrate` even after a non-signature rewrite.
    r.arc(&r.root).args(["check", "subject"]).assert().code(3);
    r.arc(&r.root)
        .args(["integrate", "subject"])
        .assert()
        .code(3);
    assert_eq!(r.head(&r.root), master_before);
}

#[test]
fn review_snapshot_corroborates_refuses_without_writing_patchset() {
    let repo = Repo::new();
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "author")
        .args(["begin", "subject"])
        .assert()
        .success();
    let wt = repo.home.join(".worktrees/repo-subject");
    repo.commit(&wt, "work.txt", "one\n", "first commit");
    repo.arc(&wt)
        .args(["snapshot", "subject", "--solo", "--actor", "author"])
        .assert()
        .success();

    repo.commit(&wt, "work.txt", "two\n", "second commit");

    repo.arc(&wt)
        .args([
            "review",
            "subject",
            "--snapshot",
            "--verdict",
            "approved",
            "--relation",
            "corroborates",
            "--actor",
            "reader",
            "--contributors",
            "author",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "--relation corroborates requires a standing eligible verdict to corroborate",
        ));

    let shown = json_stdout(repo.arc(&wt).args(["show", "subject", "--json"]));
    assert_eq!(shown["patchsets"].as_array().unwrap().len(), 1);
    assert_eq!(shown["patchsets"][0]["id"], "ps-01");
}
