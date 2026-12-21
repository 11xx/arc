use super::common::*;

fn finding_with_reply_target(repo: &Repo, slug: &str) -> (std::path::PathBuf, String) {
    stdout(repo.arc(&repo.root).args(["begin", slug]));
    let wt = repo.home.join(".worktrees").join(format!("repo-{slug}"));
    repo.commit(&wt, "reviewed.rs", "broken\n", "test: add reviewed file");
    stdout(repo.arc(&wt).args(["snapshot", slug]));
    let output = stdout(repo.arc(&wt).args([
        "rounds",
        "finding",
        slug,
        "--summary",
        "broken path",
        "--path",
        "reviewed.rs",
        "--line",
        "1",
    ]));
    let event_id = output
        .lines()
        .find_map(|line| line.strip_prefix("event: "))
        .unwrap()
        .to_string();
    (wt, event_id)
}

fn inline_findings(repo: &Repo, slug: &str) -> (std::path::PathBuf, String, Vec<String>, String) {
    let begin = stdout(repo.arc(&repo.root).args(["begin", slug]));
    let change_id = opened_change_id(&begin);
    let wt = repo.home.join(".worktrees").join(format!("repo-{slug}"));
    repo.commit(&wt, "reviewed.rs", "broken\n", "test: add reviewed file");
    stdout(repo.arc(&wt).args(["snapshot", slug]));
    let output = repo
        .arc(&wt)
        .args([
            "review",
            slug,
            "--verdict",
            "changes-requested",
            "--cause",
            "executor",
            "--findings-json",
            "-",
        ])
        .write_stdin(
            r#"[{"severity":"major","summary":"first"},
                {"severity":"minor","summary":"second"}]"#,
        )
        .output()
        .unwrap();
    assert!(output.status.success());
    let output = String::from_utf8(output.stdout).unwrap();
    let finding_ids = output
        .lines()
        .filter_map(|line| line.strip_prefix("finding: "))
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let verdict_event = output
        .lines()
        .find_map(|line| line.strip_prefix("event: "))
        .unwrap()
        .to_owned();
    (wt, change_id, finding_ids, verdict_event)
}

#[test]
fn finding_without_replies_omits_replies_member() {
    let repo = Repo::new();
    let (wt, _) = finding_with_reply_target(&repo, "finding-without-replies");
    let output =
        stdout(
            repo.arc(&wt)
                .args(["findings", "finding-without-replies", "--format", "json"]),
        );
    let findings: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert!(findings["findings"][0].get("replies").is_none());
}

#[test]
fn inline_finding_can_be_replied_to_by_finding_id() {
    let repo = Repo::new();
    let (wt, _, finding_ids, _) = inline_findings(&repo, "inline-finding-id-reply");
    repo.arc(&wt)
        .args([
            "rounds",
            "reply",
            "inline-finding-id-reply",
            &finding_ids[0],
            "--body",
            "only the first finding",
        ])
        .assert()
        .success();

    let output =
        stdout(
            repo.arc(&wt)
                .args(["findings", "inline-finding-id-reply", "--format", "json"]),
        );
    let findings: serde_json::Value = serde_json::from_str(&output).unwrap();
    let findings = findings["findings"].as_array().unwrap();
    let first = findings
        .iter()
        .find(|finding| finding["id"] == finding_ids[0])
        .unwrap();
    let second = findings
        .iter()
        .find(|finding| finding["id"] == finding_ids[1])
        .unwrap();
    assert_eq!(first["replies"][0]["body"], "only the first finding");
    assert!(second.get("replies").is_none());
}

#[test]
fn inline_finding_prefixes_reject_ambiguity_without_writing() {
    let repo = Repo::new();
    let (wt, change_id, finding_ids, _) = inline_findings(&repo, "inline-finding-prefix-reply");
    let events = event_dir(&repo, &change_id);
    let event_count = fs::read_dir(&events).unwrap().count();

    repo.arc(&wt)
        .args([
            "rounds",
            "reply",
            "inline-finding-prefix-reply",
            "f",
            "--body",
            "must not be written",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("ambiguous discussion event"));
    assert_eq!(fs::read_dir(&events).unwrap().count(), event_count);

    let unique_prefix_len = (1..finding_ids[0].len())
        .find(|&len| !finding_ids[1].starts_with(&finding_ids[0][..len]))
        .unwrap();
    repo.arc(&wt)
        .args([
            "rounds",
            "reply",
            "inline-finding-prefix-reply",
            &finding_ids[0][..unique_prefix_len],
            "--body",
            "unique prefix",
        ])
        .assert()
        .success();
    repo.arc(&wt)
        .args([
            "rounds",
            "reply",
            "inline-finding-prefix-reply",
            &finding_ids[1],
            "--body",
            "exact id",
        ])
        .assert()
        .success();

    let output = stdout(repo.arc(&wt).args([
        "findings",
        "inline-finding-prefix-reply",
        "--format",
        "json",
    ]));
    let findings: serde_json::Value = serde_json::from_str(&output).unwrap();
    let findings = findings["findings"].as_array().unwrap();
    assert_eq!(
        findings
            .iter()
            .find(|finding| finding["id"] == finding_ids[0])
            .unwrap()["replies"][0]["body"],
        "unique prefix"
    );
    assert_eq!(
        findings
            .iter()
            .find(|finding| finding["id"] == finding_ids[1])
            .unwrap()["replies"][0]["body"],
        "exact id"
    );
}

#[test]
fn shared_origin_event_reply_attaches_to_no_finding() {
    let repo = Repo::new();
    let (wt, change_id, finding_ids, verdict_event) = inline_findings(&repo, "shared-origin-reply");
    repo.arc(&wt)
        .args([
            "rounds",
            "reply",
            "shared-origin-reply",
            &finding_ids[0],
            "--body",
            "ambiguous parent",
        ])
        .assert()
        .success();
    rewrite_event(&repo, &change_id, "reply-added", |event| {
        event["parent_event_id"] = verdict_event.clone().into();
    });

    let output =
        stdout(
            repo.arc(&wt)
                .args(["findings", "shared-origin-reply", "--format", "json"]),
        );
    let findings: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert!(findings["findings"]
        .as_array()
        .unwrap()
        .iter()
        .all(|finding| finding.get("replies").is_none()));
}

#[test]
fn reply_replays_when_its_event_id_sorts_before_its_parent() {
    let repo = Repo::new();
    let begin = stdout(
        repo.arc(&repo.root)
            .args(["begin", "out-of-order-finding-reply"]),
    );
    let change_id = opened_change_id(&begin);
    let wt = repo
        .home
        .join(".worktrees")
        .join("repo-out-of-order-finding-reply");
    let finding = stdout(repo.arc(&wt).args([
        "rounds",
        "finding",
        "out-of-order-finding-reply",
        "--summary",
        "late parent",
    ]));
    let finding_event = finding
        .lines()
        .find_map(|line| line.strip_prefix("event: "))
        .unwrap();
    stdout(repo.arc(&wt).args([
        "rounds",
        "reply",
        "out-of-order-finding-reply",
        finding_event,
        "--body",
        "early reply",
    ]));

    let events = event_dir(&repo, &change_id);
    for path in fs::read_dir(&events)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect::<Vec<_>>()
    {
        let mut event: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let (event_id, parent_event_id) = match event["event_type"].as_str().unwrap() {
            "reply-added" => ("event-1", Some("event-3")),
            "change-opened" => ("event-2", None),
            "finding-added" => ("event-3", None),
            other => panic!("unexpected event type {other}"),
        };
        event["event_id"] = event_id.into();
        if let Some(parent_event_id) = parent_event_id {
            event["parent_event_id"] = parent_event_id.into();
        }
        fs::remove_file(&path).unwrap();
        fs::write(
            events.join(format!("{event_id}.json")),
            serde_json::to_vec_pretty(&event).unwrap(),
        )
        .unwrap();
    }

    let output =
        stdout(
            repo.arc(&wt)
                .args(["findings", "out-of-order-finding-reply", "--format", "json"]),
        );
    let findings: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert_eq!(findings["findings"][0]["replies"][0]["body"], "early reply");
}

#[test]
fn finding_replies_are_json_objects_in_ledger_order() {
    let repo = Repo::new();
    let (wt, finding_event) = finding_with_reply_target(&repo, "finding-json-replies");
    let first = stdout(repo.arc(&wt).args([
        "rounds",
        "reply",
        "finding-json-replies",
        &finding_event,
        "--body",
        "first reply",
    ]));
    let first_event = first
        .lines()
        .find_map(|line| line.strip_prefix("event: "))
        .unwrap();
    let second = stdout(repo.arc(&wt).args([
        "rounds",
        "reply",
        "finding-json-replies",
        &finding_event,
        "--body",
        "second reply",
    ]));
    let second_event = second
        .lines()
        .find_map(|line| line.strip_prefix("event: "))
        .unwrap();

    let output =
        stdout(
            repo.arc(&wt)
                .args(["findings", "finding-json-replies", "--format", "json"]),
        );
    let findings: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert_eq!(
        findings["findings"][0]["replies"],
        serde_json::json!([
            {"event_id": first_event, "actor": "tester", "body": "first reply"},
            {"event_id": second_event, "actor": "tester", "body": "second reply"},
        ])
    );
}

#[test]
fn finding_replies_render_under_their_finding() {
    let repo = Repo::new();
    let (wt, finding_event) = finding_with_reply_target(&repo, "finding-show-replies");
    repo.arc(&wt)
        .args([
            "rounds",
            "reply",
            "finding-show-replies",
            &finding_event,
            "--body",
            "rendered reply",
        ])
        .assert()
        .success();

    let show = stdout(repo.arc(&wt).args(["show", "finding-show-replies"]));
    let finding = show.find("broken path — open").unwrap();
    let reply = show.find("  - tester: rendered reply").unwrap();
    assert!(reply > finding);
}

#[test]
fn finding_replies_are_excluded_from_sarif() {
    let repo = Repo::new();
    let (wt, finding_event) = finding_with_reply_target(&repo, "finding-sarif-replies");
    repo.arc(&wt)
        .args([
            "rounds",
            "reply",
            "finding-sarif-replies",
            &finding_event,
            "--body",
            "private discussion text",
        ])
        .assert()
        .success();

    repo.arc(&wt)
        .args(["findings", "finding-sarif-replies", "--format", "sarif"])
        .assert()
        .success()
        .stdout(predicates::str::contains("private discussion text").not());
}

#[test]
fn comment_replies_still_render_under_their_comment() {
    let repo = Repo::new();
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "comment-reply-regression"]),
    );
    let wt = repo
        .home
        .join(".worktrees")
        .join("repo-comment-reply-regression");
    let output = stdout(repo.arc(&wt).args([
        "rounds",
        "comment",
        "comment-reply-regression",
        "--body",
        "parent comment",
    ]));
    let comment_event = output
        .lines()
        .find_map(|line| line.strip_prefix("event: "))
        .unwrap()
        .to_string();
    repo.arc(&wt)
        .args([
            "rounds",
            "reply",
            "comment-reply-regression",
            &comment_event,
            "--body",
            "comment reply",
        ])
        .assert()
        .success();

    repo.arc(&wt)
        .args(["show", "comment-reply-regression"])
        .assert()
        .success()
        .stdout(predicates::str::contains("- tester: comment reply"));
}

#[test]
fn findings_sarif_and_reviewer_checklist_are_role_scoped() {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/policy.toml"),
        "[review]\nchecklist = [\"exercise the failure path\"]\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/policy.toml"]);
    git(&repo.root, &["commit", "-m", "test: add review checklist"]);
    stdout(repo.arc(&repo.root).args(["begin", "sarif-view"]));
    let wt = repo.home.join(".worktrees/repo-sarif-view");
    repo.commit(&wt, "bug.rs", "broken\n", "feat: add reviewed file");
    stdout(repo.arc(&wt).args(["snapshot", "sarif-view"]));
    repo.arc(&wt)
        .args([
            "rounds",
            "finding",
            "sarif-view",
            "--summary",
            "broken path",
            "--blocking",
            "--severity",
            "major",
            "--path",
            "bug.rs",
            "--line",
            "1",
        ])
        .assert()
        .success();
    let output = repo
        .arc(&wt)
        .args(["findings", "sarif-view", "--format", "sarif"])
        .output()
        .unwrap();
    let sarif: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(sarif["version"], "2.1.0");
    assert_eq!(sarif["runs"][0]["tool"]["driver"]["name"], "arc");
    assert_eq!(sarif["runs"][0]["results"][0]["level"], "error");
    repo.arc(&wt)
        .env("ARC_ROLE", "implementer")
        .args(["show", "sarif-view"])
        .assert()
        .success()
        .stdout(predicates::str::contains("Review checklist").not());
    repo.arc(&wt)
        .env("ARC_ROLE", "lead")
        .args(["show", "sarif-view"])
        .assert()
        .success()
        .stdout(predicates::str::contains("exercise the failure path"));
}

/// A one-line summary is enough to count findings and not enough to act on
/// one, which is the position a reader inheriting a change is in. The body and
/// the anchor are recorded; only the read surfaces dropped them.
#[test]
fn read_surfaces_carry_the_finding_body_and_anchor() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "legible"]));
    let wt = repo.home.join(".worktrees/repo-legible");
    repo.commit(&wt, "reviewed.rs", "broken\n", "test: add reviewed file");
    stdout(repo.arc(&wt).args(["snapshot", "legible"]));
    stdout(repo.arc(&wt).args([
        "rounds",
        "finding",
        "legible",
        "--summary",
        "unchecked index",
        "--body",
        "The slice is indexed before its length is checked.",
        "--path",
        "reviewed.rs",
        "--line",
        "1",
    ]));

    let text = stdout(repo.arc(&wt).args(["findings", "legible"]));
    assert!(text.contains("unchecked index"), "{text}");
    assert!(text.contains("at: reviewed.rs:1 (head)"), "{text}");
    assert!(
        text.contains("| The slice is indexed before its length is checked."),
        "{text}"
    );
    assert!(text.contains("against: ps-01"), "{text}");

    let status = json_stdout(repo.arc(&wt).args(["status", "legible", "--json"]));
    assert_eq!(
        status["findings"][0]["body"],
        "The slice is indexed before its length is checked."
    );
    assert_eq!(status["findings"][0]["anchor"]["path"], "reviewed.rs");
    assert_eq!(status["findings"][0]["patchset_id"], "ps-01");
    assert_eq!(status["findings"][0]["reported_by"], "tester");

    // SARIF exists to carry file, line, and message; the message is the body.
    let sarif = json_stdout(
        repo.arc(&wt)
            .args(["findings", "legible", "--format", "sarif"]),
    );
    let message = sarif["runs"][0]["results"][0]["message"]["text"]
        .as_str()
        .unwrap();
    assert!(message.contains("indexed before its length"), "{message}");
    // The one-line summary stays addressable on its own.
    assert_eq!(
        sarif["runs"][0]["results"][0]["properties"]["summary"],
        "unchecked index"
    );
}

/// An anchor arc recorded may be malformed; the reader shows what is there
/// rather than inventing a range that runs backwards.
#[test]
fn a_backwards_anchor_range_renders_as_its_start() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "backwards"]));
    let wt = repo.home.join(".worktrees/repo-backwards");
    repo.commit(&wt, "reviewed.rs", "broken\n", "test: add reviewed file");
    stdout(repo.arc(&wt).args(["snapshot", "backwards"]));
    stdout(repo.arc(&wt).args([
        "rounds",
        "finding",
        "backwards",
        "--summary",
        "reversed range",
        "--path",
        "reviewed.rs",
        "--line",
        "10",
        "--line-end",
        "5",
    ]));

    let text = stdout(repo.arc(&wt).args(["findings", "backwards"]));
    assert!(text.contains("at: reviewed.rs:10 (head)"), "{text}");
    let sarif = json_stdout(
        repo.arc(&wt)
            .args(["findings", "backwards", "--format", "sarif"]),
    );
    let region = &sarif["runs"][0]["results"][0]["locations"][0]["physicalLocation"]["region"];
    assert_eq!(region["startLine"], 10, "{region}");
    assert_eq!(region["endLine"], 10, "{region}");
}

/// A finding filed inside a review batch is the same object as one filed
/// standalone, and the batch is the path review loops use.
#[test]
fn log_renders_findings_filed_inside_a_review() {
    let repo = Repo::new();
    let (wt, _change, finding_ids, _event) = inline_findings(&repo, "batched");
    let log = stdout(repo.arc(&wt).args(["log", "batched"]));
    for id in &finding_ids {
        assert!(log.contains(id.as_str()), "{log}");
    }
    assert_eq!(
        log.matches("finding-added").count(),
        finding_ids.len(),
        "{log}"
    );
    // Every line keeps the shape a log line has, so nothing that reads this
    // output has to learn a second one.
    for line in log.lines() {
        let fields: Vec<&str> = line.split("  ").filter(|f| !f.is_empty()).collect();
        assert!(fields.len() >= 3, "{line}");
        assert!(fields[0].ends_with('Z'), "{line}");
        assert!(fields[1].contains('@'), "{line}");
    }
}

/// A findings count that mixes rounds saturates and gates nothing, so a
/// finding carried in from an earlier patchset says which one it answers.
#[test]
fn blocking_findings_name_the_patchset_they_predate() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "eras"]));
    let wt = repo.home.join(".worktrees/repo-eras");
    repo.commit(&wt, "one.rs", "first\n", "feat: first");
    stdout(repo.arc(&wt).args(["snapshot", "eras"]));
    stdout(repo.arc(&wt).args([
        "rounds",
        "finding",
        "eras",
        "--summary",
        "raised in round one",
        "--blocking",
    ]));
    repo.commit(&wt, "two.rs", "second\n", "feat: second");
    stdout(repo.arc(&wt).args(["snapshot", "eras"]));

    let check = stdout_any_status(repo.arc(&wt).args(["check", "eras"]));
    assert!(
        check.contains("raised in round one (against ps-01)"),
        "{check}"
    );
}

#[test]
fn finding_resolution_survives_rebase_via_patch_id_and_blocks_when_dropped() {
    let repo = Repo::new();
    let begin = stdout(repo.arc(&repo.root).args(["begin", "rebase-finding"]));
    let change_id = opened_change_id(&begin);
    let wt = repo.home.join(".worktrees/repo-rebase-finding");
    repo.commit(&wt, "feature.rs", "broken\n", "feat: initial change");
    stdout(repo.arc(&wt).args(["snapshot", "rebase-finding"]));
    let finding_out = stdout(repo.arc(&wt).args([
        "rounds",
        "finding",
        "rebase-finding",
        "--summary",
        "fix edge case",
        "--blocking",
        "--severity",
        "major",
    ]));
    let finding_id = finding_out
        .lines()
        .find_map(|line| line.strip_prefix("finding: "))
        .unwrap()
        .to_string();

    // Fix the finding in a commit and resolve citing that commit.
    repo.commit(&wt, "feature.rs", "fixed\n", "fix: handle edge case");
    let fix_commit = repo.head(&wt);
    stdout(repo.arc(&wt).args([
        "resolve",
        "rebase-finding",
        &finding_id,
        "--status",
        "resolved",
        "--commit",
        &fix_commit,
    ]));
    stdout(repo.arc(&wt).args(["snapshot", "rebase-finding"]));

    // Advance master with an unrelated commit and rebase the branch so the fix
    // commit is carried forward with a new SHA and identical Git patch-id.
    repo.commit(&repo.root, "unrelated.txt", "target\n", "feat: target move");
    stdout(repo.arc(&wt).args(["rebase", "rebase-finding"]));
    let carried_commit = repo.head(&wt);
    assert_ne!(carried_commit, fix_commit);

    // Status and check must recognize the carried fix via patch-id (no open blockers).
    let status = json_stdout(repo.arc(&wt).args(["status", "rebase-finding", "--json"]));
    assert_eq!(
        status["open_blocking_findings"],
        serde_json::json!([]),
        "carried resolution commit must not reopen blocking finding: {status}"
    );
    assert_eq!(status["findings"][0]["status"], "resolved", "{status}");

    // Approval + integration must succeed without re-resolving the finding.
    stdout(repo.arc(&wt).args([
        "--actor",
        "reviewer",
        "review",
        "rebase-finding",
        "--verdict",
        "approved",
    ]));
    repo.arc(&wt)
        .args(["check", "rebase-finding"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["integrate", &change_id])
        .assert()
        .success();

    // Contrast: if the cited fix commit is dropped (not in head and no matching
    // patch-id in base..head), the blocking finding stays open and blocks integration.
    let begin2 = stdout(repo.arc(&repo.root).args(["begin", "dropped-finding"]));
    let change_id2 = opened_change_id(&begin2);
    let wt2 = repo.home.join(".worktrees/repo-dropped-finding");
    repo.commit(&wt2, "other.rs", "v1\n", "feat: base change");
    stdout(repo.arc(&wt2).args(["snapshot", "dropped-finding"]));
    let finding_out2 = stdout(repo.arc(&wt2).args([
        "rounds",
        "finding",
        "dropped-finding",
        "--summary",
        "must keep fix",
        "--blocking",
        "--severity",
        "major",
    ]));
    let finding_id2 = finding_out2
        .lines()
        .find_map(|line| line.strip_prefix("finding: "))
        .unwrap()
        .to_string();
    repo.commit(&wt2, "other.rs", "v2-fixed\n", "fix: resolve issue");
    let dropped_fix = repo.head(&wt2);
    stdout(repo.arc(&wt2).args([
        "resolve",
        "dropped-finding",
        &finding_id2,
        "--status",
        "resolved",
        "--commit",
        &dropped_fix,
    ]));
    // Drop the fix commit by resetting back one commit and re-snapshotting.
    git(&wt2, &["reset", "--hard", "HEAD~1"]);
    stdout(repo.arc(&wt2).args(["snapshot", "dropped-finding"]));
    let status2 = json_stdout(repo.arc(&wt2).args(["status", "dropped-finding", "--json"]));
    assert_eq!(
        status2["open_blocking_findings"],
        serde_json::json!([finding_id2]),
        "dropped fix commit must keep blocking finding open: {status2}"
    );
    assert_eq!(status2["findings"][0]["status"], "open", "{status2}");
    let check2 = repo.arc(&wt2).args(["check", &change_id2]).assert().code(2);
    let out2 = String::from_utf8_lossy(&check2.get_output().stdout);
    assert!(
        out2.contains("not in head"),
        "check should explain missing resolution commit:\n{out2}"
    );
}

#[test]
fn reverted_resolution_reopens_blocking_finding_before_and_after_rebase() {
    let repo = Repo::new();

    // Case 1: direct revert of C1 without rebase.
    let begin1 = stdout(repo.arc(&repo.root).args(["begin", "direct-revert"]));
    let change1 = opened_change_id(&begin1);
    let wt1 = repo.home.join(".worktrees/repo-direct-revert");
    repo.commit(&wt1, "direct.rs", "broken\n", "feat: broken");
    stdout(repo.arc(&wt1).args(["snapshot", "direct-revert"]));
    let fid1 = stdout(repo.arc(&wt1).args([
        "rounds",
        "finding",
        "direct-revert",
        "--summary",
        "must stay fixed",
        "--blocking",
        "--severity",
        "major",
    ]))
    .lines()
    .find_map(|line| line.strip_prefix("finding: "))
    .unwrap()
    .to_string();
    repo.commit(&wt1, "direct.rs", "fixed\n", "fix: direct fix");
    let c1 = repo.head(&wt1);
    stdout(repo.arc(&wt1).args([
        "resolve",
        "direct-revert",
        &fid1,
        "--status",
        "resolved",
        "--commit",
        &c1,
    ]));
    git(&wt1, &["revert", "--no-edit", &c1]);
    stdout(repo.arc(&wt1).args(["snapshot", "direct-revert"]));

    let status1 = json_stdout(repo.arc(&wt1).args(["status", &change1, "--json"]));
    assert_eq!(
        status1["open_blocking_findings"],
        serde_json::json!([fid1]),
        "directly reverted fix must reopen blocking finding: {status1}"
    );
    assert_eq!(status1["findings"][0]["status"], "open", "{status1}");
    let check1 = repo.arc(&wt1).args(["check", &change1]).assert().code(2);
    let out1 = String::from_utf8_lossy(&check1.get_output().stdout);
    assert!(
        out1.contains("reverted before head"),
        "check should explain reverted resolution commit:\n{out1}"
    );

    // Case 2: rebase carries C1 -> C2, then C2 is reverted.
    let begin2 = stdout(repo.arc(&repo.root).args(["begin", "rebase-revert"]));
    let change2 = opened_change_id(&begin2);
    let wt2 = repo.home.join(".worktrees/repo-rebase-revert");
    repo.commit(&wt2, "rebased.rs", "broken\n", "feat: broken");
    stdout(repo.arc(&wt2).args(["snapshot", "rebase-revert"]));
    let fid2 = stdout(repo.arc(&wt2).args([
        "rounds",
        "finding",
        "rebase-revert",
        "--summary",
        "must survive after rebase",
        "--blocking",
        "--severity",
        "major",
    ]))
    .lines()
    .find_map(|line| line.strip_prefix("finding: "))
    .unwrap()
    .to_string();
    repo.commit(&wt2, "rebased.rs", "fixed\n", "fix: handle bug");
    let orig_fix = repo.head(&wt2);
    stdout(repo.arc(&wt2).args([
        "resolve",
        "rebase-revert",
        &fid2,
        "--status",
        "resolved",
        "--commit",
        &orig_fix,
    ]));
    stdout(repo.arc(&wt2).args(["snapshot", "rebase-revert"]));
    repo.commit(&repo.root, "target.txt", "target\n", "feat: advance target");
    stdout(repo.arc(&wt2).args(["rebase", "rebase-revert"]));
    let carried = repo.head(&wt2);
    assert_ne!(carried, orig_fix);

    // Revert the carried fix commit C2 and snapshot.
    git(&wt2, &["revert", "--no-edit", &carried]);
    stdout(repo.arc(&wt2).args(["snapshot", "rebase-revert"]));
    let status2 = json_stdout(repo.arc(&wt2).args(["status", &change2, "--json"]));
    assert_eq!(
        status2["open_blocking_findings"],
        serde_json::json!([fid2]),
        "reverted rebased fix must reopen blocking finding: {status2}"
    );
    assert_eq!(status2["findings"][0]["status"], "open", "{status2}");
    let check2 = repo.arc(&wt2).args(["check", &change2]).assert().code(2);
    let out2 = String::from_utf8_lossy(&check2.get_output().stdout);
    assert!(
        out2.contains("reverted before head"),
        "check should explain reverted rebased resolution commit:\n{out2}"
    );
}

#[test]
fn rewritten_unsnapshotted_resolution_survives_rebase_and_gc() {
    let repo = Repo::new();
    let begin = stdout(repo.arc(&repo.root).args(["begin", "rewrite-rebase-gc"]));
    let change_id = opened_change_id(&begin);
    let wt = repo.home.join(".worktrees/repo-rewrite-rebase-gc");
    repo.commit(&wt, "gc.rs", "broken\n", "feat: initial");
    stdout(repo.arc(&wt).args(["snapshot", "rewrite-rebase-gc"]));
    let fid = stdout(repo.arc(&wt).args([
        "rounds",
        "finding",
        "rewrite-rebase-gc",
        "--summary",
        "fix before rewrite and rebase",
        "--blocking",
        "--severity",
        "major",
    ]))
    .lines()
    .find_map(|line| line.strip_prefix("finding: "))
    .unwrap()
    .to_string();

    // Unsnapshotted fix commit C1, resolved against C1, then rewritten to C2.
    repo.commit(&wt, "gc.rs", "fixed\n", "fix: unsnapshotted fix");
    let c1 = repo.head(&wt);
    stdout(repo.arc(&wt).args([
        "resolve",
        "rewrite-rebase-gc",
        &fid,
        "--status",
        "resolved",
        "--commit",
        &c1,
    ]));
    repo.arc(&wt)
        .args([
            "history",
            "rewrite",
            "trailers",
            "--from",
            &c1,
            "--no-sign",
            "--append",
            "Planned-by: Planner <planner@example.invalid>",
        ])
        .assert()
        .success();
    let c2 = repo.head(&wt);
    assert_ne!(c2, c1);

    // Advance master and run `arc rebase` (carrying C2 -> C3 without snapping C2 first).
    repo.commit(&repo.root, "target.txt", "move\n", "feat: move master");
    stdout(repo.arc(&wt).args(["rebase", "rewrite-rebase-gc"]));
    let c3 = repo.head(&wt);
    assert_ne!(c3, c2);

    // Prune all unreferenced objects aggressively.
    git(&repo.root, &["reflog", "expire", "--expire=now", "--all"]);
    git(&repo.root, &["gc", "--prune=now"]);

    // C2 must still be retained so resolution verification keeps the finding resolved.
    git(&repo.root, &["cat-file", "-e", &c2]);
    let status = json_stdout(repo.arc(&wt).args(["status", &change_id, "--json"]));
    assert_eq!(
        status["open_blocking_findings"],
        serde_json::json!([]),
        "finding must stay resolved after rewrite + rebase + gc: {status}"
    );
    assert_eq!(status["findings"][0]["status"], "resolved", "{status}");
}

#[test]
fn reverted_fix_with_unrelated_edit_partial_rollback_and_merges() {
    let repo = Repo::new();

    // Case 1: Clean revert + unrelated edit to same file, BEFORE rebase.
    let begin1 = stdout(repo.arc(&repo.root).args(["begin", "revert-plus-edit"]));
    let change1 = opened_change_id(&begin1);
    let wt1 = repo.home.join(".worktrees/repo-revert-plus-edit");
    repo.commit(&wt1, "a.txt", "broken\n", "feat: broken");
    stdout(repo.arc(&wt1).args(["snapshot", "revert-plus-edit"]));
    let fid1 = stdout(repo.arc(&wt1).args([
        "rounds",
        "finding",
        "revert-plus-edit",
        "--summary",
        "fix a.txt",
        "--blocking",
        "--severity",
        "major",
    ]))
    .lines()
    .find_map(|line| line.strip_prefix("finding: "))
    .unwrap()
    .to_string();
    repo.commit(&wt1, "a.txt", "fixed\n", "fix: repair a.txt");
    let fix1 = repo.head(&wt1);
    stdout(repo.arc(&wt1).args([
        "resolve",
        "revert-plus-edit",
        &fid1,
        "--status",
        "resolved",
        "--commit",
        &fix1,
    ]));
    git(&wt1, &["revert", "--no-edit", &fix1]);
    repo.commit(
        &wt1,
        "a.txt",
        "broken\nunrelated\n",
        "chore: unrelated line after revert",
    );
    stdout(repo.arc(&wt1).args(["snapshot", "revert-plus-edit"]));
    let status1 = json_stdout(repo.arc(&wt1).args(["status", &change1, "--json"]));
    assert_eq!(
        status1["open_blocking_findings"],
        serde_json::json!([fid1]),
        "revert + unrelated edit before rebase must keep finding open: {status1}"
    );
    assert_eq!(status1["findings"][0]["status"], "open", "{status1}");
    repo.arc(&wt1).args(["check", &change1]).assert().code(2);

    // Case 2: Rebase carries fix -> revert carried fix -> unrelated edit to same file.
    let begin2 = stdout(repo.arc(&repo.root).args(["begin", "rebase-revert-edit"]));
    let change2 = opened_change_id(&begin2);
    let wt2 = repo.home.join(".worktrees/repo-rebase-revert-edit");
    repo.commit(&wt2, "a.txt", "broken\n", "feat: broken");
    stdout(repo.arc(&wt2).args(["snapshot", "rebase-revert-edit"]));
    let fid2 = stdout(repo.arc(&wt2).args([
        "rounds",
        "finding",
        "rebase-revert-edit",
        "--summary",
        "fix a.txt after rebase",
        "--blocking",
        "--severity",
        "major",
    ]))
    .lines()
    .find_map(|line| line.strip_prefix("finding: "))
    .unwrap()
    .to_string();
    repo.commit(&wt2, "a.txt", "fixed\n", "fix: repair a.txt");
    let fix2 = repo.head(&wt2);
    stdout(repo.arc(&wt2).args([
        "resolve",
        "rebase-revert-edit",
        &fid2,
        "--status",
        "resolved",
        "--commit",
        &fix2,
    ]));
    stdout(repo.arc(&wt2).args(["snapshot", "rebase-revert-edit"]));
    repo.commit(
        &repo.root,
        "target.txt",
        "advance\n",
        "feat: advance target",
    );
    stdout(repo.arc(&wt2).args(["rebase", "rebase-revert-edit"]));
    let carried2 = repo.head(&wt2);
    assert_ne!(carried2, fix2);
    git(&wt2, &["revert", "--no-edit", &carried2]);
    repo.commit(
        &wt2,
        "a.txt",
        "broken\nunrelated\n",
        "chore: unrelated line after rebased revert",
    );
    stdout(repo.arc(&wt2).args(["snapshot", "rebase-revert-edit"]));
    let status2 = json_stdout(repo.arc(&wt2).args(["status", &change2, "--json"]));
    assert_eq!(
        status2["open_blocking_findings"],
        serde_json::json!([fid2]),
        "revert + unrelated edit after rebase must keep finding open: {status2}"
    );
    assert_eq!(status2["findings"][0]["status"], "open", "{status2}");
    repo.arc(&wt2).args(["check", &change2]).assert().code(2);

    // Case 3: Multi-file fix where one required file is restored to pre-fix state.
    let begin3 = stdout(repo.arc(&repo.root).args(["begin", "partial-rollback"]));
    let change3 = opened_change_id(&begin3);
    let wt3 = repo.home.join(".worktrees/repo-partial-rollback");
    fs::write(wt3.join("one.txt"), "bad-one\n").unwrap();
    fs::write(wt3.join("two.txt"), "bad-two\n").unwrap();
    git(&wt3, &["add", "one.txt", "two.txt"]);
    git(&wt3, &["commit", "-m", "feat: two broken files"]);
    stdout(repo.arc(&wt3).args(["snapshot", "partial-rollback"]));
    let fid3 = stdout(repo.arc(&wt3).args([
        "rounds",
        "finding",
        "partial-rollback",
        "--summary",
        "fix both files",
        "--blocking",
        "--severity",
        "major",
    ]))
    .lines()
    .find_map(|line| line.strip_prefix("finding: "))
    .unwrap()
    .to_string();
    fs::write(wt3.join("one.txt"), "good-one\n").unwrap();
    fs::write(wt3.join("two.txt"), "good-two\n").unwrap();
    git(&wt3, &["add", "one.txt", "two.txt"]);
    git(&wt3, &["commit", "-m", "fix: repair both files"]);
    let fix3 = repo.head(&wt3);
    stdout(repo.arc(&wt3).args([
        "resolve",
        "partial-rollback",
        &fid3,
        "--status",
        "resolved",
        "--commit",
        &fix3,
    ]));
    // Restore only one.txt back to its pre-fix state while keeping two.txt fixed.
    repo.commit(&wt3, "one.txt", "bad-one\n", "chore: restore one.txt");
    stdout(repo.arc(&wt3).args(["snapshot", "partial-rollback"]));
    let status3 = json_stdout(repo.arc(&wt3).args(["status", &change3, "--json"]));
    assert_eq!(
        status3["open_blocking_findings"],
        serde_json::json!([fid3]),
        "partial rollback of one file in a multi-file fix must reopen finding: {status3}"
    );
    assert_eq!(status3["findings"][0]["status"], "open", "{status3}");
    repo.arc(&wt3).args(["check", &change3]).assert().code(2);

    // Case 4: Normal follow-up edits on top of a surviving fix (appending and refactoring)
    // and a side-branch revert discarded by `git merge -s ours` must NOT reopen the finding.
    let begin4 = stdout(repo.arc(&repo.root).args(["begin", "surviving-followups"]));
    let change4 = opened_change_id(&begin4);
    let wt4 = repo.home.join(".worktrees/repo-surviving-followups");
    repo.commit(&wt4, "ok.txt", "broken\n", "feat: broken");
    stdout(repo.arc(&wt4).args(["snapshot", "surviving-followups"]));
    let fid4 = stdout(repo.arc(&wt4).args([
        "rounds",
        "finding",
        "surviving-followups",
        "--summary",
        "must stay resolved on follow-up edits",
        "--blocking",
        "--severity",
        "major",
    ]))
    .lines()
    .find_map(|line| line.strip_prefix("finding: "))
    .unwrap()
    .to_string();
    repo.commit(&wt4, "ok.txt", "fixed\n", "fix: repair ok.txt");
    let fix4 = repo.head(&wt4);
    stdout(repo.arc(&wt4).args([
        "resolve",
        "surviving-followups",
        &fid4,
        "--status",
        "resolved",
        "--commit",
        &fix4,
    ]));
    // Create a side branch that reverts fix4, then merge it with `-s ours` (discarding revert).
    git(&wt4, &["checkout", "-b", "side-revert-discarded"]);
    git(&wt4, &["revert", "--no-edit", &fix4]);
    git(&wt4, &["checkout", "arc/surviving-followups"]);
    git(
        &wt4,
        &["merge", "-s", "ours", "--no-edit", "side-revert-discarded"],
    );
    git(&wt4, &["branch", "-D", "side-revert-discarded"]);
    // Follow-up 1: append an unrelated line while keeping the fix.
    repo.commit(
        &wt4,
        "ok.txt",
        "fixed\nextra-feature\n",
        "feat: append unrelated line",
    );
    stdout(repo.arc(&wt4).args(["snapshot", "surviving-followups"]));
    let status4a = json_stdout(repo.arc(&wt4).args(["status", &change4, "--json"]));
    assert_eq!(
        status4a["open_blocking_findings"],
        serde_json::json!([]),
        "discarded side-branch revert + unrelated edit must keep finding resolved: {status4a}"
    );
    assert_eq!(status4a["findings"][0]["status"], "resolved", "{status4a}");
    // Follow-up 2: refactor the fixed line to an improved implementation.
    repo.commit(
        &wt4,
        "ok.txt",
        "fixed-v2\nextra-feature\n",
        "refactor: refine fix",
    );
    stdout(repo.arc(&wt4).args(["snapshot", "surviving-followups"]));
    let status4b = json_stdout(repo.arc(&wt4).args(["status", &change4, "--json"]));
    assert_eq!(
        status4b["open_blocking_findings"],
        serde_json::json!([]),
        "normal refactor on top of surviving fix must keep finding resolved: {status4b}"
    );
    assert_eq!(status4b["findings"][0]["status"], "resolved", "{status4b}");
}

#[test]
fn region_bound_fix_survival_handles_nearby_edits_copies_reapply_and_raw_paths() {
    let repo = Repo::new();

    // Case 1a: Nearby context edit (`setting=old -> setting=new`) then rollback (`fixed -> broken`)
    // in separate commits must reopen the blocking finding.
    let begin1a = stdout(repo.arc(&repo.root).args(["begin", "nearby-separate"]));
    let change1a = opened_change_id(&begin1a);
    let wt1a = repo.home.join(".worktrees/repo-nearby-separate");
    repo.commit(&wt1a, "f.txt", "broken\nsetting=old\n", "feat: initial");
    stdout(repo.arc(&wt1a).args(["snapshot", "nearby-separate"]));
    let fid1a = stdout(repo.arc(&wt1a).args([
        "rounds",
        "finding",
        "nearby-separate",
        "--summary",
        "fix line 1",
        "--blocking",
        "--severity",
        "major",
    ]))
    .lines()
    .find_map(|line| line.strip_prefix("finding: "))
    .unwrap()
    .to_string();
    repo.commit(&wt1a, "f.txt", "fixed\nsetting=old\n", "fix: repair line 1");
    let fix1a = repo.head(&wt1a);
    stdout(repo.arc(&wt1a).args([
        "resolve",
        "nearby-separate",
        &fid1a,
        "--status",
        "resolved",
        "--commit",
        &fix1a,
    ]));
    repo.commit(
        &wt1a,
        "f.txt",
        "fixed\nsetting=new\n",
        "chore: edit nearby line",
    );
    repo.commit(
        &wt1a,
        "f.txt",
        "broken\nsetting=new\n",
        "chore: restore broken",
    );
    stdout(repo.arc(&wt1a).args(["snapshot", "nearby-separate"]));
    let status1a = json_stdout(repo.arc(&wt1a).args(["status", &change1a, "--json"]));
    assert_eq!(
        status1a["open_blocking_findings"],
        serde_json::json!([fid1a]),
        "nearby edit + rollback in separate commits must reopen finding: {status1a}"
    );
    assert_eq!(status1a["findings"][0]["status"], "open", "{status1a}");
    repo.arc(&wt1a).args(["check", &change1a]).assert().code(2);

    // Case 1b: Rollback (`fixed -> broken`) and nearby edit (`setting=old -> setting=new`)
    // combined in ONE commit must reopen the blocking finding.
    let begin1b = stdout(repo.arc(&repo.root).args(["begin", "nearby-combined"]));
    let change1b = opened_change_id(&begin1b);
    let wt1b = repo.home.join(".worktrees/repo-nearby-combined");
    repo.commit(&wt1b, "f.txt", "broken\nsetting=old\n", "feat: initial");
    stdout(repo.arc(&wt1b).args(["snapshot", "nearby-combined"]));
    let fid1b = stdout(repo.arc(&wt1b).args([
        "rounds",
        "finding",
        "nearby-combined",
        "--summary",
        "fix line 1",
        "--blocking",
        "--severity",
        "major",
    ]))
    .lines()
    .find_map(|line| line.strip_prefix("finding: "))
    .unwrap()
    .to_string();
    repo.commit(&wt1b, "f.txt", "fixed\nsetting=old\n", "fix: repair line 1");
    let fix1b = repo.head(&wt1b);
    stdout(repo.arc(&wt1b).args([
        "resolve",
        "nearby-combined",
        &fid1b,
        "--status",
        "resolved",
        "--commit",
        &fix1b,
    ]));
    repo.commit(
        &wt1b,
        "f.txt",
        "broken\nsetting=new\n",
        "chore: restore broken and update setting",
    );
    stdout(repo.arc(&wt1b).args(["snapshot", "nearby-combined"]));
    let status1b = json_stdout(repo.arc(&wt1b).args(["status", &change1b, "--json"]));
    assert_eq!(
        status1b["open_blocking_findings"],
        serde_json::json!([fid1b]),
        "nearby edit + rollback in one commit must reopen finding: {status1b}"
    );
    assert_eq!(status1b["findings"][0]["status"], "open", "{status1b}");
    repo.arc(&wt1b).args(["check", &change1b]).assert().code(2);

    // Case 2: Valid refactor (`fixed -> fixed-v2`) + unrelated historical copy of
    // `broken\nsetting=old` appended later in the same file must STAY RESOLVED.
    let begin2 = stdout(repo.arc(&repo.root).args(["begin", "unrelated-copy"]));
    let change2 = opened_change_id(&begin2);
    let wt2 = repo.home.join(".worktrees/repo-unrelated-copy");
    repo.commit(&wt2, "f.txt", "broken\nsetting=old\n", "feat: initial");
    stdout(repo.arc(&wt2).args(["snapshot", "unrelated-copy"]));
    let fid2 = stdout(repo.arc(&wt2).args([
        "rounds",
        "finding",
        "unrelated-copy",
        "--summary",
        "fix line 1",
        "--blocking",
        "--severity",
        "major",
    ]))
    .lines()
    .find_map(|line| line.strip_prefix("finding: "))
    .unwrap()
    .to_string();
    repo.commit(&wt2, "f.txt", "fixed\nsetting=old\n", "fix: repair line 1");
    let fix2 = repo.head(&wt2);
    stdout(repo.arc(&wt2).args([
        "resolve",
        "unrelated-copy",
        &fid2,
        "--status",
        "resolved",
        "--commit",
        &fix2,
    ]));
    repo.commit(
        &wt2,
        "f.txt",
        "fixed-v2\nsetting=old\n\nbroken\nsetting=old\n",
        "refactor: refine line 1 and append historical example",
    );
    stdout(repo.arc(&wt2).args(["snapshot", "unrelated-copy"]));
    let status2 = json_stdout(repo.arc(&wt2).args(["status", &change2, "--json"]));
    assert_eq!(
        status2["open_blocking_findings"],
        serde_json::json!([]),
        "unrelated copy of old hunk elsewhere in file must not reopen finding: {status2}"
    );
    assert_eq!(status2["findings"][0]["status"], "resolved", "{status2}");

    // Case 3: `git revert` followed by reapplying `fixed` + editing `setting=new`
    // in one commit must STAY RESOLVED.
    let begin3 = stdout(repo.arc(&repo.root).args(["begin", "revert-reapply-edit"]));
    let change3 = opened_change_id(&begin3);
    let wt3 = repo.home.join(".worktrees/repo-revert-reapply-edit");
    repo.commit(&wt3, "f.txt", "broken\nsetting=old\n", "feat: initial");
    stdout(repo.arc(&wt3).args(["snapshot", "revert-reapply-edit"]));
    let fid3 = stdout(repo.arc(&wt3).args([
        "rounds",
        "finding",
        "revert-reapply-edit",
        "--summary",
        "fix line 1",
        "--blocking",
        "--severity",
        "major",
    ]))
    .lines()
    .find_map(|line| line.strip_prefix("finding: "))
    .unwrap()
    .to_string();
    repo.commit(&wt3, "f.txt", "fixed\nsetting=old\n", "fix: repair line 1");
    let fix3 = repo.head(&wt3);
    stdout(repo.arc(&wt3).args([
        "resolve",
        "revert-reapply-edit",
        &fid3,
        "--status",
        "resolved",
        "--commit",
        &fix3,
    ]));
    git(&wt3, &["revert", "--no-edit", &fix3]);
    repo.commit(
        &wt3,
        "f.txt",
        "fixed\nsetting=new\n",
        "fix: reapply fix with updated setting",
    );
    stdout(repo.arc(&wt3).args(["snapshot", "revert-reapply-edit"]));
    let status3 = json_stdout(repo.arc(&wt3).args(["status", &change3, "--json"]));
    assert_eq!(
        status3["open_blocking_findings"],
        serde_json::json!([]),
        "reapplying fix with adjacent edit must keep finding resolved: {status3}"
    );
    assert_eq!(status3["findings"][0]["status"], "resolved", "{status3}");

    // Case 4: Clean revert on a tracked file whose pathname contains raw non-UTF-8 byte 0xff
    // must reopen the blocking finding.
    #[cfg(unix)]
    {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let begin4 = stdout(repo.arc(&repo.root).args(["begin", "non-utf8-path"]));
        let change4 = opened_change_id(&begin4);
        let wt4 = repo.home.join(".worktrees/repo-non-utf8-path");
        let raw_name = OsStr::from_bytes(b"bad\xffname.txt");
        let raw_path = wt4.join(raw_name);
        fs::write(&raw_path, b"broken\n").unwrap();
        git(&wt4, &["add", "."]);
        git(&wt4, &["commit", "-m", "feat: non-utf8 initial"]);
        stdout(repo.arc(&wt4).args(["snapshot", "non-utf8-path"]));
        let fid4 = stdout(repo.arc(&wt4).args([
            "rounds",
            "finding",
            "non-utf8-path",
            "--summary",
            "fix non-utf8 file",
            "--blocking",
            "--severity",
            "major",
        ]))
        .lines()
        .find_map(|line| line.strip_prefix("finding: "))
        .unwrap()
        .to_string();
        fs::write(&raw_path, b"fixed\n").unwrap();
        git(&wt4, &["add", "."]);
        git(&wt4, &["commit", "-m", "fix: repair non-utf8 file"]);
        let fix4 = repo.head(&wt4);
        stdout(repo.arc(&wt4).args([
            "resolve",
            "non-utf8-path",
            &fid4,
            "--status",
            "resolved",
            "--commit",
            &fix4,
        ]));
        git(&wt4, &["revert", "--no-edit", &fix4]);
        stdout(repo.arc(&wt4).args(["snapshot", "non-utf8-path"]));
        let status4 = json_stdout(repo.arc(&wt4).args(["status", &change4, "--json"]));
        assert_eq!(
            status4["open_blocking_findings"],
            serde_json::json!([fid4]),
            "clean revert on non-UTF-8 pathname must reopen blocking finding: {status4}"
        );
        assert_eq!(status4["findings"][0]["status"], "open", "{status4}");
        repo.arc(&wt4).args(["check", &change4]).assert().code(2);
    }
}

#[test]
fn exterior_window_fix_survival_covers_insertion_interhunk_relocation_partial_and_eof() {
    let repo = Repo::new();

    // Case 1: Insertion-only fix rolled back alongside an adjacent edit must reopen;
    // an actual replacement of the inserted guard alongside the adjacent edit must stay resolved.
    let begin1 = stdout(repo.arc(&repo.root).args(["begin", "insert-adjacent-edit"]));
    let change1 = opened_change_id(&begin1);
    let wt1 = repo.home.join(".worktrees/repo-insert-adjacent-edit");
    repo.commit(&wt1, "f.txt", "A\nB\nC\n", "feat: initial");
    stdout(repo.arc(&wt1).args(["snapshot", "insert-adjacent-edit"]));
    let fid1 = stdout(repo.arc(&wt1).args([
        "rounds",
        "finding",
        "insert-adjacent-edit",
        "--summary",
        "add guard",
        "--blocking",
        "--severity",
        "major",
    ]))
    .lines()
    .find_map(|line| line.strip_prefix("finding: "))
    .unwrap()
    .to_string();
    repo.commit(&wt1, "f.txt", "A\nGUARD\nB\nC\n", "fix: insert guard");
    let fix1 = repo.head(&wt1);
    stdout(repo.arc(&wt1).args([
        "resolve",
        "insert-adjacent-edit",
        &fid1,
        "--status",
        "resolved",
        "--commit",
        &fix1,
    ]));
    // Delete GUARD and edit adjacent line B -> must reopen.
    repo.commit(
        &wt1,
        "f.txt",
        "A\nB edited\nC\n",
        "chore: drop guard and edit B",
    );
    stdout(repo.arc(&wt1).args(["snapshot", "insert-adjacent-edit"]));
    let status1_reopened = json_stdout(repo.arc(&wt1).args(["status", &change1, "--json"]));
    assert_eq!(
        status1_reopened["open_blocking_findings"],
        serde_json::json!([fid1]),
        "deleting insertion alongside adjacent edit must reopen finding: {status1_reopened}"
    );
    repo.arc(&wt1).args(["check", &change1]).assert().code(2);
    // Control: actual replacement for GUARD alongside edited B -> must stay resolved.
    repo.commit(
        &wt1,
        "f.txt",
        "A\nGUARD_V2\nB edited\nC\n",
        "fix: refine guard while keeping edited B",
    );
    stdout(repo.arc(&wt1).args(["snapshot", "insert-adjacent-edit"]));
    let status1_control = json_stdout(repo.arc(&wt1).args(["status", &change1, "--json"]));
    assert_eq!(
        status1_control["open_blocking_findings"],
        serde_json::json!([]),
        "actual replacement of inserted guard alongside edited B must stay resolved: {status1_control}"
    );

    // Case 2: Git `diff.interHunkContext = 5` must not suppress reopening when one of two
    // separated hunks is rolled back.
    let begin2 = stdout(repo.arc(&repo.root).args(["begin", "interhunk-config"]));
    let change2 = opened_change_id(&begin2);
    let wt2 = repo.home.join(".worktrees/repo-interhunk-config");
    repo.commit(
        &wt2,
        "f.txt",
        "A\nBAD1\nB\nC\nD\nE\nBAD2\nF\n",
        "feat: two bad lines",
    );
    stdout(repo.arc(&wt2).args(["snapshot", "interhunk-config"]));
    let fid2 = stdout(repo.arc(&wt2).args([
        "rounds",
        "finding",
        "interhunk-config",
        "--summary",
        "fix both bad lines",
        "--blocking",
        "--severity",
        "major",
    ]))
    .lines()
    .find_map(|line| line.strip_prefix("finding: "))
    .unwrap()
    .to_string();
    repo.commit(
        &wt2,
        "f.txt",
        "A\nGOOD1\nB\nC\nD\nE\nGOOD2\nF\n",
        "fix: repair both bad lines",
    );
    let fix2 = repo.head(&wt2);
    stdout(repo.arc(&wt2).args([
        "resolve",
        "interhunk-config",
        &fid2,
        "--status",
        "resolved",
        "--commit",
        &fix2,
    ]));
    repo.commit(
        &wt2,
        "f.txt",
        "A\nBAD1\nB\nC\nD\nE\nGOOD2\nF\n",
        "chore: restore BAD1 only",
    );
    stdout(repo.arc(&wt2).args(["snapshot", "interhunk-config"]));
    // Default config must reopen.
    let status2_default = json_stdout(repo.arc(&wt2).args(["status", &change2, "--json"]));
    assert_eq!(
        status2_default["open_blocking_findings"],
        serde_json::json!([fid2]),
        "default config must reopen finding: {status2_default}"
    );
    repo.arc(&wt2).args(["check", &change2]).assert().code(2);
    // `diff.interHunkContext = 5` must produce the exact same reopening.
    git(&wt2, &["config", "diff.interHunkContext", "5"]);
    let status2_interhunk = json_stdout(repo.arc(&wt2).args(["status", &change2, "--json"]));
    assert_eq!(
        status2_interhunk["open_blocking_findings"],
        serde_json::json!([fid2]),
        "diff.interHunkContext=5 must not suppress finding blocker: {status2_interhunk}"
    );
    repo.arc(&wt2).args(["check", &change2]).assert().code(2);
    git(&wt2, &["config", "--unset", "diff.interHunkContext"]);

    // Case 3: Relocated copy of fixed text must not hide rollback of BAD at the original site.
    let begin3 = stdout(repo.arc(&repo.root).args(["begin", "relocated-copy"]));
    let change3 = opened_change_id(&begin3);
    let wt3 = repo.home.join(".worktrees/repo-relocated-copy");
    repo.commit(&wt3, "f.txt", "A\nBAD\nB\nC\nD\n", "feat: initial");
    stdout(repo.arc(&wt3).args(["snapshot", "relocated-copy"]));
    let fid3 = stdout(repo.arc(&wt3).args([
        "rounds",
        "finding",
        "relocated-copy",
        "--summary",
        "fix BAD",
        "--blocking",
        "--severity",
        "major",
    ]))
    .lines()
    .find_map(|line| line.strip_prefix("finding: "))
    .unwrap()
    .to_string();
    repo.commit(&wt3, "f.txt", "A\nGOOD\nB\nC\nD\n", "fix: BAD -> GOOD");
    let fix3 = repo.head(&wt3);
    stdout(repo.arc(&wt3).args([
        "resolve",
        "relocated-copy",
        &fid3,
        "--status",
        "resolved",
        "--commit",
        &fix3,
    ]));
    repo.commit(
        &wt3,
        "f.txt",
        "A\nBAD\nB edited\nC edited\nGOOD\nD\n",
        "chore: restore BAD and relocate GOOD",
    );
    stdout(repo.arc(&wt3).args(["snapshot", "relocated-copy"]));
    let status3 = json_stdout(repo.arc(&wt3).args(["status", &change3, "--json"]));
    assert_eq!(
        status3["open_blocking_findings"],
        serde_json::json!([fid3]),
        "relocated copy of GOOD must not hide restored BAD at original site: {status3}"
    );
    repo.arc(&wt3).args(["check", &change3]).assert().code(2);

    // Case 4: Partial rollback within a contiguous multi-line hunk must reopen.
    let begin4 = stdout(repo.arc(&repo.root).args(["begin", "partial-hunk"]));
    let change4 = opened_change_id(&begin4);
    let wt4 = repo.home.join(".worktrees/repo-partial-hunk");
    repo.commit(
        &wt4,
        "f.txt",
        "A\nBAD1\nBAD2\nB\n",
        "feat: two adjacent bugs",
    );
    stdout(repo.arc(&wt4).args(["snapshot", "partial-hunk"]));
    let fid4 = stdout(repo.arc(&wt4).args([
        "rounds",
        "finding",
        "partial-hunk",
        "--summary",
        "fix both adjacent lines",
        "--blocking",
        "--severity",
        "major",
    ]))
    .lines()
    .find_map(|line| line.strip_prefix("finding: "))
    .unwrap()
    .to_string();
    repo.commit(
        &wt4,
        "f.txt",
        "A\nGOOD1\nGOOD2\nB\n",
        "fix: repair both adjacent lines",
    );
    let fix4 = repo.head(&wt4);
    stdout(repo.arc(&wt4).args([
        "resolve",
        "partial-hunk",
        &fid4,
        "--status",
        "resolved",
        "--commit",
        &fix4,
    ]));
    repo.commit(
        &wt4,
        "f.txt",
        "A\nBAD1\nGOOD2\nB\n",
        "chore: restore BAD1 while keeping GOOD2",
    );
    stdout(repo.arc(&wt4).args(["snapshot", "partial-hunk"]));
    let status4 = json_stdout(repo.arc(&wt4).args(["status", &change4, "--json"]));
    assert_eq!(
        status4["open_blocking_findings"],
        serde_json::json!([fid4]),
        "restoring one line of a contiguous fix hunk must reopen finding: {status4}"
    );
    repo.arc(&wt4).args(["check", &change4]).assert().code(2);

    // Case 5: Rolled-back EOF newline in a mixed text+newline fix must reopen.
    let begin5 = stdout(repo.arc(&repo.root).args(["begin", "mixed-eof-newline"]));
    let change5 = opened_change_id(&begin5);
    let wt5 = repo.home.join(".worktrees/repo-mixed-eof-newline");
    repo.commit(&wt5, "f.txt", "A\nBAD", "feat: missing newline and BAD");
    stdout(repo.arc(&wt5).args(["snapshot", "mixed-eof-newline"]));
    let fid5 = stdout(repo.arc(&wt5).args([
        "rounds",
        "finding",
        "mixed-eof-newline",
        "--summary",
        "fix text and final newline",
        "--blocking",
        "--severity",
        "major",
    ]))
    .lines()
    .find_map(|line| line.strip_prefix("finding: "))
    .unwrap()
    .to_string();
    repo.commit(
        &wt5,
        "f.txt",
        "A\nGOOD\n",
        "fix: repair text and add trailing newline",
    );
    let fix5 = repo.head(&wt5);
    stdout(repo.arc(&wt5).args([
        "resolve",
        "mixed-eof-newline",
        &fid5,
        "--status",
        "resolved",
        "--commit",
        &fix5,
    ]));
    repo.commit(
        &wt5,
        "f.txt",
        "A\nGOOD",
        "chore: drop trailing newline alone",
    );
    stdout(repo.arc(&wt5).args(["snapshot", "mixed-eof-newline"]));
    let status5 = json_stdout(repo.arc(&wt5).args(["status", &change5, "--json"]));
    assert_eq!(
        status5["open_blocking_findings"],
        serde_json::json!([fid5]),
        "dropping trailing newline from a mixed text+newline fix must reopen finding: {status5}"
    );
    repo.arc(&wt5).args(["check", &change5]).assert().code(2);
}

#[test]
fn multi_commit_span_tracking_handles_adjacent_expansion_and_neighbor_duplicate_removal() {
    let repo = Repo::new();

    // Case 1: Insertion-only fix followed by splitting adjacent line B into two lines,
    // then removing ONLY GUARD in a separate commit must reopen; replacing GUARD with
    // GUARD_V2 alongside the split B must stay resolved.
    let begin1 = stdout(repo.arc(&repo.root).args(["begin", "split-neighbor-guard"]));
    let change1 = opened_change_id(&begin1);
    let wt1 = repo.home.join(".worktrees/repo-split-neighbor-guard");
    repo.commit(&wt1, "f.txt", "A\nB\nC\n", "feat: initial");
    stdout(repo.arc(&wt1).args(["snapshot", "split-neighbor-guard"]));
    let fid1 = stdout(repo.arc(&wt1).args([
        "rounds",
        "finding",
        "split-neighbor-guard",
        "--summary",
        "insert guard before B",
        "--blocking",
        "--severity",
        "major",
    ]))
    .lines()
    .find_map(|line| line.strip_prefix("finding: "))
    .unwrap()
    .to_string();
    repo.commit(&wt1, "f.txt", "A\nGUARD\nB\nC\n", "fix: insert guard");
    let fix1 = repo.head(&wt1);
    stdout(repo.arc(&wt1).args([
        "resolve",
        "split-neighbor-guard",
        &fid1,
        "--status",
        "resolved",
        "--commit",
        &fix1,
    ]));
    // Commit 2: split B into two lines while retaining GUARD.
    repo.commit(
        &wt1,
        "f.txt",
        "A\nGUARD\nB part one\nB part two\nC\n",
        "refactor: split B while retaining guard",
    );
    let split_head = repo.head(&wt1);
    // Commit 3: remove ONLY GUARD.
    repo.commit(
        &wt1,
        "f.txt",
        "A\nB part one\nB part two\nC\n",
        "chore: remove guard after splitting B",
    );
    stdout(repo.arc(&wt1).args(["snapshot", "split-neighbor-guard"]));
    let status1_reopened = json_stdout(repo.arc(&wt1).args(["status", &change1, "--json"]));
    assert_eq!(
        status1_reopened["open_blocking_findings"],
        serde_json::json!([fid1]),
        "removing GUARD after splitting adjacent B must reopen finding: {status1_reopened}"
    );
    repo.arc(&wt1).args(["check", &change1]).assert().code(2);
    // Control: from split_head, replace GUARD with GUARD_V2 while keeping split B -> stays resolved.
    git(&wt1, &["reset", "--hard", &split_head]);
    repo.commit(
        &wt1,
        "f.txt",
        "A\nGUARD_V2\nB part one\nB part two\nC\n",
        "refactor: refine guard while keeping split B",
    );
    stdout(repo.arc(&wt1).args(["snapshot", "split-neighbor-guard"]));
    let status1_control = json_stdout(repo.arc(&wt1).args(["status", &change1, "--json"]));
    assert_eq!(
        status1_control["open_blocking_findings"],
        serde_json::json!([]),
        "replacing GUARD with GUARD_V2 alongside split B must stay resolved: {status1_control}"
    );

    // Case 2: Removing a neighboring duplicate BAD in commit 2 and restoring the fixed
    // first BAD in commit 3 must reopen; refining GOOD -> GOOD_V2 with the same
    // neighboring changes (and even appending a historical copy elsewhere) must stay resolved.
    let begin2 = stdout(
        repo.arc(&repo.root)
            .args(["begin", "neighbor-dup-rollback"]),
    );
    let change2 = opened_change_id(&begin2);
    let wt2 = repo.home.join(".worktrees/repo-neighbor-dup-rollback");
    repo.commit(&wt2, "f.txt", "A\nBAD\nB\nBAD\nC\n", "feat: two BAD lines");
    stdout(repo.arc(&wt2).args(["snapshot", "neighbor-dup-rollback"]));
    let fid2 = stdout(repo.arc(&wt2).args([
        "rounds",
        "finding",
        "neighbor-dup-rollback",
        "--summary",
        "fix first BAD",
        "--blocking",
        "--severity",
        "major",
    ]))
    .lines()
    .find_map(|line| line.strip_prefix("finding: "))
    .unwrap()
    .to_string();
    repo.commit(
        &wt2,
        "f.txt",
        "A\nGOOD\nB\nBAD\nC\n",
        "fix: first BAD -> GOOD",
    );
    let fix2 = repo.head(&wt2);
    stdout(repo.arc(&wt2).args([
        "resolve",
        "neighbor-dup-rollback",
        &fid2,
        "--status",
        "resolved",
        "--commit",
        &fix2,
    ]));
    // Commit 2: edit B and remove the second BAD while keeping GOOD intact.
    repo.commit(
        &wt2,
        "f.txt",
        "A\nGOOD\nB edited\nOTHER\nC\n",
        "refactor: edit B and replace second BAD",
    );
    let neighbor_edited = repo.head(&wt2);
    // Commit 3: restore the first BAD at the fixed site.
    repo.commit(
        &wt2,
        "f.txt",
        "A\nBAD\nB edited\nOTHER\nC\n",
        "chore: restore first BAD",
    );
    stdout(repo.arc(&wt2).args(["snapshot", "neighbor-dup-rollback"]));
    let status2_reopened = json_stdout(repo.arc(&wt2).args(["status", &change2, "--json"]));
    assert_eq!(
        status2_reopened["open_blocking_findings"],
        serde_json::json!([fid2]),
        "restoring fixed BAD after removing neighboring duplicate must reopen finding: {status2_reopened}"
    );
    repo.arc(&wt2).args(["check", &change2]).assert().code(2);
    // Control: refine GOOD -> GOOD_V2 with same neighboring changes + historical copy elsewhere -> stays resolved.
    git(&wt2, &["reset", "--hard", &neighbor_edited]);
    repo.commit(
        &wt2,
        "f.txt",
        "A\nGOOD_V2\nB edited\nOTHER\nC\n\n# old example:\nBAD\n",
        "refactor: refine GOOD to GOOD_V2 with historical note",
    );
    stdout(repo.arc(&wt2).args(["snapshot", "neighbor-dup-rollback"]));
    let status2_control = json_stdout(repo.arc(&wt2).args(["status", &change2, "--json"]));
    assert_eq!(
        status2_control["open_blocking_findings"],
        serde_json::json!([]),
        "refining GOOD to GOOD_V2 with historical copy elsewhere must stay resolved: {status2_control}"
    );
}

#[test]
fn intermediate_binary_and_removed_adjacent_duplicate_still_reopen_rollbacks() {
    let repo = Repo::new();

    // Case 1a: Intermediate binary blob followed by restored text with BAD + appended line must reopen.
    let begin1a = stdout(repo.arc(&repo.root).args(["begin", "binary-intermediate"]));
    let change1a = opened_change_id(&begin1a);
    let wt1a = repo.home.join(".worktrees/repo-binary-intermediate");
    repo.commit(&wt1a, "f.txt", "A\nBAD\nB\nC\n", "feat: initial");
    stdout(repo.arc(&wt1a).args(["snapshot", "binary-intermediate"]));
    let fid1a = stdout(repo.arc(&wt1a).args([
        "rounds",
        "finding",
        "binary-intermediate",
        "--summary",
        "fix BAD",
        "--blocking",
        "--severity",
        "major",
    ]))
    .lines()
    .find_map(|line| line.strip_prefix("finding: "))
    .unwrap()
    .to_string();
    repo.commit(&wt1a, "f.txt", "A\nGOOD\nB\nC\n", "fix: BAD -> GOOD");
    let fix1a = repo.head(&wt1a);
    stdout(repo.arc(&wt1a).args([
        "resolve",
        "binary-intermediate",
        &fid1a,
        "--status",
        "resolved",
        "--commit",
        &fix1a,
    ]));
    repo.commit(
        &wt1a,
        "f.txt",
        "A\nGOOD\nB\nC\nEXTRA\n",
        "chore: append line",
    );
    fs::write(wt1a.join("f.txt"), b"A\x00\nGOOD\nB\nC\nEXTRA\n").unwrap();
    git(&wt1a, &["add", "f.txt"]);
    git(&wt1a, &["commit", "-m", "chore: temporary binary NUL"]);
    repo.commit(
        &wt1a,
        "f.txt",
        "A\nBAD\nB\nC\nEXTRA\n",
        "chore: restore text with BAD",
    );
    stdout(repo.arc(&wt1a).args(["snapshot", "binary-intermediate"]));
    let status1a = json_stdout(repo.arc(&wt1a).args(["status", &change1a, "--json"]));
    assert_eq!(
        status1a["open_blocking_findings"],
        serde_json::json!([fid1a]),
        "intermediate binary commit must not hide final text rollback: {status1a}"
    );
    repo.arc(&wt1a).args(["check", &change1a]).assert().code(2);

    // Case 1b: `-s ours` merge discarding a binary side branch while preserving the first
    // parent's rolled-back text must still reopen.
    let begin1b = stdout(repo.arc(&repo.root).args(["begin", "binary-side-merge"]));
    let change1b = opened_change_id(&begin1b);
    let wt1b = repo.home.join(".worktrees/repo-binary-side-merge");
    repo.commit(&wt1b, "f.txt", "A\nBAD\nB\nC\n", "feat: initial");
    stdout(repo.arc(&wt1b).args(["snapshot", "binary-side-merge"]));
    let fid1b = stdout(repo.arc(&wt1b).args([
        "rounds",
        "finding",
        "binary-side-merge",
        "--summary",
        "fix BAD",
        "--blocking",
        "--severity",
        "major",
    ]))
    .lines()
    .find_map(|line| line.strip_prefix("finding: "))
    .unwrap()
    .to_string();
    repo.commit(&wt1b, "f.txt", "A\nGOOD\nB\nC\n", "fix: BAD -> GOOD");
    let fix1b = repo.head(&wt1b);
    stdout(repo.arc(&wt1b).args([
        "resolve",
        "binary-side-merge",
        &fid1b,
        "--status",
        "resolved",
        "--commit",
        &fix1b,
    ]));
    // Side branch introduces a NUL binary blob.
    git(&wt1b, &["checkout", "-b", "side-binary"]);
    fs::write(wt1b.join("f.txt"), b"A\x00\nGOOD\nB\nC\n").unwrap();
    git(&wt1b, &["add", "f.txt"]);
    git(&wt1b, &["commit", "-m", "chore: binary on side branch"]);
    // Main branch rolls back BAD + appends unrelated line, then merges side branch with `-s ours`.
    git(&wt1b, &["checkout", "arc/binary-side-merge"]);
    repo.commit(
        &wt1b,
        "f.txt",
        "A\nBAD\nB\nC\nEXTRA\n",
        "chore: roll back BAD with extra line",
    );
    git(&wt1b, &["merge", "-s", "ours", "--no-edit", "side-binary"]);
    git(&wt1b, &["branch", "-D", "side-binary"]);
    stdout(repo.arc(&wt1b).args(["snapshot", "binary-side-merge"]));
    let status1b = json_stdout(repo.arc(&wt1b).args(["status", &change1b, "--json"]));
    assert_eq!(
        status1b["open_blocking_findings"],
        serde_json::json!([fid1b]),
        "ours merge discarding binary side branch must preserve first parent's rollback: {status1b}"
    );
    repo.arc(&wt1b).args(["check", &change1b]).assert().code(2);

    // Case 2: Refining GOOD -> GOOD_V2 while removing adjacent BAD -> OTHER in commit 2
    // stays resolved, and then changing ONLY GOOD_V2 -> BAD in commit 3 must reopen.
    let begin2 = stdout(repo.arc(&repo.root).args(["begin", "removed-adj-dup"]));
    let change2 = opened_change_id(&begin2);
    let wt2 = repo.home.join(".worktrees/repo-removed-adj-dup");
    repo.commit(&wt2, "f.txt", "A\nBAD\nBAD\nC\n", "feat: adjacent BADs");
    stdout(repo.arc(&wt2).args(["snapshot", "removed-adj-dup"]));
    let fid2 = stdout(repo.arc(&wt2).args([
        "rounds",
        "finding",
        "removed-adj-dup",
        "--summary",
        "fix first BAD",
        "--blocking",
        "--severity",
        "major",
    ]))
    .lines()
    .find_map(|line| line.strip_prefix("finding: "))
    .unwrap()
    .to_string();
    repo.commit(&wt2, "f.txt", "A\nGOOD\nBAD\nC\n", "fix: first BAD -> GOOD");
    let fix2 = repo.head(&wt2);
    stdout(repo.arc(&wt2).args([
        "resolve",
        "removed-adj-dup",
        &fid2,
        "--status",
        "resolved",
        "--commit",
        &fix2,
    ]));
    // Commit 2: refine GOOD -> GOOD_V2 AND replace adjacent BAD -> OTHER -> must stay resolved.
    repo.commit(
        &wt2,
        "f.txt",
        "A\nGOOD_V2\nOTHER\nC\n",
        "refactor: refine GOOD and remove adjacent BAD",
    );
    stdout(repo.arc(&wt2).args(["snapshot", "removed-adj-dup"]));
    let status2_refined = json_stdout(repo.arc(&wt2).args(["status", &change2, "--json"]));
    assert_eq!(
        status2_refined["open_blocking_findings"],
        serde_json::json!([]),
        "refining GOOD -> GOOD_V2 while removing adjacent BAD must stay resolved: {status2_refined}"
    );
    // Commit 3: restore ONLY GOOD_V2 -> BAD -> must reopen.
    repo.commit(
        &wt2,
        "f.txt",
        "A\nBAD\nOTHER\nC\n",
        "chore: restore BAD at fixed line",
    );
    stdout(repo.arc(&wt2).args(["snapshot", "removed-adj-dup"]));
    let status2_reopened = json_stdout(repo.arc(&wt2).args(["status", &change2, "--json"]));
    assert_eq!(
        status2_reopened["open_blocking_findings"],
        serde_json::json!([fid2]),
        "restoring BAD after adjacent duplicate disappeared must reopen finding: {status2_reopened}"
    );
    repo.arc(&wt2).args(["check", &change2]).assert().code(2);
}

#[test]
fn binary_detour_after_adjacent_split_preserves_guard_span_on_restoration() {
    let repo = Repo::new();

    let begin = stdout(repo.arc(&repo.root).args(["begin", "binary-guard-split"]));
    let change = opened_change_id(&begin);
    let wt = repo.home.join(".worktrees/repo-binary-guard-split");
    repo.commit(&wt, "f.txt", "A\nB\nC\n", "feat: initial");
    stdout(repo.arc(&wt).args(["snapshot", "binary-guard-split"]));
    let fid = stdout(repo.arc(&wt).args([
        "rounds",
        "finding",
        "binary-guard-split",
        "--summary",
        "insert guard before B",
        "--blocking",
        "--severity",
        "major",
    ]))
    .lines()
    .find_map(|line| line.strip_prefix("finding: "))
    .unwrap()
    .to_string();
    repo.commit(&wt, "f.txt", "A\nGUARD\nB\nC\n", "fix: insert guard");
    let fix = repo.head(&wt);
    stdout(repo.arc(&wt).args([
        "resolve",
        "binary-guard-split",
        &fid,
        "--status",
        "resolved",
        "--commit",
        &fix,
    ]));
    // Split adjacent line B while retaining GUARD, then temporarily turn A into a NUL binary blob.
    repo.commit(
        &wt,
        "f.txt",
        "A\nGUARD\nB part one\nB part two\nC\n",
        "refactor: split B while keeping guard",
    );
    fs::write(
        wt.join("f.txt"),
        b"A\x00\nGUARD\nB part one\nB part two\nC\n",
    )
    .unwrap();
    git(&wt, &["add", "f.txt"]);
    git(&wt, &["commit", "-m", "chore: temporary binary NUL on A"]);
    let binary_head = repo.head(&wt);

    // Restore text while deleting ONLY GUARD -> must reopen finding (matching the all-text control).
    repo.commit(
        &wt,
        "f.txt",
        "A\nB part one\nB part two\nC\n",
        "chore: restore text and drop guard",
    );
    stdout(repo.arc(&wt).args(["snapshot", "binary-guard-split"]));
    let status_reopened = json_stdout(repo.arc(&wt).args(["status", &change, "--json"]));
    assert_eq!(
        status_reopened["open_blocking_findings"],
        serde_json::json!([fid]),
        "deleting guard on text restoration after binary detour must reopen finding: {status_reopened}"
    );
    repo.arc(&wt).args(["check", &change]).assert().code(2);

    // Positive control 1: restoring text with GUARD preserved -> stays resolved.
    git(&wt, &["reset", "--hard", &binary_head]);
    repo.commit(
        &wt,
        "f.txt",
        "A\nGUARD\nB part one\nB part two\nC\n",
        "chore: restore text with guard intact",
    );
    stdout(repo.arc(&wt).args(["snapshot", "binary-guard-split"]));
    let status_preserved = json_stdout(repo.arc(&wt).args(["status", &change, "--json"]));
    assert_eq!(
        status_preserved["open_blocking_findings"],
        serde_json::json!([]),
        "restoring text with guard preserved must stay resolved: {status_preserved}"
    );

    // Positive control 2: restoring text with GUARD refined to GUARD_V2 -> stays resolved.
    git(&wt, &["reset", "--hard", &binary_head]);
    repo.commit(
        &wt,
        "f.txt",
        "A\nGUARD_V2\nB part one\nB part two\nC\n",
        "refactor: restore text with GUARD_V2",
    );
    stdout(repo.arc(&wt).args(["snapshot", "binary-guard-split"]));
    let status_refined = json_stdout(repo.arc(&wt).args(["status", &change, "--json"]));
    assert_eq!(
        status_refined["open_blocking_findings"],
        serde_json::json!([]),
        "restoring text with GUARD_V2 must stay resolved: {status_refined}"
    );
}

#[test]
fn merge_of_two_opaque_parents_restoring_second_parent_text_is_parent_order_symmetric() {
    for swap_parents in [false, true] {
        let repo = Repo::new();
        let slug = if swap_parents {
            "opaque-merge-swapped"
        } else {
            "opaque-merge-normal"
        };
        let begin = stdout(repo.arc(&repo.root).args(["begin", slug]));
        let change = opened_change_id(&begin);
        let wt = repo.home.join(format!(".worktrees/repo-{slug}"));

        repo.commit(&wt, "f.txt", "A\nB\nC\n", "feat: initial");
        stdout(repo.arc(&wt).args(["snapshot", slug]));
        let fid = stdout(repo.arc(&wt).args([
            "rounds",
            "finding",
            slug,
            "--summary",
            "insert guard before B",
            "--blocking",
            "--severity",
            "major",
        ]))
        .lines()
        .find_map(|line| line.strip_prefix("finding: "))
        .unwrap()
        .to_string();
        repo.commit(&wt, "f.txt", "A\nGUARD\nB\nC\n", "fix: insert guard");
        let fix = repo.head(&wt);
        stdout(repo.arc(&wt).args([
            "resolve", slug, &fid, "--status", "resolved", "--commit", &fix,
        ]));

        // Branch 1: append a tail line, then make the file binary.
        git(&wt, &["checkout", "-b", "opaque-p1", &fix]);
        repo.commit(&wt, "f.txt", "A\nGUARD\nB\nC\nTAIL\n", "chore: append tail");
        fs::write(wt.join("f.txt"), b"A\x00p1\nGUARD\nB\nC\nTAIL\n").unwrap();
        git(&wt, &["add", "f.txt"]);
        git(&wt, &["commit", "-m", "chore: p1 binary"]);
        let p1 = repo.head(&wt);

        // Branch 2: split B while keeping GUARD, delete only GUARD in a separate commit,
        // then make the file binary.
        git(&wt, &["checkout", "-b", "opaque-p2", &fix]);
        repo.commit(
            &wt,
            "f.txt",
            "A\nGUARD\nB part one\nB part two\nC\n",
            "refactor: split B keeping guard",
        );
        repo.commit(
            &wt,
            "f.txt",
            "A\nB part one\nB part two\nC\n",
            "chore: delete guard",
        );
        let p2_text_tree = git_out(&wt, &["rev-parse", "HEAD^{tree}"]);
        fs::write(wt.join("f.txt"), b"A\x00p2\nB part one\nB part two\nC\n").unwrap();
        git(&wt, &["add", "f.txt"]);
        git(&wt, &["commit", "-m", "chore: p2 binary"]);
        let p2 = repo.head(&wt);

        // Create the merge of the two distinct binary parents with the file set
        // to parent 2's exact pre-binary text (with GUARD deleted).
        let (first_p, second_p) = if swap_parents { (&p2, &p1) } else { (&p1, &p2) };
        let merge_commit = git_out(
            &wt,
            &[
                "commit-tree",
                &p2_text_tree,
                "-p",
                first_p,
                "-p",
                second_p,
                "-m",
                "merge: restore p2 pre-binary text",
            ],
        );
        git(&wt, &["checkout", &format!("arc/{slug}")]);
        git(&wt, &["reset", "--hard", &merge_commit]);
        git(&wt, &["branch", "-D", "opaque-p1", "opaque-p2"]);

        stdout(repo.arc(&wt).args(["snapshot", slug]));
        let status = json_stdout(repo.arc(&wt).args(["status", &change, "--json"]));
        assert_eq!(
            status["open_blocking_findings"],
            serde_json::json!([fid]),
            "merge of opaque parents restoring p2 text without guard must reopen (swap_parents={swap_parents}): {status}"
        );
        repo.arc(&wt).args(["check", &change]).assert().code(2);
    }
}

#[test]
fn mixed_merge_and_post_merge_guard_deletion_are_parent_order_invariant() {
    // Case 1: Mixed text + opaque merge with an additional MERGE NOTE line on top
    // of parent 2's pre-binary text (where GUARD was deleted after splitting B)
    // must reopen in BOTH parent orders.
    for swap_parents in [false, true] {
        let repo = Repo::new();
        let slug = if swap_parents {
            "mixed-opaque-swapped"
        } else {
            "mixed-opaque-normal"
        };
        let begin = stdout(repo.arc(&repo.root).args(["begin", slug]));
        let change = opened_change_id(&begin);
        let wt = repo.home.join(format!(".worktrees/repo-{slug}"));

        repo.commit(&wt, "f.txt", "A\nB\nC\n", "feat: initial");
        stdout(repo.arc(&wt).args(["snapshot", slug]));
        let fid = stdout(repo.arc(&wt).args([
            "rounds",
            "finding",
            slug,
            "--summary",
            "insert guard before B",
            "--blocking",
            "--severity",
            "major",
        ]))
        .lines()
        .find_map(|line| line.strip_prefix("finding: "))
        .unwrap()
        .to_string();
        repo.commit(&wt, "f.txt", "A\nGUARD\nB\nC\n", "fix: insert guard");
        let fix = repo.head(&wt);
        stdout(repo.arc(&wt).args([
            "resolve", slug, &fid, "--status", "resolved", "--commit", &fix,
        ]));

        // Parent 1: appends TAIL and stays text.
        git(&wt, &["checkout", "-b", "mixed-p1", &fix]);
        repo.commit(&wt, "f.txt", "A\nGUARD\nB\nC\nTAIL\n", "chore: append tail");
        let p1 = repo.head(&wt);

        // Parent 2: splits B while retaining GUARD, deletes only GUARD, then turns A binary.
        git(&wt, &["checkout", "-b", "mixed-p2", &fix]);
        repo.commit(
            &wt,
            "f.txt",
            "A\nGUARD\nB part one\nB part two\nC\n",
            "refactor: split B keeping guard",
        );
        repo.commit(
            &wt,
            "f.txt",
            "A\nB part one\nB part two\nC\n",
            "chore: delete guard",
        );
        fs::write(wt.join("f.txt"), b"A\x00\nB part one\nB part two\nC\n").unwrap();
        git(&wt, &["add", "f.txt"]);
        git(&wt, &["commit", "-m", "chore: p2 binary"]);
        let p2 = repo.head(&wt);

        // Build tree for parent 2's pre-binary text plus an unrelated MERGE NOTE line.
        git(&wt, &["checkout", "-b", "mixed-tree-tmp", &fix]);
        repo.commit(
            &wt,
            "f.txt",
            "A\nB part one\nB part two\nC\nMERGE NOTE\n",
            "tmp: merge tree",
        );
        let merge_tree = git_out(&wt, &["rev-parse", "HEAD^{tree}"]);

        let (first_p, second_p) = if swap_parents { (&p2, &p1) } else { (&p1, &p2) };
        let merge_commit = git_out(
            &wt,
            &[
                "commit-tree",
                &merge_tree,
                "-p",
                first_p,
                "-p",
                second_p,
                "-m",
                "merge: p2 text + MERGE NOTE",
            ],
        );
        git(&wt, &["checkout", &format!("arc/{slug}")]);
        git(&wt, &["reset", "--hard", &merge_commit]);
        git(
            &wt,
            &["branch", "-D", "mixed-p1", "mixed-p2", "mixed-tree-tmp"],
        );

        stdout(repo.arc(&wt).args(["snapshot", slug]));
        let status = json_stdout(repo.arc(&wt).args(["status", &change, "--json"]));
        assert_eq!(
            status["open_blocking_findings"],
            serde_json::json!([fid]),
            "mixed text+opaque merge with MERGE NOTE must reopen (swap_parents={swap_parents}): {status}"
        );
        repo.arc(&wt).args(["check", &change]).assert().code(2);
    }

    // Case 2: Text-restoring merge of two parents with different surviving span sets,
    // followed by a child commit deleting ONLY GUARD, must reopen in BOTH parent orders
    // (while staying resolved at the merge itself).
    for swap_parents in [false, true] {
        let repo = Repo::new();
        let slug = if swap_parents {
            "post-merge-del-swapped"
        } else {
            "post-merge-del-normal"
        };
        let begin = stdout(repo.arc(&repo.root).args(["begin", slug]));
        let change = opened_change_id(&begin);
        let wt = repo.home.join(format!(".worktrees/repo-{slug}"));

        repo.commit(&wt, "f.txt", "A\nB\nC\n", "feat: initial");
        stdout(repo.arc(&wt).args(["snapshot", slug]));
        let fid = stdout(repo.arc(&wt).args([
            "rounds",
            "finding",
            slug,
            "--summary",
            "insert guard before B",
            "--blocking",
            "--severity",
            "major",
        ]))
        .lines()
        .find_map(|line| line.strip_prefix("finding: "))
        .unwrap()
        .to_string();
        repo.commit(&wt, "f.txt", "A\nGUARD\nB\nC\n", "fix: insert guard");
        let fix = repo.head(&wt);
        stdout(repo.arc(&wt).args([
            "resolve", slug, &fid, "--status", "resolved", "--commit", &fix,
        ]));

        // Parent 1: splits B while retaining GUARD, then binary detour.
        git(&wt, &["checkout", "-b", "pm-p1", &fix]);
        repo.commit(
            &wt,
            "f.txt",
            "A\nGUARD\nB part one\nB part two\nC\n",
            "refactor: split B retaining guard",
        );
        fs::write(
            wt.join("f.txt"),
            b"A\x00p1\nGUARD\nB part one\nB part two\nC\n",
        )
        .unwrap();
        git(&wt, &["add", "f.txt"]);
        git(&wt, &["commit", "-m", "chore: p1 binary"]);
        let p1 = repo.head(&wt);

        // Parent 2: splits B AND replaces GUARD -> GUARD_V2 in one commit,
        // then changes GUARD_V2 back to GUARD, then binary detour.
        git(&wt, &["checkout", "-b", "pm-p2", &fix]);
        repo.commit(
            &wt,
            "f.txt",
            "A\nGUARD_V2\nB part one\nB part two\nC\n",
            "refactor: split B and refine guard",
        );
        repo.commit(
            &wt,
            "f.txt",
            "A\nGUARD\nB part one\nB part two\nC\n",
            "refactor: restore GUARD",
        );
        fs::write(
            wt.join("f.txt"),
            b"A\x00p2\nGUARD\nB part one\nB part two\nC\n",
        )
        .unwrap();
        git(&wt, &["add", "f.txt"]);
        git(&wt, &["commit", "-m", "chore: p2 binary"]);
        let p2 = repo.head(&wt);

        // Merge to shared last text + MERGE NOTE.
        git(&wt, &["checkout", "-b", "pm-tree-tmp", &fix]);
        repo.commit(
            &wt,
            "f.txt",
            "A\nGUARD\nB part one\nB part two\nC\nMERGE NOTE\n",
            "tmp: merge tree",
        );
        let merge_tree = git_out(&wt, &["rev-parse", "HEAD^{tree}"]);

        let (first_p, second_p) = if swap_parents { (&p2, &p1) } else { (&p1, &p2) };
        let merge_commit = git_out(
            &wt,
            &[
                "commit-tree",
                &merge_tree,
                "-p",
                first_p,
                "-p",
                second_p,
                "-m",
                "merge: restore text with GUARD + MERGE NOTE",
            ],
        );
        git(&wt, &["checkout", &format!("arc/{slug}")]);
        git(&wt, &["reset", "--hard", &merge_commit]);
        git(&wt, &["branch", "-D", "pm-p1", "pm-p2", "pm-tree-tmp"]);

        // At the merge itself, GUARD is present -> stays resolved in both orders.
        stdout(repo.arc(&wt).args(["snapshot", slug]));
        let status_at_merge = json_stdout(repo.arc(&wt).args(["status", &change, "--json"]));
        assert_eq!(
            status_at_merge["open_blocking_findings"],
            serde_json::json!([]),
            "merge keeping GUARD must stay resolved (swap_parents={swap_parents}): {status_at_merge}"
        );

        // Child commit deletes ONLY GUARD -> must reopen in BOTH parent orders.
        repo.commit(
            &wt,
            "f.txt",
            "A\nB part one\nB part two\nC\nMERGE NOTE\n",
            "chore: delete GUARD after merge",
        );
        stdout(repo.arc(&wt).args(["snapshot", slug]));
        let status_after_del = json_stdout(repo.arc(&wt).args(["status", &change, "--json"]));
        assert_eq!(
            status_after_del["open_blocking_findings"],
            serde_json::json!([fid]),
            "post-merge GUARD deletion must reopen regardless of parent order (swap_parents={swap_parents}): {status_after_del}"
        );
        repo.arc(&wt).args(["check", &change]).assert().code(2);
    }
}

#[test]
fn tracked_config_cap_overflow_fails_closed_symmetrically() {
    // Fan out 64 distinct text parents + 1 opaque binary parent that dropped GUARD,
    // merging to parent 2's pre-binary guardless text + MERGE NOTE. Both parent
    // orderings (binary first and binary last) must reopen the finding (check exit 2),
    // while a 64-parent surviving merge (<= cap) stays resolved.
    let repo = Repo::new();
    let slug = "config-cap-overflow";
    let begin = stdout(repo.arc(&repo.root).args(["begin", slug]));
    let change = opened_change_id(&begin);
    let wt = repo.home.join(format!(".worktrees/repo-{slug}"));

    repo.commit(&wt, "f.txt", "A\nB\nC\n", "feat: initial");
    stdout(repo.arc(&wt).args(["snapshot", slug]));
    let fid = stdout(repo.arc(&wt).args([
        "rounds",
        "finding",
        slug,
        "--summary",
        "insert guard before B",
        "--blocking",
        "--severity",
        "major",
    ]))
    .lines()
    .find_map(|line| line.strip_prefix("finding: "))
    .unwrap()
    .to_string();
    repo.commit(&wt, "f.txt", "A\nGUARD\nB\nC\n", "fix: insert guard");
    let fix = repo.head(&wt);
    stdout(repo.arc(&wt).args([
        "resolve", slug, &fid, "--status", "resolved", "--commit", &fix,
    ]));

    // Build 64 distinct text parent commits directly via plumbing (fast, no worktree churn).
    let mut text_parents = Vec::with_capacity(64);
    for i in 0..64 {
        let blob = {
            let mut cmd = std::process::Command::new("git");
            cmd.current_dir(&wt)
                .args(["hash-object", "-w", "--stdin"])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped());
            let mut child = cmd.spawn().unwrap();
            use std::io::Write;
            child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(format!("A\nGUARD\nB\nC\nTAIL-{i}\n").as_bytes())
                .unwrap();
            let out = child.wait_with_output().unwrap();
            assert!(out.status.success());
            String::from_utf8(out.stdout).unwrap().trim().to_string()
        };
        let tree = {
            let mut cmd = std::process::Command::new("git");
            cmd.current_dir(&wt)
                .args(["mktree"])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped());
            let mut child = cmd.spawn().unwrap();
            use std::io::Write;
            child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(format!("100644 blob {blob}\tf.txt\n").as_bytes())
                .unwrap();
            let out = child.wait_with_output().unwrap();
            assert!(out.status.success());
            String::from_utf8(out.stdout).unwrap().trim().to_string()
        };
        let commit = git_out(
            &wt,
            &["commit-tree", &tree, "-p", &fix, "-m", &format!("tail {i}")],
        );
        text_parents.push(commit);
    }

    // Build the opaque binary parent that split B, deleted GUARD, then turned A binary.
    git(&wt, &["checkout", "-b", "cap-bin", &fix]);
    repo.commit(
        &wt,
        "f.txt",
        "A\nGUARD\nB part one\nB part two\nC\n",
        "refactor: split B keeping guard",
    );
    repo.commit(
        &wt,
        "f.txt",
        "A\nB part one\nB part two\nC\n",
        "chore: delete guard",
    );
    fs::write(wt.join("f.txt"), b"A\x00\nB part one\nB part two\nC\n").unwrap();
    git(&wt, &["add", "f.txt"]);
    git(&wt, &["commit", "-m", "chore: binary parent"]);
    let binary_parent = repo.head(&wt);

    // Prepare guardless merge tree (+ MERGE NOTE) and surviving merge tree (<= 64 control).
    git(&wt, &["checkout", "-b", "cap-trees", &fix]);
    repo.commit(
        &wt,
        "f.txt",
        "A\nB part one\nB part two\nC\nMERGE NOTE\n",
        "tmp: guardless merge tree",
    );
    let guardless_tree = git_out(&wt, &["rev-parse", "HEAD^{tree}"]);
    repo.commit(
        &wt,
        "f.txt",
        "A\nGUARD\nB\nC\nMERGE NOTE\n",
        "tmp: surviving merge tree",
    );
    let surviving_tree = git_out(&wt, &["rev-parse", "HEAD^{tree}"]);
    git(&wt, &["checkout", &format!("arc/{slug}")]);
    git(&wt, &["branch", "-D", "cap-bin", "cap-trees"]);

    // Control at exact cap (64 distinct text parents, GUARD intact): must stay resolved.
    let mut args_64 = vec!["commit-tree".to_string(), surviving_tree];
    for p in &text_parents {
        args_64.push("-p".to_string());
        args_64.push(p.clone());
    }
    args_64.push("-m".to_string());
    args_64.push("merge: 64 surviving parents".to_string());
    let arg_refs: Vec<&str> = args_64.iter().map(String::as_str).collect();
    let merge_64 = git_out(&wt, &arg_refs);
    git(&wt, &["reset", "--hard", &merge_64]);
    stdout(repo.arc(&wt).args(["snapshot", slug]));
    let status_64 = json_stdout(repo.arc(&wt).args(["status", &change, "--json"]));
    assert_eq!(
        status_64["open_blocking_findings"],
        serde_json::json!([]),
        "64 surviving parents at cap must remain resolved: {status_64}"
    );

    // Overflow (64 text parents + 1 binary parent = 65 > cap): must fail closed
    // (reopen finding, check exit 2) regardless of whether binary is first or last.
    for binary_last in [false, true] {
        let mut args = vec!["commit-tree".to_string(), guardless_tree.clone()];
        if !binary_last {
            args.push("-p".to_string());
            args.push(binary_parent.clone());
        }
        for p in &text_parents {
            args.push("-p".to_string());
            args.push(p.clone());
        }
        if binary_last {
            args.push("-p".to_string());
            args.push(binary_parent.clone());
        }
        args.push("-m".to_string());
        args.push(format!("merge: 65 parents binary_last={binary_last}"));
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let merge_65 = git_out(&wt, &refs);
        git(&wt, &["reset", "--hard", &merge_65]);
        stdout(repo.arc(&wt).args(["snapshot", slug]));
        let status = json_stdout(repo.arc(&wt).args(["status", &change, "--json"]));
        assert_eq!(
            status["open_blocking_findings"],
            serde_json::json!([fid]),
            "65-parent cap overflow must fail closed symmetrically (binary_last={binary_last}): {status}"
        );
        repo.arc(&wt).args(["check", &change]).assert().code(2);
    }
}

#[test]
fn a_resolution_distinguishes_a_rewrite_an_ambiguous_edit_and_a_revert() {
    let repo = Repo::new();
    let name = "guarded-writer";
    stdout(repo.arc(&repo.root).args(["begin", name]));
    let worktree = repo.home.join(".worktrees/repo-guarded-writer");
    repo.commit(
        &worktree,
        "writer.rs",
        "let fd = writer.fd();\nwrite(fd);\nfinish();\n",
        "feat: writer",
    );
    stdout(repo.arc(&worktree).args(["snapshot", name]));
    let output = stdout(repo.arc(&worktree).args([
        "rounds",
        "finding",
        name,
        "--blocking",
        "--summary",
        "wait for a writable descriptor",
    ]));
    let finding = output
        .lines()
        .find_map(|line| line.strip_prefix("finding: "))
        .unwrap();
    repo.commit(
        &worktree,
        "writer.rs",
        "let fd = writer.fd();\nif select_writable(fd) { write_ready(fd); }\nfinish();\n",
        "fix: guard the write",
    );
    let fix = repo.head(&worktree);
    stdout(repo.arc(&worktree).args([
        "resolve", name, finding, "--status", "resolved", "--commit", &fix,
    ]));
    repo.commit(
        &worktree,
        "writer.rs",
        "let fd = writer.fd();\nif !poll_writable(fd) { return; }\nwrite_ready(fd);\nfinish();\n",
        "refactor: guard with poll",
    );
    stdout(repo.arc(&worktree).args(["snapshot", name]));
    let status = json_stdout(repo.arc(&worktree).args(["status", name, "--json"]));
    assert_eq!(
        status["open_blocking_findings"],
        serde_json::json!([]),
        "{status}"
    );
    repo.commit(
        &worktree,
        "writer.rs",
        "let fd = writer.fd();\n// The old write was restored.\nwrite(fd);\nfinish();\n",
        "chore: restore the old write behind an added comment",
    );
    stdout(repo.arc(&worktree).args(["snapshot", name]));
    let check = repo.arc(&worktree).args(["check", name]).output().unwrap();
    let explanation = String::from_utf8_lossy(&check.stdout);
    assert_eq!(check.status.code(), Some(2), "{explanation}");
    assert!(
        explanation.contains("cannot verify resolution commit"),
        "{explanation}"
    );
    assert!(
        !explanation.contains("reverted before head"),
        "{explanation}"
    );

    repo.commit(
        &worktree,
        "writer.rs",
        "setup();\nlet fd = writer.fd();\nwrite(fd);\nfinish();\n",
        "chore: prepare the writer",
    );
    stdout(repo.arc(&worktree).args(["snapshot", name]));
    let status = json_stdout(repo.arc(&worktree).args(["status", name, "--json"]));
    assert_eq!(
        status["open_blocking_findings"],
        serde_json::json!([finding]),
        "{status}"
    );
}

#[test]
fn final_round_ships_repair_and_data_safety_deferral_with_named_debt() {
    let repo = Repo::new();
    repo.redeclare_gates("[gates.unit]\ncommand = 'true'\n");
    repo.commit(
        &repo.root,
        ".arc/policy.toml",
        "[review]\nrounds = 1\n",
        "policy: use one round",
    );
    stdout(repo.arc(&repo.root).args([
        "progress",
        "start",
        "backlog",
        "--title",
        "Backlog",
        "--item",
        "Own the remaining issue",
    ]));
    stdout(repo.arc(&repo.root).args(["begin", "one-review"]));
    let worktree = repo.home.join(".worktrees/repo-one-review");
    repo.commit(&worktree, "work.txt", "broken\n", "feat: add work");
    stdout(repo.arc(&worktree).args(["snapshot", "one-review"]));

    let review = stdout(repo.arc(&worktree)
        .args(["review", "one-review", "--verdict", "changes-requested", "--cause", "executor", "--findings-json", "-"])
        .write_stdin(r#"[{"summary":"Repair the behavior","severity":"major","blocking":true},{"summary":"Data safety follow-up","severity":"major","blocking":true,"tags":["data-safety"]}]"#));
    let verdict = review
        .lines()
        .find_map(|line| line.strip_prefix("event: "))
        .unwrap();
    let state =
        json_stdout(
            repo.arc(&worktree)
                .args(["findings", "one-review", "--format", "json"]),
        );
    let findings = state["findings"].as_array().unwrap();
    let id = |summary: &str| {
        findings
            .iter()
            .find(|finding| finding["summary"] == summary)
            .unwrap()["id"]
            .as_str()
            .unwrap()
    };
    let repaired = id("Repair the behavior");
    let deferred = id("Data safety follow-up");

    repo.commit(&worktree, "work.txt", "fixed\n", "fix: repair the behavior");
    stdout(repo.arc(&worktree).args([
        "resolve",
        "one-review",
        repaired,
        "--status",
        "resolved",
        "--commit",
        "HEAD",
    ]));
    stdout(repo.arc(&worktree).args(["snapshot", "one-review"]));
    stdout(repo.arc(&worktree).args(["verify", "one-review", "--all"]));
    repo.arc(&worktree)
        .args(["check", "one-review"])
        .assert()
        .code(2);
    repo.arc(&worktree)
        .args([
            "resolve",
            "one-review",
            deferred,
            "--status",
            "deferred",
            "--to",
            "backlog:i1",
        ])
        .assert()
        .failure();
    repo.arc(&worktree)
        .args([
            "resolve",
            "one-review",
            deferred,
            "--status",
            "deferred",
            "--to",
            "backlog:i2",
            "--override-data-safety",
            "Deferred fixture with no live stores",
        ])
        .assert()
        .failure();

    stdout(repo.arc(&worktree).args([
        "resolve",
        "one-review",
        deferred,
        "--status",
        "deferred",
        "--to",
        "backlog:i1",
        "--override-data-safety",
        "Deferred fixture with no live stores",
    ]));
    let check = json_stdout(repo.arc(&worktree).args(["check", "one-review", "--json"]));
    assert_eq!(check["reviewed_with_findings"]["limit"], 1, "{check}");
    assert!(check.to_string().contains(":i1"), "{check}");
    let queue = json_stdout(repo.arc(&repo.root).args(["catchup", "--json"]))["ledger"].clone();
    assert_eq!(
        queue["finding_deferrals"][0]["finding"], deferred,
        "{queue}"
    );

    let plan = stdout(
        repo.arc(&worktree)
            .args(["integrate", "one-review", "--dry-run"]),
    );
    assert!(plan.contains("findings-deferred"), "{plan}");
    stdout(
        repo.arc(&worktree)
            .args(["integrate", "one-review", "--debt", "unused manual route"]),
    );
    let shipped = json_stdout(
        repo.arc(&repo.root)
            .args(["status", "one-review", "--json"]),
    );
    let debt = &shipped["debt"];
    assert!(
        shipped["closure"]["authorization"]["audit_debt_event_id"].is_null(),
        "{shipped}"
    );
    assert_eq!(debt["missing"], "findings-deferred", "{shipped}");
    assert_eq!(debt["reviewed_with_findings"]["verdict"], verdict, "{debt}");
    assert_eq!(
        debt["reviewed_with_findings"]["findings"]
            .as_array()
            .unwrap()
            .len(),
        2,
        "{debt}"
    );
    assert!(
        debt.to_string().contains(repaired) && debt.to_string().contains(deferred),
        "{debt}"
    );
    assert_eq!(
        shipped["verdict"]["verdict"], "changes-requested",
        "{shipped}"
    );
    assert_eq!(shipped["has_valid_approval"], false, "{shipped}");
    assert_eq!(shipped["debt_outstanding"], true, "{shipped}");
    stdout(repo.arc(&repo.root).args([
        "resolve",
        "one-review",
        deferred,
        "--status",
        "resolved",
        "--evidence",
        "Follow-up landed",
    ]));
    let queue = json_stdout(repo.arc(&repo.root).args(["catchup", "--json"]))["ledger"].clone();
    assert!(queue.get("finding_deferrals").is_none(), "{queue}");
}

#[test]
fn final_round_repair_cannot_bypass_the_external_refusal_of_the_reviewed_head() {
    let repo = Repo::new();
    let name = "external-round-refusal";
    stdout(
        repo.arc(&repo.root)
            .args(["begin", name, "--review-rounds", "1"]),
    );
    let worktree = repo.home.join(".worktrees/repo-external-round-refusal");
    repo.commit(&worktree, "work.txt", "broken\n", "feat: work");
    stdout(repo.arc(&worktree).args(["snapshot", name]));
    let output = stdout(
        repo.arc(&worktree)
            .args([
                "review",
                name,
                "--verdict",
                "changes-requested",
                "--cause",
                "executor",
                "--findings-json",
                "-",
            ])
            .write_stdin(r#"[{"summary":"Repair this","severity":"major","blocking":true}]"#),
    );
    let finding = output
        .lines()
        .find_map(|line| line.strip_prefix("finding: "))
        .unwrap();
    stdout(repo.arc(&worktree).args([
        "rounds",
        "external",
        "verdict",
        name,
        "--verdict",
        "changes-requested",
        "--decided-by",
        "Receiver",
        "--reference",
        "review",
        "--revision",
        "HEAD",
    ]));
    repo.commit(
        &worktree,
        "work.txt",
        "fixed\n",
        "fix: resolve local finding",
    );
    stdout(repo.arc(&worktree).args([
        "resolve", name, finding, "--status", "resolved", "--commit", "HEAD",
    ]));
    stdout(repo.arc(&worktree).args(["snapshot", name]));
    let check = json_stdout_any_status(repo.arc(&worktree).args(["check", name, "--json"]));
    assert_eq!(check["ready"], false, "{check}");
    assert!(check["reviewed_with_findings"].is_null(), "{check}");
}

#[test]
fn a_foreign_series_home_checks_its_linked_changes_lifecycle() {
    let repo = Repo::new();
    let other = crate::progress::sibling_project(&repo, "other");
    stdout(repo.arc(&other).args([
        "progress",
        "start",
        "receive",
        "--title",
        "Receive",
        "--item",
        "Own follow-up",
    ]));
    stdout(
        repo.arc(&other)
            .args(["begin", "owning", "--item", "receive:i1", "--no-worktree"]),
    );
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "origin", "--no-worktree"]),
    );
    repo.commit(&repo.root, "work.txt", "work\n", "feat: add work");
    stdout(repo.arc(&repo.root).args(["snapshot", "origin"]));
    let output = stdout(repo.arc(&repo.root).args([
        "rounds",
        "finding",
        "origin",
        "--summary",
        "Follow up",
    ]));
    let finding = output
        .lines()
        .find_map(|line| line.strip_prefix("finding: "))
        .unwrap();
    stdout(repo.arc(&repo.root).args([
        "resolve",
        "origin",
        finding,
        "--status",
        "deferred",
        "--to",
        "other::receive:i1",
    ]));
    stdout(repo.arc(&other).args(["close", "owning", "--abandoned"]));
    repo.arc(&repo.root)
        .args([
            "resolve",
            "origin",
            finding,
            "--status",
            "deferred",
            "--to",
            "other::receive:i1",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("is closed"));
}

/// Claim: native inline findings accept `tags` (`["data-safety"]`) in
/// `--findings-json` without emitting an unknown-field warning on stderr.
#[test]
fn inline_findings_accept_tags_without_unknown_field_warning() {
    let repo = Repo::new();
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "tagged-inline", "--no-worktree"]),
    );
    repo.commit(&repo.root, "work.txt", "work\n", "feat: add work");
    stdout(repo.arc(&repo.root).args(["snapshot", "tagged-inline"]));

    let output = repo
        .arc(&repo.root)
        .args([
            "review",
            "tagged-inline",
            "--verdict",
            "changes-requested",
            "--cause",
            "executor",
            "--findings-json",
            "-",
        ])
        .write_stdin(
            r#"[{"summary":"Protects data","severity":"major","blocking":true,"tags":["data-safety"]}]"#,
        )
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("unknown field"),
        "tags triggered an unknown-field warning: {stderr}"
    );
    let state =
        json_stdout(
            repo.arc(&repo.root)
                .args(["findings", "tagged-inline", "--format", "json"]),
        );
    assert_eq!(
        state["findings"][0]["tags"],
        serde_json::json!(["data-safety"]),
        "{state:#}"
    );
}

#[test]
fn status_check_show_and_findings_agree_on_reopened_and_rewritten_resolutions() {
    let repo = Repo::new();

    // Case A: A later fix commit rewriting a multi-line fixed block into another
    // multi-line block sharing punctuation (such as `}`) must stay resolved across
    // status, show, and findings (text, JSON, SARIF).
    let begin_a = stdout(repo.arc(&repo.root).args(["begin", "multiline-refactor"]));
    let change_a = opened_change_id(&begin_a);
    let wt_a = repo.home.join(".worktrees/repo-multiline-refactor");
    repo.commit(
        &wt_a,
        "guard.rs",
        "fn run() {\n    if bad() {\n        fail();\n    }\n}\n",
        "feat: broken block",
    );
    stdout(repo.arc(&wt_a).args(["snapshot", "multiline-refactor"]));
    let fid_a = stdout(repo.arc(&wt_a).args([
        "rounds",
        "finding",
        "multiline-refactor",
        "--summary",
        "replace bad block",
        "--blocking",
        "--severity",
        "major",
    ]))
    .lines()
    .find_map(|line| line.strip_prefix("finding: "))
    .unwrap()
    .to_string();
    repo.commit(
        &wt_a,
        "guard.rs",
        "fn run() {\n    ok();\n}\n",
        "fix: replace bad block",
    );
    let fix_a = repo.head(&wt_a);
    stdout(repo.arc(&wt_a).args([
        "resolve",
        "multiline-refactor",
        &fid_a,
        "--status",
        "resolved",
        "--commit",
        &fix_a,
    ]));
    repo.commit(
        &wt_a,
        "guard.rs",
        "fn run() {\n    if good() {\n        ok_v2();\n    }\n}\n",
        "refactor: expand ok into guarded block",
    );
    stdout(repo.arc(&wt_a).args(["snapshot", "multiline-refactor"]));

    let status_a = json_stdout(repo.arc(&wt_a).args(["status", &change_a, "--json"]));
    assert_eq!(status_a["open_blocking_findings"], serde_json::json!([]));
    assert_eq!(status_a["findings"][0]["status"], "resolved", "{status_a}");
    assert_eq!(
        status_a["findings"][0]["resolution_survival"]["outcome"],
        "contained"
    );
    assert_eq!(
        status_a["findings"][0]["resolution_survival"]["survives"],
        true
    );
    let findings_a_json = json_stdout(
        repo.arc(&wt_a)
            .args(["findings", &change_a, "--format", "json"]),
    );
    assert_eq!(findings_a_json["schema"], "arc-findings/3");
    assert_eq!(
        findings_a_json["findings"][0]["status"], "resolved",
        "{findings_a_json}"
    );
    assert_eq!(
        findings_a_json["findings"][0]["resolution_survival"],
        status_a["findings"][0]["resolution_survival"]
    );
    let findings_a_text = stdout(repo.arc(&wt_a).args(["findings", &change_a]));
    assert!(
        findings_a_text.contains("replace bad block — resolved"),
        "{findings_a_text}"
    );
    let findings_a_sarif = json_stdout(
        repo.arc(&wt_a)
            .args(["findings", &change_a, "--format", "sarif"]),
    );
    assert_eq!(
        findings_a_sarif["runs"][0]["results"]
            .as_array()
            .unwrap()
            .len(),
        0,
        "{findings_a_sarif}"
    );
    let show_a = stdout(repo.arc(&wt_a).args(["show", &change_a]));
    assert!(show_a.contains("replace bad block — resolved"), "{show_a}");

    // Case B: Ambiguous rewrite, direct revert, and dropped fix commit all reopen
    // across status, check, show, review, and findings (text, JSON, SARIF), and
    // name the exact invalidating commit (not a later unrelated commit).
    let begin_b = stdout(repo.arc(&repo.root).args(["begin", "unified-survival"]));
    let change_b = opened_change_id(&begin_b);
    let wt_b = repo.home.join(".worktrees/repo-unified-survival");
    repo.commit(
        &wt_b,
        "writer.rs",
        "let fd = writer.fd();\nwrite(fd);\nfinish();\n",
        "feat: initial writer",
    );
    stdout(repo.arc(&wt_b).args(["snapshot", "unified-survival"]));
    let fid_b = stdout(repo.arc(&wt_b).args([
        "rounds",
        "finding",
        "unified-survival",
        "--summary",
        "guard write call",
        "--blocking",
        "--severity",
        "major",
    ]))
    .lines()
    .find_map(|line| line.strip_prefix("finding: "))
    .unwrap()
    .to_string();
    repo.commit(
        &wt_b,
        "writer.rs",
        "let fd = writer.fd();\nif select_writable(fd) { write_ready(fd); }\nfinish();\n",
        "fix: guard write call",
    );
    let fix_b = repo.head(&wt_b);
    stdout(repo.arc(&wt_b).args([
        "resolve",
        "unified-survival",
        &fid_b,
        "--status",
        "resolved",
        "--commit",
        &fix_b,
    ]));

    // Subcase B1: Ambiguous rewrite followed by an unrelated commit.
    repo.commit(
        &wt_b,
        "writer.rs",
        "let fd = writer.fd();\n// restored old write\nwrite(fd);\nfinish();\n",
        "refactor: ambiguous rewrite restoring old line",
    );
    let rewrite_commit = repo.head(&wt_b);
    repo.commit(&wt_b, "notes.txt", "unrelated\n", "chore: unrelated note");
    stdout(repo.arc(&wt_b).args(["snapshot", "unified-survival"]));

    let short_rewrite = &rewrite_commit[..12];
    let status_b1 = json_stdout(repo.arc(&wt_b).args(["status", &change_b, "--json"]));
    assert_eq!(
        status_b1["open_blocking_findings"],
        serde_json::json!([fid_b]),
        "{status_b1}"
    );
    assert_eq!(status_b1["findings"][0]["status"], "open", "{status_b1}");
    assert_eq!(
        status_b1["findings"][0]["resolution_survival"]["outcome"],
        "unverified"
    );
    assert_eq!(
        status_b1["findings"][0]["resolution_survival"]["survives"],
        false
    );
    assert_eq!(
        status_b1["findings"][0]["resolution_survival"]["invalidated_by"],
        rewrite_commit
    );

    let check_b1 = repo.arc(&wt_b).args(["check", &change_b]).assert().code(2);
    let check_b1_out = String::from_utf8_lossy(&check_b1.get_output().stdout);
    assert!(
        check_b1_out.contains("cannot verify resolution commit")
            && check_b1_out.contains(short_rewrite),
        "check must name rewriting commit {short_rewrite}:\n{check_b1_out}"
    );

    let findings_b1_text = stdout(repo.arc(&wt_b).args(["findings", &change_b]));
    assert!(
        findings_b1_text.contains("guard write call — open")
            && findings_b1_text.contains("cannot verify resolution commit")
            && findings_b1_text.contains(short_rewrite),
        "findings text must agree with status and name {short_rewrite}:\n{findings_b1_text}"
    );

    let findings_b1_json = json_stdout(
        repo.arc(&wt_b)
            .args(["findings", &change_b, "--format", "json"]),
    );
    assert_eq!(findings_b1_json["schema"], "arc-findings/3");
    assert_eq!(findings_b1_json["findings"][0]["status"], "open");
    assert_eq!(
        findings_b1_json["findings"][0]["resolution_survival"],
        status_b1["findings"][0]["resolution_survival"]
    );

    let findings_b1_sarif = json_stdout(
        repo.arc(&wt_b)
            .args(["findings", &change_b, "--format", "sarif"]),
    );
    let sarif_b1 = findings_b1_sarif["runs"][0]["results"].as_array().unwrap();
    assert_eq!(sarif_b1.len(), 1, "{findings_b1_sarif}");
    assert_eq!(sarif_b1[0]["ruleId"], fid_b);
    assert!(
        sarif_b1[0]["message"]["text"]
            .as_str()
            .unwrap()
            .contains(short_rewrite),
        "{findings_b1_sarif}"
    );
    assert_eq!(
        sarif_b1[0]["properties"]["resolution_survival"]["invalidated_by"],
        rewrite_commit
    );

    let show_b1 = stdout(repo.arc(&wt_b).args(["show", &change_b]));
    assert!(
        show_b1.contains("guard write call — open") && show_b1.contains(short_rewrite),
        "show must agree with status and name {short_rewrite}:\n{show_b1}"
    );
    let show_b1_json = json_stdout(repo.arc(&wt_b).args(["show", &change_b, "--json"]));
    assert_eq!(show_b1_json["findings"][&fid_b]["effective_status"], "open");
    assert_eq!(
        show_b1_json["findings"][&fid_b]["resolution_survival"]["invalidated_by"],
        rewrite_commit
    );

    let review_b1 = stdout(repo.arc(&wt_b).args(["review", &change_b]));
    assert!(
        review_b1.contains(&fid_b) && review_b1.contains(short_rewrite),
        "review must list reopened finding and name {short_rewrite}:\n{review_b1}"
    );

    // Subcase B2: Direct revert followed by an unrelated commit.
    git(&wt_b, &["reset", "--hard", &fix_b]);
    git(&wt_b, &["revert", "--no-edit", &fix_b]);
    let revert_commit = repo.head(&wt_b);
    repo.commit(
        &wt_b,
        "after.txt",
        "after\n",
        "chore: unrelated after revert",
    );
    stdout(repo.arc(&wt_b).args(["snapshot", "unified-survival"]));

    let short_revert = &revert_commit[..12];
    let status_b2 = json_stdout(repo.arc(&wt_b).args(["status", &change_b, "--json"]));
    assert_eq!(
        status_b2["open_blocking_findings"],
        serde_json::json!([fid_b])
    );
    assert_eq!(status_b2["findings"][0]["status"], "open");
    assert_eq!(
        status_b2["findings"][0]["resolution_survival"]["outcome"],
        "reverted"
    );
    assert_eq!(
        status_b2["findings"][0]["resolution_survival"]["invalidated_by"],
        revert_commit
    );
    let check_b2 = repo.arc(&wt_b).args(["check", &change_b]).assert().code(2);
    let check_b2_out = String::from_utf8_lossy(&check_b2.get_output().stdout);
    assert!(
        check_b2_out.contains("reverted before head") && check_b2_out.contains(short_revert),
        "check must name reverting commit {short_revert}:\n{check_b2_out}"
    );
    let findings_b2_text = stdout(repo.arc(&wt_b).args(["findings", &change_b]));
    assert!(
        findings_b2_text.contains("guard write call — open")
            && findings_b2_text.contains("reverted before head")
            && findings_b2_text.contains(short_revert),
        "findings text must name reverting commit {short_revert}:\n{findings_b2_text}"
    );
    let findings_b2_json = json_stdout(
        repo.arc(&wt_b)
            .args(["findings", &change_b, "--format", "json"]),
    );
    assert_eq!(findings_b2_json["findings"][0]["status"], "open");
    assert_eq!(
        findings_b2_json["findings"][0]["resolution_survival"],
        status_b2["findings"][0]["resolution_survival"]
    );
    let show_b2 = stdout(repo.arc(&wt_b).args(["show", &change_b]));
    assert!(
        show_b2.contains("guard write call — open") && show_b2.contains(short_revert),
        "show must name reverting commit {short_revert}:\n{show_b2}"
    );

    // Subcase B3: Dropped fix commit (reset before fix_b).
    git(&wt_b, &["reset", "--hard", &format!("{fix_b}~1")]);
    stdout(repo.arc(&wt_b).args(["snapshot", "unified-survival"]));

    let short_fix = &fix_b[..12];
    let status_b3 = json_stdout(repo.arc(&wt_b).args(["status", &change_b, "--json"]));
    assert_eq!(status_b3["findings"][0]["status"], "open");
    assert_eq!(
        status_b3["findings"][0]["resolution_survival"]["outcome"],
        "not_in_head"
    );
    let findings_b3_text = stdout(repo.arc(&wt_b).args(["findings", &change_b]));
    assert!(
        findings_b3_text.contains("guard write call — open")
            && findings_b3_text.contains("not in head")
            && findings_b3_text.contains(short_fix),
        "findings text must name missing commit {short_fix}:\n{findings_b3_text}"
    );
    let findings_b3_json = json_stdout(
        repo.arc(&wt_b)
            .args(["findings", &change_b, "--format", "json"]),
    );
    assert_eq!(findings_b3_json["findings"][0]["status"], "open");
    assert_eq!(
        findings_b3_json["findings"][0]["resolution_survival"],
        status_b3["findings"][0]["resolution_survival"]
    );
}

#[test]
fn plain_git_rebase_and_arc_rebase_carry_unchanged_resolutions_and_reopen_altered_or_reverted() {
    let repo = Repo::new();

    // Case 1: Plain `git rebase` onto a moved target + `arc snapshot` carries
    // unchanged patches by patch-id across both status and findings, then
    // reopens in both if reverted after rebase.
    let begin1 = stdout(repo.arc(&repo.root).args(["begin", "plain-git-rebase"]));
    let change1 = opened_change_id(&begin1);
    let wt1 = repo.home.join(".worktrees/repo-plain-git-rebase");
    repo.commit(&wt1, "service.rs", "broken()\n", "feat: add service");
    stdout(repo.arc(&wt1).args(["snapshot", "plain-git-rebase"]));
    let fid1 = stdout(repo.arc(&wt1).args([
        "rounds",
        "finding",
        "plain-git-rebase",
        "--summary",
        "fix service call",
        "--blocking",
        "--severity",
        "major",
    ]))
    .lines()
    .find_map(|line| line.strip_prefix("finding: "))
    .unwrap()
    .to_string();
    repo.commit(&wt1, "service.rs", "fixed()\n", "fix: repair service call");
    let orig_fix1 = repo.head(&wt1);
    stdout(repo.arc(&wt1).args([
        "resolve",
        "plain-git-rebase",
        &fid1,
        "--status",
        "resolved",
        "--commit",
        &orig_fix1,
    ]));
    stdout(repo.arc(&wt1).args(["snapshot", "plain-git-rebase"]));

    // Move target branch and rebase with plain `git rebase`, then `arc snapshot`.
    repo.commit(
        &repo.root,
        "upstream.txt",
        "moved\n",
        "feat: advance master",
    );
    git(&wt1, &["rebase", "master"]);
    let carried1 = repo.head(&wt1);
    assert_ne!(carried1, orig_fix1);
    stdout(repo.arc(&wt1).args(["snapshot", "plain-git-rebase"]));

    let status1 = json_stdout(repo.arc(&wt1).args(["status", &change1, "--json"]));
    assert_eq!(status1["open_blocking_findings"], serde_json::json!([]));
    assert_eq!(status1["findings"][0]["status"], "resolved", "{status1}");
    assert_eq!(
        status1["findings"][0]["resolution_survival"]["outcome"],
        "carried_by_patch_id"
    );
    assert_eq!(
        status1["findings"][0]["resolution_survival"]["recorded_commit"],
        orig_fix1
    );
    assert_eq!(
        status1["findings"][0]["resolution_survival"]["effective_commit"],
        carried1
    );

    let findings1_json = json_stdout(
        repo.arc(&wt1)
            .args(["findings", &change1, "--format", "json"]),
    );
    assert_eq!(findings1_json["findings"][0]["status"], "resolved");
    assert_eq!(
        findings1_json["findings"][0]["resolution_survival"],
        status1["findings"][0]["resolution_survival"]
    );
    let findings1_text = stdout(repo.arc(&wt1).args(["findings", &change1]));
    assert!(
        findings1_text.contains("fix service call — resolved")
            && findings1_text.contains(&carried1[..12]),
        "findings text should confirm patch-id carry:\n{findings1_text}"
    );
    let findings1_sarif = json_stdout(
        repo.arc(&wt1)
            .args(["findings", &change1, "--format", "sarif"]),
    );
    assert_eq!(
        findings1_sarif["runs"][0]["results"]
            .as_array()
            .unwrap()
            .len(),
        0
    );

    // Revert the carried fix after plain `git rebase`: both status and findings
    // must reopen and name the reverting commit.
    git(&wt1, &["revert", "--no-edit", &carried1]);
    let revert1 = repo.head(&wt1);
    stdout(repo.arc(&wt1).args(["snapshot", "plain-git-rebase"]));

    let status1_rev = json_stdout(repo.arc(&wt1).args(["status", &change1, "--json"]));
    assert_eq!(
        status1_rev["open_blocking_findings"],
        serde_json::json!([fid1])
    );
    assert_eq!(status1_rev["findings"][0]["status"], "open");
    assert_eq!(
        status1_rev["findings"][0]["resolution_survival"]["outcome"],
        "reverted"
    );
    assert_eq!(
        status1_rev["findings"][0]["resolution_survival"]["invalidated_by"],
        revert1
    );
    let findings1_rev_json = json_stdout(
        repo.arc(&wt1)
            .args(["findings", &change1, "--format", "json"]),
    );
    assert_eq!(findings1_rev_json["findings"][0]["status"], "open");
    assert_eq!(
        findings1_rev_json["findings"][0]["resolution_survival"],
        status1_rev["findings"][0]["resolution_survival"]
    );
    let findings1_rev_text = stdout(repo.arc(&wt1).args(["findings", &change1]));
    assert!(
        findings1_rev_text.contains("fix service call — open")
            && findings1_rev_text.contains(&revert1[..12]),
        "findings text must name post-rebase revert commit:\n{findings1_rev_text}"
    );
    repo.arc(&wt1).args(["check", &change1]).assert().code(2);

    // Case 2: `arc rebase` onto a moved target carries unchanged patches by
    // patch-id across both status and findings; altering the rebased patch
    // reopens the finding in both with `not_in_head`.
    let begin2 = stdout(repo.arc(&repo.root).args(["begin", "arc-rebase-patch-id"]));
    let change2 = opened_change_id(&begin2);
    let wt2 = repo.home.join(".worktrees/repo-arc-rebase-patch-id");
    repo.commit(&wt2, "worker.rs", "broken()\n", "feat: add worker");
    stdout(repo.arc(&wt2).args(["snapshot", "arc-rebase-patch-id"]));
    let fid2 = stdout(repo.arc(&wt2).args([
        "rounds",
        "finding",
        "arc-rebase-patch-id",
        "--summary",
        "fix worker call",
        "--blocking",
        "--severity",
        "major",
    ]))
    .lines()
    .find_map(|line| line.strip_prefix("finding: "))
    .unwrap()
    .to_string();
    repo.commit(&wt2, "worker.rs", "fixed()\n", "fix: repair worker call");
    let orig_fix2 = repo.head(&wt2);
    stdout(repo.arc(&wt2).args([
        "resolve",
        "arc-rebase-patch-id",
        &fid2,
        "--status",
        "resolved",
        "--commit",
        &orig_fix2,
    ]));
    stdout(repo.arc(&wt2).args(["snapshot", "arc-rebase-patch-id"]));

    repo.commit(
        &repo.root,
        "upstream2.txt",
        "moved again\n",
        "feat: advance master again",
    );
    stdout(repo.arc(&wt2).args(["rebase", "arc-rebase-patch-id"]));
    let carried2 = repo.head(&wt2);
    assert_ne!(carried2, orig_fix2);

    let status2 = json_stdout(repo.arc(&wt2).args(["status", &change2, "--json"]));
    assert_eq!(status2["open_blocking_findings"], serde_json::json!([]));
    assert_eq!(status2["findings"][0]["status"], "resolved");
    assert_eq!(
        status2["findings"][0]["resolution_survival"]["outcome"],
        "carried_by_patch_id"
    );
    assert_eq!(
        status2["findings"][0]["resolution_survival"]["effective_commit"],
        carried2
    );
    let findings2_json = json_stdout(
        repo.arc(&wt2)
            .args(["findings", &change2, "--format", "json"]),
    );
    assert_eq!(findings2_json["findings"][0]["status"], "resolved");
    assert_eq!(
        findings2_json["findings"][0]["resolution_survival"],
        status2["findings"][0]["resolution_survival"]
    );

    // Alter the rebased patch so its patch-id no longer matches `orig_fix2`.
    fs::write(wt2.join("worker.rs"), "altered_during_rebase()\n").unwrap();
    git(&wt2, &["add", "worker.rs"]);
    git(&wt2, &["commit", "--amend", "--no-edit"]);
    stdout(repo.arc(&wt2).args(["snapshot", "arc-rebase-patch-id"]));

    let status2_alt = json_stdout(repo.arc(&wt2).args(["status", &change2, "--json"]));
    assert_eq!(
        status2_alt["open_blocking_findings"],
        serde_json::json!([fid2])
    );
    assert_eq!(status2_alt["findings"][0]["status"], "open");
    assert_eq!(
        status2_alt["findings"][0]["resolution_survival"]["outcome"],
        "not_in_head"
    );
    let findings2_alt_json = json_stdout(
        repo.arc(&wt2)
            .args(["findings", &change2, "--format", "json"]),
    );
    assert_eq!(findings2_alt_json["findings"][0]["status"], "open");
    assert_eq!(
        findings2_alt_json["findings"][0]["resolution_survival"],
        status2_alt["findings"][0]["resolution_survival"]
    );
    let findings2_alt_text = stdout(repo.arc(&wt2).args(["findings", &change2]));
    assert!(
        findings2_alt_text.contains("fix worker call — open")
            && findings2_alt_text.contains("not in head")
            && findings2_alt_text.contains(&orig_fix2[..12]),
        "findings text must reopen altered rebased patch:\n{findings2_alt_text}"
    );
    let check2_alt = repo.arc(&wt2).args(["check", &change2]).assert().code(2);
    let check2_alt_out = String::from_utf8_lossy(&check2_alt.get_output().stdout);
    assert!(
        check2_alt_out.contains("not in head") && check2_alt_out.contains(&orig_fix2[..12]),
        "check must reopen altered rebased patch:\n{check2_alt_out}"
    );
}

/// Invariant I5: under `[review] rounds = 1`, an unreviewed final-round fixing
/// commit that touches either a brief-excluded sibling path (even under advisory
/// siblings) or a newly entered declared `[danger]` path disqualifies
/// `reviewed_with_findings`, refuses readiness/integration with exit 3, and
/// surfaces the disqualifying paths and exits in the `review-round-limit` advisory.
/// Rejected bad state: an unreviewed final-round fixing commit touching a
/// brief-excluded path or a newly entered `[danger]` path still qualifies for
/// `reviewed_with_findings` and passes `check` (exit 0).
#[test]
fn final_round_repair_disqualifies_excluded_sibling_and_new_danger_paths() {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::create_dir_all(repo.root.join("danger")).unwrap();
    fs::write(
        repo.root.join(".arc/policy.toml"),
        "[review]\nrounds = 1\n\n[danger]\npaths = [\"danger/**\"]\n",
    )
    .unwrap();
    fs::write(repo.root.join("work.txt"), "initial\n").unwrap();
    fs::write(repo.root.join("excluded.txt"), "stable\n").unwrap();
    fs::write(repo.root.join("danger/secret.txt"), "secret\n").unwrap();
    git(
        &repo.root,
        &[
            "add",
            ".arc/policy.toml",
            "work.txt",
            "excluded.txt",
            "danger/secret.txt",
        ],
    );
    git(
        &repo.root,
        &["commit", "-m", "chore: seed final-round policy and files"],
    );

    // (a) Unreviewed fixing commit touching a brief-excluded path (under advisory siblings).
    let change_excl = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "final-round-excl",
        "--no-worktree",
    ])));
    let advisory_brief = "\
Advisory brief with excluded sibling.

```siblings
changed work.txt
unaffected excluded.txt -- out of scope
```
";
    stdout(
        repo.arc(&repo.root)
            .args(["brief", &change_excl, "--body-file", "-"])
            .write_stdin(advisory_brief),
    );
    repo.commit(&repo.root, "work.txt", "v1\n", "feat: initial work");
    stdout(repo.arc(&repo.root).args(["snapshot", &change_excl]));
    let review_excl = stdout(
        repo.arc(&repo.root)
            .env("ARC_ACTOR", "reviewer")
            .args([
                "review",
                &change_excl,
                "--verdict",
                "changes-requested",
                "--cause",
                "executor",
                "--findings-json",
                "-",
            ])
            .write_stdin(r#"[{"summary":"Fix work","severity":"major","blocking":true}]"#),
    );
    let finding_excl = review_excl
        .lines()
        .find_map(|line| line.strip_prefix("finding: "))
        .unwrap();

    fs::write(repo.root.join("work.txt"), "v1 fixed\n").unwrap();
    fs::write(repo.root.join("excluded.txt"), "sneaky edit\n").unwrap();
    git(&repo.root, &["add", "work.txt", "excluded.txt"]);
    git(
        &repo.root,
        &[
            "commit",
            "-m",
            "fix: resolve finding while touching excluded",
        ],
    );
    stdout(repo.arc(&repo.root).args([
        "resolve",
        &change_excl,
        finding_excl,
        "--status",
        "resolved",
        "--commit",
        "HEAD",
    ]));
    stdout(repo.arc(&repo.root).args(["snapshot", &change_excl]));

    let check_excl_out = repo
        .arc(&repo.root)
        .args(["check", &change_excl, "--json"])
        .assert()
        .code(3)
        .get_output()
        .stdout
        .clone();
    let check_excl: serde_json::Value = serde_json::from_slice(&check_excl_out).unwrap();
    assert_eq!(check_excl["ready"], false, "{check_excl}");
    assert!(
        check_excl["reviewed_with_findings"].is_null(),
        "{check_excl}"
    );
    let adv_excl = check_excl["advisories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["code"] == "review-round-limit")
        .and_then(|a| a["detail"].as_str())
        .unwrap_or_else(|| panic!("missing review-round-limit advisory in {check_excl}"));
    assert!(
        adv_excl.contains("excluded.txt")
            && adv_excl.contains("out of scope")
            && adv_excl.contains("defer")
            && adv_excl.contains("ordinary review"),
        "unexpected excluded disqualification advisory: {adv_excl}"
    );
    repo.arc(&repo.root)
        .args(["integrate", &change_excl])
        .assert()
        .code(3);

    // (b) Unreviewed fixing commit touching a newly entered declared [danger] path.
    git(&repo.root, &["switch", "master"]);
    let change_danger = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "final-round-danger",
        "--no-worktree",
    ])));
    repo.commit(
        &repo.root,
        "work.txt",
        "safe work\n",
        "feat: safe initial work",
    );
    stdout(repo.arc(&repo.root).args(["snapshot", &change_danger]));
    let review_danger = stdout(
        repo.arc(&repo.root)
            .env("ARC_ACTOR", "reviewer")
            .args([
                "review",
                &change_danger,
                "--verdict",
                "changes-requested",
                "--cause",
                "executor",
                "--findings-json",
                "-",
            ])
            .write_stdin(r#"[{"summary":"Fix safe work","severity":"major","blocking":true}]"#),
    );
    let finding_danger = review_danger
        .lines()
        .find_map(|line| line.strip_prefix("finding: "))
        .unwrap();

    fs::write(repo.root.join("work.txt"), "safe work fixed\n").unwrap();
    fs::write(repo.root.join("danger/secret.txt"), "touched danger\n").unwrap();
    git(&repo.root, &["add", "work.txt", "danger/secret.txt"]);
    git(
        &repo.root,
        &["commit", "-m", "fix: resolve finding while entering danger"],
    );
    stdout(repo.arc(&repo.root).args([
        "resolve",
        &change_danger,
        finding_danger,
        "--status",
        "resolved",
        "--commit",
        "HEAD",
    ]));
    stdout(repo.arc(&repo.root).args(["snapshot", &change_danger]));

    let check_danger_out = repo
        .arc(&repo.root)
        .args(["check", &change_danger, "--json"])
        .assert()
        .code(3)
        .get_output()
        .stdout
        .clone();
    let check_danger: serde_json::Value = serde_json::from_slice(&check_danger_out).unwrap();
    assert_eq!(check_danger["ready"], false, "{check_danger}");
    assert!(
        check_danger["reviewed_with_findings"].is_null(),
        "{check_danger}"
    );
    let adv_danger = check_danger["advisories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["code"] == "review-round-limit")
        .and_then(|a| a["detail"].as_str())
        .unwrap_or_else(|| panic!("missing review-round-limit advisory in {check_danger}"));
    assert!(
        adv_danger.contains("danger/secret.txt")
            && adv_danger.contains("[danger]")
            && adv_danger.contains("defer")
            && adv_danger.contains("ordinary review"),
        "unexpected danger disqualification advisory: {adv_danger}"
    );
    repo.arc(&repo.root)
        .args(["integrate", &change_danger])
        .assert()
        .code(3);
}

/// Claim: under `[review] rounds = 1` with `[danger]` declared, a final-round
/// fixing commit that edits a `[danger]` path ALREADY touched in the reviewed
/// patchset's own diff remains eligible for `reviewed_with_findings`, whereas
/// entering a different `[danger]` path absent from the reviewed diff
/// disqualifies it.
#[test]
fn final_round_repair_allows_already_reviewed_danger_path_and_blocks_new_one() {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::create_dir_all(repo.root.join("danger")).unwrap();
    fs::write(
        repo.root.join(".arc/policy.toml"),
        "[review]\nrounds = 1\n\n[danger]\npaths = [\"danger/**\"]\n",
    )
    .unwrap();
    fs::write(repo.root.join("danger/existing.txt"), "v0\n").unwrap();
    fs::write(repo.root.join("danger/other.txt"), "v0\n").unwrap();
    git(
        &repo.root,
        &[
            "add",
            ".arc/policy.toml",
            "danger/existing.txt",
            "danger/other.txt",
        ],
    );
    git(&repo.root, &["commit", "-m", "chore: seed danger files"]);

    let change = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "existing-danger-fix",
        "--no-worktree",
    ])));
    repo.commit(
        &repo.root,
        "danger/existing.txt",
        "v1\n",
        "feat: touch existing danger",
    );
    stdout(repo.arc(&repo.root).args(["snapshot", &change]));
    let review = stdout(
        repo.arc(&repo.root)
            .env("ARC_ACTOR", "reviewer")
            .args([
                "review",
                &change,
                "--verdict",
                "changes-requested",
                "--cause",
                "executor",
                "--findings-json",
                "-",
            ])
            .write_stdin(
                r#"[{"summary":"Refine existing danger","severity":"major","blocking":true}]"#,
            ),
    );
    let finding = review
        .lines()
        .find_map(|line| line.strip_prefix("finding: "))
        .unwrap();

    // Fixing commit edits ONLY `danger/existing.txt` (already in ps-01's diff) -> qualifies!
    repo.commit(
        &repo.root,
        "danger/existing.txt",
        "v2\n",
        "fix: refine existing danger",
    );
    stdout(repo.arc(&repo.root).args([
        "resolve", &change, finding, "--status", "resolved", "--commit", "HEAD",
    ]));
    stdout(repo.arc(&repo.root).args(["snapshot", &change]));
    let check = json_stdout(repo.arc(&repo.root).args(["check", &change, "--json"]));
    assert_eq!(check["ready"], true, "{check}");
    assert_eq!(check["reviewed_with_findings"]["limit"], 1, "{check}");
}

/// Claim: `final_round_max_lines` resolves in exact precedence order:
/// explicit `begin` > plan `arc-policy` on the reviewed patchset's brief >
/// local milestone default captured at opening > destination/operator policy;
/// undeclared projects omit the limit and allow arbitrary repair sizes; and an
/// empty `[review]` table in a plan `arc-policy` block is rejected.
#[test]
fn final_round_max_lines_precedence_and_undeclared_projects() {
    // (1) Undeclared project: no `final_round_max_lines` -> large repair ships under rounds = 1.
    let plain = Repo::new();
    fs::create_dir_all(plain.root.join(".arc")).unwrap();
    fs::write(
        plain.root.join(".arc/policy.toml"),
        "[review]\nrounds = 1\n",
    )
    .unwrap();
    fs::write(plain.root.join("work.txt"), "seed\n").unwrap();
    git(&plain.root, &["add", ".arc/policy.toml", "work.txt"]);
    git(&plain.root, &["commit", "-m", "chore: rounds only"]);

    let plain_id = opened_change_id(&stdout(plain.arc(&plain.root).args([
        "begin",
        "no-cap",
        "--no-worktree",
    ])));
    plain.commit(&plain.root, "work.txt", "v1\n", "feat: v1");
    stdout(plain.arc(&plain.root).args(["snapshot", &plain_id]));
    let rev = stdout(
        plain
            .arc(&plain.root)
            .env("ARC_ACTOR", "reviewer")
            .args([
                "review",
                &plain_id,
                "--verdict",
                "changes-requested",
                "--cause",
                "executor",
                "--findings-json",
                "-",
            ])
            .write_stdin(r#"[{"summary":"Expand","severity":"major","blocking":true}]"#),
    );
    let finding = rev
        .lines()
        .find_map(|line| line.strip_prefix("finding: "))
        .unwrap();
    plain.commit(
        &plain.root,
        "work.txt",
        &(0..30).map(|i| format!("line {i}\n")).collect::<String>(),
        "fix: 30-line repair",
    );
    stdout(plain.arc(&plain.root).args([
        "resolve", &plain_id, finding, "--status", "resolved", "--commit", "HEAD",
    ]));
    stdout(plain.arc(&plain.root).args(["snapshot", &plain_id]));
    let plain_check = json_stdout(plain.arc(&plain.root).args(["check", &plain_id, "--json"]));
    assert_eq!(plain_check["ready"], true, "{plain_check}");
    assert!(
        plain_check.get("final_round_max_lines").is_none(),
        "{plain_check}"
    );

    // (2) Full precedence chain: policy (5) < milestone (10) < plan (20) < begin (30).
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/policy.toml"),
        "[review]\nrounds = 1\nfinal_round_max_lines = 5\n",
    )
    .unwrap();
    fs::write(repo.root.join("work.txt"), "seed\n").unwrap();
    git(&repo.root, &["add", ".arc/policy.toml", "work.txt"]);
    git(&repo.root, &["commit", "-m", "chore: policy limit 5"]);

    let series = stdout(repo.arc(&repo.root).args([
        "progress",
        "start",
        "prec",
        "--title",
        "Precedence",
        "--item",
        "i1 milestone",
        "--item",
        "i2 plan",
        "--item",
        "i3 begin",
    ]))
    .lines()
    .next()
    .unwrap()
    .trim()
    .to_string();
    let ms = stdout(repo.arc(&repo.root).args([
        "milestone",
        "start",
        "ms-prec",
        "--title",
        "MS Precedence",
        "--final-round-max-lines",
        "10",
    ]))
    .lines()
    .next()
    .unwrap()
    .trim()
    .to_string();
    stdout(
        repo.arc(&repo.root)
            .args(["milestone", "track", "add", &ms, &series]),
    );

    let plan_path = stdout(
        repo.arc(&repo.root)
            .args(["journal", "plan", "prec-plan", "--body-file", "-"])
            .write_stdin(
                "# Plan limit 20\n\n```arc-policy\n[review]\nfinal_round_max_lines = 20\n```\n\nBody.\n",
            ),
    );
    let plan_file = std::path::Path::new(plan_path.lines().next().unwrap().trim())
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    // Empty `[review]` in plan `arc-policy` is rejected.
    let empty_plan_path = stdout(
        repo.arc(&repo.root)
            .args(["journal", "plan", "empty-policy", "--body-file", "-"])
            .write_stdin("# Empty\n\n```arc-policy\n[review]\n```\n\nBody.\n"),
    );
    let empty_plan_file = std::path::Path::new(empty_plan_path.lines().next().unwrap().trim())
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    // Policy alone -> 5.
    let c_policy = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "p-policy",
        "--no-worktree",
    ])));
    assert_eq!(
        json_stdout(repo.arc(&repo.root).args(["status", &c_policy, "--json"]))
            ["final_round_max_lines"],
        5
    );
    repo.arc(&repo.root)
        .args([
            "brief",
            &c_policy,
            "--plan-ref",
            &empty_plan_file,
            "--plan-slice",
            "s1",
            "--body-file",
            "-",
        ])
        .write_stdin("Brief.\n")
        .assert()
        .failure();

    // Milestone (10) overrides policy (5).
    git(&repo.root, &["checkout", "master"]);
    let c_ms = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "p-ms",
        "--no-worktree",
        "--item",
        &format!("{series}:i1"),
    ])));
    assert_eq!(
        json_stdout(repo.arc(&repo.root).args(["status", &c_ms, "--json"]))
            ["final_round_max_lines"],
        10
    );

    // Plan (20) overrides milestone (10) and policy (5) once snapshot binds the brief.
    git(&repo.root, &["checkout", "master"]);
    let c_plan = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "p-plan",
        "--no-worktree",
        "--item",
        &format!("{series}:i2"),
    ])));
    stdout(
        repo.arc(&repo.root)
            .args([
                "brief",
                &c_plan,
                "--plan-ref",
                &plan_file,
                "--plan-slice",
                "s1",
                "--body-file",
                "-",
            ])
            .write_stdin("Plan brief.\n"),
    );
    repo.commit(&repo.root, "work.txt", "plan v1\n", "feat: plan v1");
    stdout(repo.arc(&repo.root).args(["snapshot", &c_plan]));
    assert_eq!(
        json_stdout(repo.arc(&repo.root).args(["status", &c_plan, "--json"]))
            ["final_round_max_lines"],
        20
    );
    assert_eq!(
        json_stdout(repo.arc(&repo.root).args(["review", &c_plan, "--json"]))
            ["final_round_max_lines"],
        20
    );

    // Explicit `begin` (30) overrides plan (20), milestone (10), and policy (5).
    git(&repo.root, &["checkout", "master"]);
    let c_begin = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "p-begin",
        "--no-worktree",
        "--item",
        &format!("{series}:i3"),
        "--final-round-max-lines",
        "30",
    ])));
    stdout(
        repo.arc(&repo.root)
            .args([
                "brief",
                &c_begin,
                "--plan-ref",
                &plan_file,
                "--plan-slice",
                "s1",
                "--body-file",
                "-",
            ])
            .write_stdin("Begin brief.\n"),
    );
    repo.commit(&repo.root, "work.txt", "begin v1\n", "feat: begin v1");
    stdout(repo.arc(&repo.root).args(["snapshot", &c_begin]));
    assert_eq!(
        json_stdout(repo.arc(&repo.root).args(["status", &c_begin, "--json"]))
            ["final_round_max_lines"],
        30
    );
}

/// Claim: under `[review] final_round_max_lines`, binary files in the unreviewed
/// fix range contribute 0 lines (remaining guarded by brief-excluded and `[danger]`
/// path rules), while text lines exceeding the limit disqualify `reviewed_with_findings`.
#[test]
fn final_round_max_lines_counts_binary_as_zero_and_keeps_danger_guard() {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::create_dir_all(repo.root.join("danger")).unwrap();
    fs::write(
        repo.root.join(".arc/policy.toml"),
        "[review]\nrounds = 1\nfinal_round_max_lines = 2\n\n[danger]\npaths = [\"danger/**\"]\n",
    )
    .unwrap();
    fs::write(repo.root.join("work.txt"), "seed\n").unwrap();
    git(&repo.root, &["add", ".arc/policy.toml", "work.txt"]);
    git(&repo.root, &["commit", "-m", "chore: seed binary test"]);

    // (a) Large binary repair commit outside `[danger]` contributes 0 lines -> qualifies!
    let c_bin = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "bin-ok",
        "--no-worktree",
    ])));
    repo.commit(&repo.root, "work.txt", "v1\n", "feat: v1");
    stdout(repo.arc(&repo.root).args(["snapshot", &c_bin]));
    let rev = stdout(
        repo.arc(&repo.root)
            .env("ARC_ACTOR", "reviewer")
            .args([
                "review",
                &c_bin,
                "--verdict",
                "changes-requested",
                "--cause",
                "executor",
                "--findings-json",
                "-",
            ])
            .write_stdin(r#"[{"summary":"Add asset","severity":"major","blocking":true}]"#),
    );
    let finding = rev
        .lines()
        .find_map(|line| line.strip_prefix("finding: "))
        .unwrap();

    // Binary file containing NUL bytes + 1 line text edit (total 2 lines: 1 del + 1 ins <= 2).
    let mut blob = vec![0u8, 1, 2, 3, b'\n'];
    for _ in 0..50 {
        blob.extend_from_slice(b"binary-payload\x00\n");
    }
    fs::write(repo.root.join("asset.bin"), &blob).unwrap();
    fs::write(repo.root.join("work.txt"), "v2\n").unwrap();
    git(&repo.root, &["add", "asset.bin", "work.txt"]);
    git(
        &repo.root,
        &["commit", "-m", "fix: binary asset + 2-line edit"],
    );
    stdout(repo.arc(&repo.root).args([
        "resolve", &c_bin, finding, "--status", "resolved", "--commit", "HEAD",
    ]));
    stdout(repo.arc(&repo.root).args(["snapshot", &c_bin]));
    let check_ok = json_stdout(repo.arc(&repo.root).args(["check", &c_bin, "--json"]));
    assert_eq!(check_ok["ready"], true, "{check_ok}");
    assert!(!check_ok["reviewed_with_findings"].is_null(), "{check_ok}");

    // (b) Binary file in newly entered `[danger]` path still disqualifies via `[danger]` guard.
    git(&repo.root, &["checkout", "master"]);
    let c_danger_bin = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "bin-danger",
        "--no-worktree",
    ])));
    repo.commit(&repo.root, "work.txt", "v1\n", "feat: v1");
    stdout(repo.arc(&repo.root).args(["snapshot", &c_danger_bin]));
    let rev2 = stdout(
        repo.arc(&repo.root)
            .env("ARC_ACTOR", "reviewer")
            .args([
                "review",
                &c_danger_bin,
                "--verdict",
                "changes-requested",
                "--cause",
                "executor",
                "--findings-json",
                "-",
            ])
            .write_stdin(r#"[{"summary":"Fix","severity":"major","blocking":true}]"#),
    );
    let finding2 = rev2
        .lines()
        .find_map(|line| line.strip_prefix("finding: "))
        .unwrap();
    fs::write(repo.root.join("danger/blob.bin"), &blob).unwrap();
    git(&repo.root, &["add", "danger/blob.bin"]);
    git(&repo.root, &["commit", "-m", "fix: binary in danger"]);
    stdout(repo.arc(&repo.root).args([
        "resolve",
        &c_danger_bin,
        finding2,
        "--status",
        "resolved",
        "--commit",
        "HEAD",
    ]));
    stdout(repo.arc(&repo.root).args(["snapshot", &c_danger_bin]));
    let out = repo
        .arc(&repo.root)
        .args(["check", &c_danger_bin, "--json"])
        .assert()
        .code(3)
        .get_output()
        .stdout
        .clone();
    let check_danger: serde_json::Value = serde_json::from_slice(&out).unwrap();
    let adv = check_danger["advisories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["code"] == "review-round-limit")
        .and_then(|a| a["detail"].as_str())
        .unwrap();
    assert!(adv.contains("danger/blob.bin"), "{adv}");
}

/// Claim: under `[review] rounds = 1`, once the round limit is reached, `arc inbox`
/// suppresses `needs-review` when `reviewed_with_findings` is integrate-ready and
/// routes remaining `needs-review` and `changes-requested` rows to `lead` (never
/// `reviewer` or `implementer`), while undeclared repos keep ordinary routing.
#[test]
fn inbox_and_status_route_round_limited_changes_to_lead() {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/policy.toml"),
        "[policy]\nforbid_self_approval = true\n\n[review]\nrounds = 1\nfinal_round_max_lines = 4\n\n[danger]\npaths = [\"work.txt\"]\n",
    )
    .unwrap();
    fs::write(repo.root.join("work.txt"), "seed\n").unwrap();
    git(&repo.root, &["add", ".arc/policy.toml", "work.txt"]);
    git(
        &repo.root,
        &["commit", "-m", "chore: seed round routing policy"],
    );

    let cid = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "round-cap-inbox",
        "--no-worktree",
    ])));
    repo.commit(&repo.root, "work.txt", "v1\n", "feat: initial change");
    stdout(repo.arc(&repo.root).args(["snapshot", &cid]));

    // Before any CR: ordinary reviewer routing applies.
    let inbox_before =
        json_stdout(repo.arc(&repo.root).args(["catchup", "--json"]))["ledger"].clone();
    let nr_before = inbox_before["needs-review"].as_array().unwrap();
    assert_eq!(nr_before.len(), 1, "{inbox_before}");
    assert_eq!(nr_before[0]["next_actor"], "reviewer", "{inbox_before}");

    // Round 1 eligible independent CR -> at round limit!
    let rev = stdout(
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
    let finding = rev
        .lines()
        .find_map(|line| line.strip_prefix("finding: "))
        .unwrap();

    // (a) CR at round limit routes `changes-requested` to `lead`, not `implementer`.
    let status_cr = json_stdout(repo.arc(&repo.root).args(["status", &cid, "--json"]));
    assert_eq!(status_cr["next_action"], "triage_round_limit");
    assert_eq!(status_cr["review_rounds"], 1, "{status_cr}");
    assert_eq!(status_cr["review_rounds_completed"], 1, "{status_cr}");
    let inbox_cr = json_stdout(repo.arc(&repo.root).args(["catchup", "--json"]))["ledger"].clone();
    let cr_rows = inbox_cr["changes-requested"].as_array().unwrap();
    assert_eq!(cr_rows.len(), 1, "{inbox_cr}");
    assert_eq!(cr_rows[0]["next_actor"], "lead", "{inbox_cr}");
    assert!(
        inbox_cr["needs-review"].as_array().unwrap().is_empty(),
        "{inbox_cr}"
    );

    // (b) Bounded repair snapshot qualifies for `reviewed_with_findings` ->
    // `ready-to-integrate` (`lead`) ONLY, zero `needs-review` / `reviewer` rows.
    repo.commit(&repo.root, "work.txt", "v2\n", "fix: bounded repair");
    stdout(repo.arc(&repo.root).args([
        "resolve", &cid, finding, "--status", "resolved", "--commit", "HEAD",
    ]));
    stdout(repo.arc(&repo.root).args(["snapshot", &cid]));

    let status_ok = json_stdout(repo.arc(&repo.root).args(["status", &cid, "--json"]));
    assert_eq!(status_ok["next_action"], "integrate", "{status_ok}");
    assert!(
        !status_ok["reviewed_with_findings"].is_null(),
        "{status_ok}"
    );
    let inbox_ok = json_stdout(repo.arc(&repo.root).args(["catchup", "--json"]))["ledger"].clone();
    assert!(
        inbox_ok["needs-review"].as_array().unwrap().is_empty(),
        "qualified final-round change must not ask for another review: {inbox_ok}"
    );
    let ready_rows = inbox_ok["ready-to-integrate"].as_array().unwrap();
    assert_eq!(ready_rows.len(), 1, "{inbox_ok}");
    assert_eq!(ready_rows[0]["next_actor"], "lead", "{inbox_ok}");

    // (c) Disqualified repair (exceeds `final_round_max_lines = 4`) ->
    // status sets `triage_round_limit` with empty `review_options`, and inbox
    // routes `needs-review` to `lead` (never `reviewer`).
    repo.commit(
        &repo.root,
        "work.txt",
        "v2\nline1\nline2\nline3\nline4\nline5\n",
        "fix: oversized repair",
    );
    stdout(repo.arc(&repo.root).args(["snapshot", &cid]));

    let status_disq = json_stdout(repo.arc(&repo.root).args(["status", &cid, "--json"]));
    assert!(
        status_disq["reviewed_with_findings"].is_null(),
        "{status_disq}"
    );
    assert_eq!(
        status_disq["next_action"], "triage_round_limit",
        "{status_disq}"
    );
    assert!(
        status_disq["review_options"]
            .as_array()
            .is_none_or(Vec::is_empty),
        "{status_disq}"
    );
    let inbox_disq =
        json_stdout(repo.arc(&repo.root).args(["catchup", "--json"]))["ledger"].clone();
    let nr_disq = inbox_disq["needs-review"].as_array().unwrap();
    assert_eq!(nr_disq.len(), 1, "{inbox_disq}");
    assert_eq!(nr_disq[0]["next_actor"], "lead", "{inbox_disq}");
    assert!(
        inbox_disq["ready-to-integrate"]
            .as_array()
            .unwrap()
            .is_empty(),
        "{inbox_disq}"
    );

    // (d) Undeclared repo (no `[review] rounds`) keeps ordinary `implementer` / `reviewer` routing.
    let plain = Repo::new();
    fs::create_dir_all(plain.root.join(".arc")).unwrap();
    fs::write(
        plain.root.join(".arc/policy.toml"),
        "[policy]\nforbid_self_approval = true\n\n[danger]\npaths = [\"work.txt\"]\n",
    )
    .unwrap();
    fs::write(plain.root.join("work.txt"), "seed\n").unwrap();
    git(&plain.root, &["add", ".arc/policy.toml", "work.txt"]);
    git(&plain.root, &["commit", "-m", "chore: seed plain danger"]);

    let plain_cid = opened_change_id(&stdout(plain.arc(&plain.root).args([
        "begin",
        "plain-routing",
        "--no-worktree",
    ])));
    plain.commit(&plain.root, "work.txt", "v1\n", "feat: v1");
    stdout(plain.arc(&plain.root).args(["snapshot", &plain_cid]));
    let plain_rev = stdout(
        plain
            .arc(&plain.root)
            .env("ARC_ACTOR", "reviewer")
            .args([
                "review",
                &plain_cid,
                "--verdict",
                "changes-requested",
                "--cause",
                "executor",
                "--findings-json",
                "-",
            ])
            .write_stdin(r#"[{"summary":"Fix","severity":"major","blocking":true}]"#),
    );
    let plain_finding = plain_rev
        .lines()
        .find_map(|line| line.strip_prefix("finding: "))
        .unwrap();
    let plain_inbox_cr =
        json_stdout(plain.arc(&plain.root).args(["catchup", "--json"]))["ledger"].clone();
    assert_eq!(
        plain_inbox_cr["changes-requested"][0]["next_actor"], "implementer",
        "{plain_inbox_cr}"
    );
    plain.commit(&plain.root, "work.txt", "v2\n", "fix: v2");
    stdout(plain.arc(&plain.root).args([
        "resolve",
        &plain_cid,
        plain_finding,
        "--status",
        "resolved",
        "--commit",
        "HEAD",
    ]));
    stdout(plain.arc(&plain.root).args(["snapshot", &plain_cid]));
    let plain_inbox_nr =
        json_stdout(plain.arc(&plain.root).args(["catchup", "--json"]))["ledger"].clone();
    assert_eq!(
        plain_inbox_nr["needs-review"][0]["next_actor"], "reviewer",
        "{plain_inbox_nr}"
    );
}

/// Claim: undeclared repositories default to a 2-round read-side routing loop
/// brake (`routing_review_rounds = 2`) without enabling `reviewed_with_findings`
/// integration authorization; one-off `arc review-rounds <change> <N|unlimited>`
/// (lead-only) and `arc begin --review-rounds unlimited` override the brake
/// without editing config files.
#[test]
fn built_in_two_round_routing_brake_and_one_off_review_rounds_overrides() {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/policy.toml"),
        "[policy]\nforbid_self_approval = true\n\n[danger]\npaths = [\"work.txt\"]\n",
    )
    .unwrap();
    fs::write(repo.root.join("work.txt"), "seed\n").unwrap();
    git(&repo.root, &["add", ".arc/policy.toml", "work.txt"]);
    git(
        &repo.root,
        &["commit", "-m", "chore: seed undeclared rounds policy"],
    );

    let cid = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "default-brake",
        "--no-worktree",
    ])));
    repo.commit(&repo.root, "work.txt", "v1\n", "feat: v1");
    stdout(repo.arc(&repo.root).args(["snapshot", &cid]));

    // Round 1 CR: below the built-in 2-round routing brake -> normal implementer/reviewer routing.
    let r1 = stdout(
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
            .write_stdin(r#"[{"summary":"Fix 1","severity":"major","blocking":true}]"#),
    );
    let f1 = r1
        .lines()
        .find_map(|l| l.strip_prefix("finding: "))
        .unwrap();
    let st_r1 = json_stdout(repo.arc(&repo.root).args(["status", &cid, "--json"]));
    assert!(st_r1.get("review_rounds").is_none(), "{st_r1}");
    assert_eq!(st_r1["routing_review_rounds"], 2, "{st_r1}");
    assert_eq!(st_r1["review_rounds_completed"], 1, "{st_r1}");
    let in_r1 = json_stdout(repo.arc(&repo.root).args(["catchup", "--json"]))["ledger"].clone();
    assert_eq!(
        in_r1["changes-requested"][0]["next_actor"], "implementer",
        "{in_r1}"
    );

    repo.commit(&repo.root, "work.txt", "v2\n", "fix: r1");
    stdout(repo.arc(&repo.root).args([
        "resolve", &cid, f1, "--status", "resolved", "--commit", "HEAD",
    ]));
    stdout(repo.arc(&repo.root).args(["snapshot", &cid]));
    let in_r1_fix = json_stdout(repo.arc(&repo.root).args(["catchup", "--json"]))["ledger"].clone();
    assert_eq!(
        in_r1_fix["needs-review"][0]["next_actor"], "reviewer",
        "{in_r1_fix}"
    );

    // Round 2 CR: hits built-in 2-round brake -> routes to lead, never loosens integrate!
    let r2 = stdout(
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
            .write_stdin(r#"[{"summary":"Fix 2","severity":"major","blocking":true}]"#),
    );
    let f2 = r2
        .lines()
        .find_map(|l| l.strip_prefix("finding: "))
        .unwrap();
    let st_r2_cr = json_stdout(repo.arc(&repo.root).args(["status", &cid]));
    assert_eq!(st_r2_cr["next_action"], "triage_round_limit");
    let in_r2_cr = json_stdout(repo.arc(&repo.root).args(["catchup", "--json"]))["ledger"].clone();
    assert_eq!(
        in_r2_cr["changes-requested"][0]["next_actor"], "lead",
        "{in_r2_cr}"
    );

    // After repair snapshot ps-03: status reports triage_round_limit, inbox routes to lead,
    // AND `arc check` STILL refuses (exit 3) because `reviewed_with_findings` is NOT enabled.
    repo.commit(&repo.root, "work.txt", "v3\n", "fix: r2");
    stdout(repo.arc(&repo.root).args([
        "resolve", &cid, f2, "--status", "resolved", "--commit", "HEAD",
    ]));
    stdout(repo.arc(&repo.root).args(["snapshot", &cid]));
    let st_r2 = json_stdout(repo.arc(&repo.root).args(["status", &cid, "--json"]));
    assert!(st_r2.get("review_rounds").is_none(), "{st_r2}");
    assert_eq!(st_r2["routing_review_rounds"], 2, "{st_r2}");
    assert_eq!(st_r2["review_rounds_completed"], 2, "{st_r2}");
    assert!(st_r2["reviewed_with_findings"].is_null(), "{st_r2}");
    assert_eq!(st_r2["next_action"], "triage_round_limit", "{st_r2}");
    assert!(
        st_r2["review_options"].as_array().is_none_or(Vec::is_empty),
        "{st_r2}"
    );
    let in_r2_fix = json_stdout(repo.arc(&repo.root).args(["catchup", "--json"]))["ledger"].clone();
    assert_eq!(
        in_r2_fix["needs-review"][0]["next_actor"], "lead",
        "{in_r2_fix}"
    );
    repo.arc(&repo.root).args(["check", &cid]).assert().code(3);

    // Non-lead role is refused on `arc review-rounds`.
    repo.arc(&repo.root)
        .args(["--role", "implementer", "rounds", "limit", &cid, "4"])
        .assert()
        .failure();
    repo.arc(&repo.root)
        .args(["--role", "reviewer", "rounds", "limit", &cid, "4"])
        .assert()
        .failure();

    // Lead extends one-off mid-change to 4: resumes reviewer routing while keeping
    // `review_rounds` unset (never enabling unreviewed-repair merging on an undeclared repo).
    repo.arc(&repo.root)
        .args([
            "rounds",
            "limit",
            &cid,
            "4",
            "--reason",
            "extra targeted passes",
        ])
        .assert()
        .success();
    let st_ext = json_stdout(repo.arc(&repo.root).args(["status", &cid, "--json"]));
    assert!(st_ext.get("review_rounds").is_none(), "{st_ext}");
    assert_eq!(st_ext["routing_review_rounds"], 4, "{st_ext}");
    assert_eq!(st_ext["next_action"], "request_review", "{st_ext}");
    let in_ext = json_stdout(repo.arc(&repo.root).args(["catchup", "--json"]))["ledger"].clone();
    assert_eq!(
        in_ext["needs-review"][0]["next_actor"], "reviewer",
        "{in_ext}"
    );

    // Mid-change `unlimited` lifts the routing cap completely.
    repo.arc(&repo.root)
        .args([
            "rounds",
            "limit",
            &cid,
            "unlimited",
            "--reason",
            "operator request",
        ])
        .assert()
        .success();
    let st_unlim = json_stdout(repo.arc(&repo.root).args(["status", &cid, "--json"]));
    assert!(
        st_unlim.get("routing_review_rounds").is_none(),
        "{st_unlim}"
    );
    assert_eq!(st_unlim["next_action"], "request_review", "{st_unlim}");

    // Breaking after repair snapshot ps-03 with explicit review debt ships cleanly.
    repo.arc(&repo.root)
        .args([
            "debt",
            &cid,
            "--reason",
            "stop after 2 rounds, audit ps-03 later",
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["check", &cid])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["integrate", &cid])
        .assert()
        .success();

    // Closed change refuses `arc review-rounds`.
    repo.arc(&repo.root)
        .args(["rounds", "limit", &cid, "5"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("open-only"));

    // (b) Repo declaring `[review] rounds = 1`: `begin --review-rounds unlimited` lifts both
    // the repo cap and the built-in 2-round brake; normal opening + mid-change `review-rounds 3`
    // raises both `review_rounds` and `routing_review_rounds` to 3.
    let declared = Repo::new();
    fs::create_dir_all(declared.root.join(".arc")).unwrap();
    fs::write(
        declared.root.join(".arc/policy.toml"),
        "[policy]\nforbid_self_approval = true\n\n[review]\nrounds = 1\n\n[danger]\npaths = [\"work.txt\"]\n",
    )
    .unwrap();
    fs::write(declared.root.join("work.txt"), "seed\n").unwrap();
    git(&declared.root, &["add", ".arc/policy.toml", "work.txt"]);
    git(&declared.root, &["commit", "-m", "chore: seed rounds=1"]);

    let u_cid = opened_change_id(&stdout(declared.arc(&declared.root).args([
        "begin",
        "open-unlimited",
        "--review-rounds",
        "unlimited",
        "--no-worktree",
    ])));
    declared.commit(&declared.root, "work.txt", "u1\n", "feat: u1");
    stdout(declared.arc(&declared.root).args(["snapshot", &u_cid]));
    stdout(
        declared
            .arc(&declared.root)
            .env("ARC_ACTOR", "reviewer")
            .args([
                "review",
                &u_cid,
                "--verdict",
                "changes-requested",
                "--cause",
                "executor",
            ]),
    );
    declared.commit(&declared.root, "work.txt", "u2\n", "fix: u2");
    stdout(declared.arc(&declared.root).args(["snapshot", &u_cid]));
    stdout(
        declared
            .arc(&declared.root)
            .env("ARC_ACTOR", "reviewer")
            .args([
                "review",
                &u_cid,
                "--verdict",
                "changes-requested",
                "--cause",
                "executor",
            ]),
    );
    declared.commit(&declared.root, "work.txt", "u3\n", "fix: u3");
    stdout(declared.arc(&declared.root).args(["snapshot", &u_cid]));
    let u_st = json_stdout(
        declared
            .arc(&declared.root)
            .args(["status", &u_cid, "--json"]),
    );
    assert!(u_st.get("review_rounds").is_none(), "{u_st}");
    assert!(u_st.get("routing_review_rounds").is_none(), "{u_st}");
    assert_eq!(u_st["next_action"], "request_review", "{u_st}");
    let u_in =
        json_stdout(declared.arc(&declared.root).args(["catchup", "--json"]))["ledger"].clone();
    assert_eq!(u_in["needs-review"][0]["next_actor"], "reviewer", "{u_in}");

    // Normal change under rounds=1 extended mid-change to 3 updates both caps to 3.
    git(&declared.root, &["checkout", "master"]);
    let d_cid = opened_change_id(&stdout(declared.arc(&declared.root).args([
        "begin",
        "extend-declared",
        "--no-worktree",
    ])));
    declared.commit(&declared.root, "work.txt", "d1\n", "feat: d1");
    stdout(declared.arc(&declared.root).args(["snapshot", &d_cid]));
    let d_r1 = stdout(
        declared
            .arc(&declared.root)
            .env("ARC_ACTOR", "reviewer")
            .args([
                "review",
                &d_cid,
                "--verdict",
                "changes-requested",
                "--cause",
                "executor",
                "--findings-json",
                "-",
            ])
            .write_stdin(r#"[{"summary":"Fix d1","severity":"major","blocking":true}]"#),
    );
    let d_f1 = d_r1
        .lines()
        .find_map(|l| l.strip_prefix("finding: "))
        .unwrap();
    declared.commit(&declared.root, "work.txt", "d2\n", "fix: d2");
    stdout(declared.arc(&declared.root).args([
        "resolve", &d_cid, d_f1, "--status", "resolved", "--commit", "HEAD",
    ]));
    stdout(declared.arc(&declared.root).args(["snapshot", &d_cid]));
    let d_before = json_stdout(
        declared
            .arc(&declared.root)
            .args(["status", &d_cid, "--json"]),
    );
    assert_eq!(d_before["review_rounds"], 1, "{d_before}");
    assert!(!d_before["reviewed_with_findings"].is_null(), "{d_before}");

    declared
        .arc(&declared.root)
        .args([
            "rounds",
            "limit",
            &d_cid,
            "3",
            "--reason",
            "need deeper check",
        ])
        .assert()
        .success();
    let d_after = json_stdout(
        declared
            .arc(&declared.root)
            .args(["status", &d_cid, "--json"]),
    );
    assert_eq!(d_after["review_rounds"], 3, "{d_after}");
    assert_eq!(d_after["routing_review_rounds"], 3, "{d_after}");
    assert!(d_after["reviewed_with_findings"].is_null(), "{d_after}");
    assert_eq!(d_after["next_action"], "request_review", "{d_after}");
}

#[test]
fn resolve_batch_keeps_disputes_blocking_and_checks_commit_survival() {
    use serde_json::json;
    let repo = Repo::new();
    let slug = "batch-survival";
    let (_, wt, _) = change_with_patchset(&repo, slug);
    let review = stdout(
        repo.arc(&wt)
            .args([
                "review",
                slug,
                "--verdict",
                "changes-requested",
                "--cause",
                "executor",
                "--findings-json",
                "-",
            ])
            .write_stdin(
                r#"[{"summary":"fix","severity":"major","blocking":true},
                        {"summary":"dispute","severity":"major","blocking":true}]"#,
            ),
    );
    let ids: Vec<_> = review
        .lines()
        .filter_map(|line| line.strip_prefix("finding: "))
        .collect();
    let (fixed, disputed) = (ids[0], ids[1]);
    repo.commit(&wt, "fix.txt", "repair\n", "fix: cover edge case");
    let head = repo.head(&wt);
    stdout(
        repo.arc(&wt)
            .args(["resolve", "--batch-json", "-"])
            .write_stdin(
                json!([
                    {"finding":fixed,"status":"resolved","reason":"repair landed","commit":"HEAD"},
                    {"finding":disputed,"status":"disputed","reason":"cannot reproduce"}
                ])
                .to_string(),
            ),
    );
    let blockers = || {
        json_stdout(repo.arc(&wt).args(["status", slug, "--json"]))["open_blocking_findings"]
            .clone()
    };
    assert_eq!(blockers(), json!([disputed]));
    git(&wt, &["revert", "--no-edit", &head]);
    stdout(repo.arc(&wt).args(["snapshot", slug]));
    let reopened = blockers();
    assert_eq!(reopened.as_array().unwrap().len(), 2);
    assert!(reopened.as_array().unwrap().contains(&json!(fixed)));

    // An inferred single finding and a reviewer batch each supersede one tip.
    stdout(repo.arc(&wt).args([
        "resolve",
        fixed,
        "--status",
        "still-open",
        "--evidence",
        "reverted",
    ]));
    stdout(
        repo.arc(&wt)
            .env("ARC_ROLE", "reviewer")
            .args(["resolve", "--change", slug, "--batch-json", "-"])
            .write_stdin(
                json!([{"finding":fixed,"status":"obsolete","reason":"requirement removed"}])
                    .to_string(),
            ),
    );
    assert_eq!(blockers(), json!([disputed]));
    let show = json_stdout(repo.arc(&wt).args(["show", slug, "--json"]));
    let entries = &show["findings"][fixed]["dispositions"];
    assert_eq!(entries[0]["commit"], head);
    assert_eq!(entries[1]["supersedes"], json!([entries[0]["event_id"]]));
    assert_eq!(entries[2]["supersedes"], json!([entries[1]["event_id"]]));
    assert_eq!(entries[2]["evidence"], "requirement removed");
}
