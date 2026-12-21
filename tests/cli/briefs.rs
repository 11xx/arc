use super::common::*;

fn begin(repo: &Repo, slug: &str) -> String {
    begin_change(repo, slug, None)
}

fn record(repo: &Repo, slug: &str, body: &str, title: Option<&str>) {
    record_versioned(repo, slug, body, title, false)
}

/// Versions after the first require a recorded cause. Fixtures that only need
/// a second version supply an external one, so the requirement stays exercised
/// rather than bypassed.
fn record_versioned(repo: &Repo, slug: &str, body: &str, title: Option<&str>, revision: bool) {
    let mut command = repo.arc(&repo.root);
    command.args(["brief", slug, "--body-file", "-"]);
    if revision {
        command.args(["--cause-note", "fixture revision"]);
    }
    if let Some(title) = title {
        command.args(["--title", title]);
    }
    command.write_stdin(body).assert().success();
}

fn plan(repo: &Repo, topic: &str) -> String {
    let path = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                topic,
                "--kind",
                "plan",
                "--body-file",
                "-",
            ])
            .write_stdin("# Plan\n"),
    );
    Path::new(path.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

#[test]
fn brief_record_and_read_round_trip() {
    let repo = Repo::new();
    let base_revision = repo.head(&repo.root);
    begin(&repo, "brief-roundtrip");
    let first_plan = plan(&repo, "first-plan");
    let second_plan = plan(&repo, "second-plan");
    let v1 = "# First\n\nKeep this exact.\n";
    let v2 = "# Second\n\nReplace the latest.\n";

    let output = repo
        .arc(&repo.root)
        .args([
            "brief",
            "brief-roundtrip",
            "--body-file",
            "-",
            "--title",
            "Contract",
            "--plan-ref",
            &first_plan,
            "--plan-slice",
            "first-slice",
        ])
        .write_stdin(v1)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let output = String::from_utf8(output).unwrap();
    assert!(output.contains("brief: v1\n"));
    assert!(output.contains("event: "));
    repo.arc(&repo.root)
        .args(["brief", "brief-roundtrip"])
        .assert()
        .success()
        .stdout(
            predicates::str::starts_with(format!(
                "base-revision: {base_revision}\nplan-ref: {first_plan}\nplan-slice: first-slice\n"
            ))
            .and(predicates::str::contains("plan-sha256:"))
            .and(predicates::str::ends_with(v1)),
        );

    repo.arc(&repo.root)
        .args([
            "brief",
            "brief-roundtrip",
            "--body-file",
            "-",
            "--cause-note",
            "fixture revision",
            "--plan-ref",
            &second_plan,
            "--plan-slice",
            "second-slice",
        ])
        .write_stdin(v2)
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["brief", "brief-roundtrip"])
        .assert()
        .success()
        .stdout(predicates::str::starts_with(format!("base-revision: {base_revision}\nplan-ref: {second_plan}\nplan-slice: second-slice\n"))
            .and(predicates::str::contains("plan-sha256:"))
            .and(predicates::str::ends_with(v2)));
    repo.arc(&repo.root)
        .args(["brief", "brief-roundtrip", "--version", "1"])
        .assert()
        .success()
        .stdout(
            predicates::str::starts_with(format!(
                "base-revision: {base_revision}\nplan-ref: {first_plan}\nplan-slice: first-slice\n"
            ))
            .and(predicates::str::contains("plan-sha256:"))
            .and(predicates::str::ends_with(v1)),
        );
    repo.arc(&repo.root)
        .args(["brief", "brief-roundtrip", "--version", "3"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("brief version 3 not found"));

    begin(&repo, "brief-unlinked");
    record(&repo, "brief-unlinked", "ordinary brief\n", None);
    repo.arc(&repo.root)
        .args(["brief", "brief-unlinked"])
        .assert()
        .success()
        .stdout(format!("base-revision: {base_revision}\nordinary brief\n"));
}

#[test]
fn brief_requires_body_flag_semantics() {
    let repo = Repo::new();
    let change_id = begin(&repo, "brief-flags");
    let plan_ref = plan(&repo, "flag-plan");
    for args in [
        vec!["--plan-ref", plan_ref.as_str()],
        vec!["--plan-slice", "only-slice"],
    ] {
        repo.arc(&repo.root)
            .args(["brief", "brief-flags", "--body-file", "-"])
            .args(args)
            .write_stdin("invalid\n")
            .assert()
            .failure()
            .stderr(predicates::str::contains("must be provided together"));
    }
    repo.arc(&repo.root)
        .args([
            "brief",
            "brief-flags",
            "--body-file",
            "-",
            "--plan-ref",
            "20990101T000000Z-missing-plan.md",
            "--plan-slice",
            "missing",
        ])
        .write_stdin("invalid\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains("no such artifact"));
    let note_path = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "not-plan",
                "--kind",
                "note",
                "--body-file",
                "-",
            ])
            .write_stdin("note\n"),
    );
    let note_ref = Path::new(note_path.trim())
        .file_name()
        .unwrap()
        .to_string_lossy();
    repo.arc(&repo.root)
        .args([
            "brief",
            "brief-flags",
            "--body-file",
            "-",
            "--plan-ref",
            &note_ref,
            "--plan-slice",
            "wrong-kind",
        ])
        .write_stdin("invalid\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains("not a plan"));
    repo.arc(&repo.root)
        .args([
            "brief",
            "brief-flags",
            "--body-file",
            "-",
            "--plan-ref",
            "../plan.md",
            "--plan-slice",
            "path-shaped",
        ])
        .write_stdin("invalid\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains("not a path"));
    repo.arc(&repo.root)
        .args(["brief", "brief-flags", "--title", "No body"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("--title requires --body-file"));
    repo.arc(&repo.root)
        .args(["brief", "brief-flags"])
        .assert()
        .code(1)
        .stderr(predicates::str::contains("no brief recorded"));
    let before = event_count(&repo, &change_id);
    repo.arc(&repo.root)
        .args(["brief", "brief-flags", "--body-file", "missing.md"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("cannot read body file"));
    assert_eq!(event_count(&repo, &change_id), before);
}

#[test]
fn brief_write_is_lead_only() {
    let repo = Repo::new();
    let base_revision = repo.head(&repo.root);
    begin(&repo, "brief-roles");
    record(&repo, "brief-roles", "lead contract\n", None);
    for role in ["implementer", "reviewer"] {
        repo.arc(&repo.root)
            .env("ARC_ROLE", role)
            .args(["brief", "brief-roles", "--body-file", "-"])
            .write_stdin("forbidden\n")
            .assert()
            .code(9)
            .stderr(predicates::str::contains("role refusal"));
        repo.arc(&repo.root)
            .env("ARC_ROLE", role)
            .args(["brief", "brief-roles"])
            .assert()
            .success()
            .stdout(format!("base-revision: {base_revision}\nlead contract\n"));
    }
    repo.arc(&repo.root)
        .env("ARC_ROLE", "lead")
        .args([
            "brief",
            "brief-roles",
            "--body-file",
            "-",
            "--cause-note",
            "fixture revision",
        ])
        .write_stdin("lead update\n")
        .assert()
        .success();
}

#[test]
fn brief_cause_is_canonical_validated_and_required_after_v1() {
    let source = Repo::new();
    source.commit(
        &source.root,
        "source.txt",
        "source history\n",
        "test: source history",
    );
    let change_id = begin(&source, "brief-causes");
    record(&source, "brief-causes", "initial contract\n", None);
    let finding = stdout(source.arc(&source.root).args([
        "rounds",
        "finding",
        "brief-causes",
        "--summary",
        "contract premise is false",
    ]));
    let finding_id = finding
        .lines()
        .find_map(|line| line.strip_prefix("finding: "))
        .unwrap();
    let finding_event = finding
        .lines()
        .find_map(|line| line.strip_prefix("event: "))
        .unwrap();
    let before = event_count(&source, &change_id);

    source
        .arc(&source.root)
        .args(["brief", "brief-causes", "--body-file", "-"])
        .write_stdin("uncausally revised\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "brief v2 requires at least one cause",
        ));
    source
        .arc(&source.root)
        .args([
            "brief",
            "brief-causes",
            "--body-file",
            "-",
            "--caused-by",
            &format!("verdict:{}", &finding_event[..12]),
        ])
        .write_stdin("wrong event type\n")
        .assert()
        .failure()
        // A finding event is not a verdict at all, and saying so beats claiming
        // it is a verdict of the wrong kind.
        .stderr(predicates::str::contains("no verdict matches"));
    assert_eq!(event_count(&source, &change_id), before);

    source
        .arc(&source.root)
        .args([
            "brief",
            "brief-causes",
            "--body-file",
            "-",
            "--caused-by",
            &format!("finding:{}", &finding_id[..12]),
        ])
        .write_stdin("corrected contract\n")
        .assert()
        .success();

    let state = json_stdout(
        source
            .arc(&source.root)
            .args(["show", "brief-causes", "--json"]),
    );
    assert_eq!(
        state["briefs"][1]["caused_by"],
        serde_json::json!([{"kind": "finding", "finding_id": finding_id}])
    );

    let bundle = source.home.join("brief-causes.json");
    source
        .arc(&source.root)
        .args([
            "replica",
            "bundle",
            "export",
            "brief-causes",
            "--output",
            bundle.to_str().unwrap(),
        ])
        .assert()
        .success();
    let destination = Repo::new();
    deliver_git_objects(&source, &destination);
    destination
        .arc(&destination.root)
        .args(["replica", "bundle", "import", bundle.to_str().unwrap()])
        .assert()
        .success();
    let imported = json_stdout(
        destination
            .arc(&destination.root)
            .args(["show", &change_id, "--json"]),
    );
    assert_eq!(
        imported["briefs"][1]["caused_by"],
        state["briefs"][1]["caused_by"]
    );
}

#[test]
fn brief_v1_accepts_forge_origin_and_refuses_renegotiation_causes_with_guidance() {
    let (repo, id) = super::forge_observation::setup();
    let doc = super::forge_observation::document("read-1", "g1", "PR body", None);
    fs::write(repo.root.join("frontier.json"), doc.to_string()).unwrap();
    stdout(
        repo.arc(&repo.root)
            .args(["forge", "observe", &id, "--file", "frontier.json"]),
    );

    // Renegotiation causes still refuse on v1 and point to forge origins.
    repo.arc(&repo.root)
        .args([
            "brief",
            &id,
            "--body-file",
            "-",
            "--cause-note",
            "renegotiation",
        ])
        .write_stdin("Should refuse\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains("forge:<obs>:<gen>"))
        .stderr(predicates::str::contains("context declare --forge-origin"));

    // A forge observation origin is permitted on brief v1.
    repo.arc(&repo.root)
        .args([
            "brief",
            &id,
            "--body-file",
            "-",
            "--caused-by",
            "forge:read-1:g1",
        ])
        .write_stdin("External PR review contract.\n")
        .assert()
        .success();

    let state = json_stdout(repo.arc(&repo.root).args(["show", &id, "--json"]));
    assert_eq!(state["briefs"][0]["caused_by"][0]["kind"], "forge");
    assert_eq!(
        state["briefs"][0]["caused_by"][0]["source"]["generation_id"],
        "g1"
    );
}

/// A cause is resolved once and stored canonically in an append-only event, so
/// an ambiguous prefix has to refuse. Picking the first candidate would record
/// the wrong relationship permanently, and nothing downstream could tell.
#[test]
fn an_ambiguous_cause_prefix_refuses_rather_than_picking_one() {
    let repo = Repo::new();
    let change_id = begin(&repo, "ambiguous-cause");
    record(&repo, "ambiguous-cause", "initial contract\n", None);
    let mut finding_ids = Vec::new();
    for summary in ["first premise is false", "second premise is false"] {
        let out = stdout(repo.arc(&repo.root).args([
            "rounds",
            "finding",
            "ambiguous-cause",
            "--summary",
            summary,
        ]));
        finding_ids.push(
            out.lines()
                .find_map(|line| line.strip_prefix("finding: "))
                .unwrap()
                .to_string(),
        );
    }
    let shared = finding_ids[0]
        .chars()
        .zip(finding_ids[1].chars())
        .take_while(|(a, b)| a == b)
        .count();
    assert!(
        shared > 0,
        "identifiers share no prefix, so the case is untested: {finding_ids:?}"
    );
    let before = event_count(&repo, &change_id);
    repo.arc(&repo.root)
        .args([
            "brief",
            "ambiguous-cause",
            "--body-file",
            "-",
            "--caused-by",
            &format!("finding:{}", &finding_ids[0][..shared]),
        ])
        .write_stdin("revised\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains("ambiguous finding"));
    assert_eq!(event_count(&repo, &change_id), before);

    // The full identifier still resolves, so the refusal is about ambiguity
    // rather than a resolver that stopped working.
    repo.arc(&repo.root)
        .args([
            "brief",
            "ambiguous-cause",
            "--body-file",
            "-",
            "--caused-by",
            &format!("finding:{}", finding_ids[1]),
        ])
        .write_stdin("revised\n")
        .assert()
        .success();
}

/// Every other write-only brief option refuses on the read path. Accepting a
/// cause there would let an author believe a revision was justified on the
/// record when the command only printed the existing brief.
#[test]
fn causes_require_a_write_like_every_other_write_only_brief_option() {
    let repo = Repo::new();
    begin(&repo, "read-path-causes");
    record(&repo, "read-path-causes", "initial contract\n", None);
    for args in [
        vec!["--caused-by", "external:whatever"],
        vec!["--cause-note", "a reason"],
    ] {
        repo.arc(&repo.root)
            .args(["brief", "read-path-causes"])
            .args(&args)
            .assert()
            .failure()
            .stderr(predicates::str::contains(
                "--caused-by and --cause-note require --body-file, --body, or --scaffold",
            ));
    }
}

#[test]
fn brief_shows_in_show_and_status() {
    let repo = Repo::new();
    begin(&repo, "brief-show");
    let plan_ref = plan(&repo, "show-plan");
    record(&repo, "brief-show", "old body\n", None);
    repo.arc(&repo.root)
        .args([
            "brief",
            "brief-show",
            "--body-file",
            "-",
            "--cause-note",
            "fixture revision",
            "--title",
            "Current",
            "--plan-ref",
            &plan_ref,
            "--plan-slice",
            "status-link",
        ])
        .write_stdin("current body\n")
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["show", "brief-show"])
        .assert()
        .success()
        .stdout(predicates::str::contains("## Brief (v2)"))
        .stdout(predicates::str::contains(format!("- Plan: `{plan_ref}`")))
        .stdout(predicates::str::contains("- Slice: `status-link`"))
        .stdout(predicates::str::contains("current body"));
    let status: serde_json::Value =
        serde_json::from_str(&stdout(repo.arc(&repo.root).args(["status", "brief-show"]))).unwrap();
    assert_eq!(status["brief"]["version"], 2);
    assert_eq!(status["brief"]["title"], "Current");
    assert_eq!(status["brief"]["plan_ref"], plan_ref);
    assert_eq!(status["brief"]["plan_slice"], "status-link");
    assert!(status["brief"]["recorded_at"].is_string());

    begin(&repo, "brief-none");
    let status: serde_json::Value =
        serde_json::from_str(&stdout(repo.arc(&repo.root).args(["status", "brief-none"]))).unwrap();
    assert!(status["brief"].is_null());
    repo.arc(&repo.root)
        .args(["show", "brief-none"])
        .assert()
        .success()
        .stdout(predicates::str::contains("## Brief").not());
}

#[test]
fn brief_base_is_resolved_at_write_time_and_does_not_follow_head() {
    let repo = Repo::new();
    let revision_a = repo.head(&repo.root);
    begin(&repo, "anchored-brief");
    repo.arc(&repo.root)
        .args(["brief", "anchored-brief", "--body-file", "-"])
        .write_stdin("contract at A\n")
        .assert()
        .success();

    repo.commit(
        &repo.root,
        "revision-b.txt",
        "revision B\n",
        "test: advance to B",
    );
    let revision_b = repo.head(&repo.root);
    repo.arc(&repo.root)
        .args([
            "brief",
            "anchored-brief",
            "--body-file",
            "-",
            "--cause-note",
            "fixture revision",
            "--base",
            "HEAD",
        ])
        .write_stdin("contract at B\n")
        .assert()
        .success();

    repo.commit(
        &repo.root,
        "revision-c.txt",
        "revision C\n",
        "test: advance to C",
    );
    repo.arc(&repo.root)
        .args(["brief", "anchored-brief", "--version", "1"])
        .assert()
        .success()
        .stdout(predicates::str::contains(format!(
            "base-revision: {revision_a}"
        )))
        .stdout(predicates::str::contains("contract at A"));
    repo.arc(&repo.root)
        .args(["brief", "anchored-brief", "--version", "2"])
        .assert()
        .success()
        .stdout(predicates::str::contains(format!(
            "base-revision: {revision_b}"
        )))
        .stdout(predicates::str::contains("contract at B"));

    repo.arc(&repo.root)
        .args([
            "brief",
            "anchored-brief",
            "--body-file",
            "-",
            "--cause-note",
            "fixture revision",
            "--base",
            "HEAD~2",
        ])
        .write_stdin("explicitly anchored\n")
        .assert()
        .success();
    let status = json_stdout(
        repo.arc(&repo.root)
            .args(["status", "anchored-brief", "--json"]),
    );
    assert_eq!(status["brief"]["base_revision"], revision_a);

    let artifact = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "seed-anchor",
                "--kind",
                "todo",
                "--body-file",
                "-",
            ])
            .write_stdin("seeded contract\n"),
    );
    let artifact = Path::new(artifact.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    begin_without_checkout(
        &repo,
        "seed-anchor",
        &["--base", "HEAD~2", "--from-journal", &artifact],
    );
    let seeded = json_stdout(
        repo.arc(&repo.root)
            .args(["status", "seed-anchor", "--json"]),
    );
    assert_eq!(seeded["base"], revision_a);
    assert_eq!(seeded["brief"]["base_revision"], revision_a);
}

#[test]
fn brief_base_drift() {
    let repo = Repo::new();
    let base_revision = repo.head(&repo.root);
    let change_id = opened_change_id(&stdout(
        repo.arc(&repo.root).args(["begin", "brief-base-drift"]),
    ));
    let worktree = repo.home.join(".worktrees").join("repo-brief-base-drift");
    repo.arc(&repo.root)
        .args([
            "brief",
            &change_id,
            "--body-file",
            "-",
            "--base",
            &base_revision,
        ])
        .write_stdin("brief citations\n")
        .assert()
        .success();

    repo.arc(&repo.root)
        .args(["brief", &change_id])
        .assert()
        .success()
        .stdout(predicates::str::contains("line citations").not());

    repo.commit(
        &worktree,
        "brief-base-drift-one.txt",
        "one\n",
        "test: advance brief base drift once",
    );
    repo.commit(
        &worktree,
        "brief-base-drift-two.txt",
        "two\n",
        "test: advance brief base drift twice",
    );

    let annotation = "**2 commits behind the change head**; line citations may have decayed";
    repo.arc(&repo.root)
        .args(["brief", &change_id])
        .assert()
        .success()
        .stdout(predicates::str::contains(annotation));
    repo.arc(&repo.root)
        .args(["catchup", &change_id])
        .assert()
        .success()
        .stdout(predicates::str::contains(annotation));
}

#[test]
fn brief_closed_change_refuses_new_versions() {
    let repo = Repo::new();
    let base_revision = repo.head(&repo.root);
    begin(&repo, "brief-closed");
    record(&repo, "brief-closed", "still readable\n", None);
    repo.arc(&repo.root)
        .args(["close", "brief-closed", "--abandoned"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["brief", "brief-closed", "--body-file", "-"])
        .write_stdin("too late\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "is abandoned; event is open-only",
        ));
    repo.arc(&repo.root)
        .args(["brief", "brief-closed"])
        .assert()
        .success()
        .stdout(format!("base-revision: {base_revision}\nstill readable\n"));
}

#[test]
fn brief_revision_preserves_base_and_prints_selected_revision() {
    let repo = Repo::new();
    begin(&repo, "preserved-base");
    let base = repo.head(&repo.root);
    record(&repo, "preserved-base", "first", None);
    repo.commit(&repo.root, "later.txt", "later", "feat: advance head");
    let output = stdout(
        repo.arc(&repo.root)
            .args([
                "brief",
                "preserved-base",
                "--body-file",
                "-",
                "--cause-note",
                "revision",
            ])
            .write_stdin("second"),
    );
    let brief = json_stdout(
        repo.arc(&repo.root)
            .args(["brief", "preserved-base", "--json"]),
    );
    assert_eq!(brief["brief"]["base_revision"], base);
    assert!(output.contains(&format!("base-revision: {base}")));
}

#[test]
fn brief_probe_flags_carry_forward_and_withdraw_named_probe() {
    let repo = Repo::new();
    begin(&repo, "probe-flags");
    stdout(
        repo.arc(&repo.root)
            .args([
                "brief",
                "probe-flags",
                "--body-file",
                "-",
                "--probe",
                "first=test x = x",
                "--probe",
                "second=false",
            ])
            .write_stdin("first"),
    );
    stdout(
        repo.arc(&repo.root)
            .args([
                "brief",
                "probe-flags",
                "--body-file",
                "-",
                "--cause-note",
                "withdraw",
                "--withdraw-probe",
                "second",
                "--probe",
                "third=true",
            ])
            .write_stdin("second"),
    );
    stdout(
        repo.arc(&repo.root)
            .args([
                "brief",
                "probe-flags",
                "--body-file",
                "-",
                "--cause-note",
                "body revision",
            ])
            .write_stdin("third"),
    );
    let brief = json_stdout(
        repo.arc(&repo.root)
            .args(["brief", "probe-flags", "--json"]),
    );
    assert_eq!(
        brief["brief"]["acceptance_probes"],
        serde_json::json!([
            {"name":"first", "command":"test x = x"}, {"name":"third", "command":"true"}
        ])
    );
}

#[test]
fn brief_probe_edits_validate_before_recording_and_json_replaces() {
    let repo = Repo::new();
    begin(&repo, "probe-edits");
    stdout(
        repo.arc(&repo.root)
            .args([
                "brief",
                "probe-edits",
                "--body-file",
                "-",
                "--probe",
                "first=false",
            ])
            .write_stdin("first"),
    );
    for flags in [
        vec!["--probe", "missing-equals"],
        vec!["--probe", "first= "],
        vec!["--probe", "first=true", "--probe", "first=false"],
        vec!["--withdraw-probe", "absent"],
        vec!["--probe", "first=true", "--withdraw-probe", "first"],
        vec!["--probe", "first=true", "--probes-json", "[]"],
    ] {
        repo.arc(&repo.root)
            .args([
                "brief",
                "probe-edits",
                "--body-file",
                "-",
                "--cause-note",
                "edit",
            ])
            .args(flags)
            .write_stdin("second")
            .assert()
            .failure();
    }
    stdout(
        repo.arc(&repo.root)
            .args([
                "brief",
                "probe-edits",
                "--body-file",
                "-",
                "--cause-note",
                "edit",
                "--probe",
                "first=test x = x",
            ])
            .write_stdin("second"),
    );
    let brief = json_stdout(
        repo.arc(&repo.root)
            .args(["brief", "probe-edits", "--json"]),
    );
    assert_eq!(
        brief["brief"]["acceptance_probes"],
        serde_json::json!([
            {"name":"first", "command":"test x = x"}
        ])
    );
    repo.arc(&repo.root)
        .args(["brief", "probe-edits", "--version", "3"])
        .assert()
        .failure();
    stdout(
        repo.arc(&repo.root)
            .args([
                "brief",
                "probe-edits",
                "--body-file",
                "-",
                "--cause-note",
                "replacement",
                "--probes-json",
                "[]",
            ])
            .write_stdin("third"),
    );
    let brief = json_stdout(
        repo.arc(&repo.root)
            .args(["brief", "probe-edits", "--json"]),
    );
    assert_eq!(brief["brief"]["acceptance_probes"], serde_json::json!([]));
}

fn assert_probe_only_edit_preserves_contract(flags: &[&str]) {
    let repo = Repo::new();
    repo.commit(
        &repo.root,
        "NOTES.md",
        "Required context\n",
        "docs: context",
    );
    begin(&repo, "probe-contract");
    let plan_ref = plan(&repo, "probe-plan");
    stdout(
        repo.arc(&repo.root)
            .args([
                "brief",
                "probe-contract",
                "--body-file",
                "-",
                "--title",
                "Contract",
                "--plan-ref",
                &plan_ref,
                "--plan-slice",
                "implementation",
                "--must-read",
                "HEAD:NOTES.md",
                "--probe",
                "smoke=false",
            ])
            .write_stdin("# Contract\n\nKeep the requirements.\n"),
    );
    let before = json_stdout(
        repo.arc(&repo.root)
            .args(["brief", "probe-contract", "--json"]),
    );
    // The recorded plan provenance and read digest belong to the contract.
    repo.commit(
        &repo.root,
        "NOTES.md",
        "Different context\n",
        "docs: revise context",
    );
    let output = json_stdout(
        repo.arc(&repo.root)
            .args([
                "brief",
                "probe-contract",
                "--cause-note",
                "maintenance",
                "--json",
            ])
            .args(flags),
    );
    let after = json_stdout(
        repo.arc(&repo.root)
            .args(["brief", "probe-contract", "--json"]),
    );
    for field in [
        "body",
        "title",
        "base_revision",
        "plan_ref",
        "plan_slice",
        "plan_source",
        "must_read",
    ] {
        assert_eq!(after["brief"][field], before["brief"][field], "{field}");
    }
    assert!(!after["brief"]["must_read"].as_array().unwrap().is_empty());
    for field in [
        "base_revision",
        "plan_ref",
        "plan_slice",
        "plan_source",
        "must_read",
    ] {
        assert_eq!(
            output["brief"][field], before["brief"][field],
            "output {field}"
        );
    }
    let expected = if flags[0] == "--withdraw-probe" || flags[0] == "--probes-json" {
        serde_json::json!([])
    } else {
        serde_json::json!([{"name": "smoke", "command": "true"}])
    };
    assert_eq!(after["brief"]["acceptance_probes"], expected);
}

#[test]
fn brief_probe_only_preserves_contract() {
    assert_probe_only_edit_preserves_contract(&["--probe", "smoke=true"]);
}

#[test]
fn brief_withdraw_probe_only_preserves_contract() {
    assert_probe_only_edit_preserves_contract(&["--withdraw-probe", "smoke"]);
}

#[test]
fn brief_probes_json_only_preserves_contract() {
    assert_probe_only_edit_preserves_contract(&["--probes-json", "[]"]);
}

#[test]
fn brief_probe_only_requires_preceding_contract() {
    let repo = Repo::new();
    begin(&repo, "missing-contract");
    for flags in [
        vec!["--probe", "smoke=true"],
        vec!["--probes-json", "[]"],
        vec!["--withdraw-probe", "smoke"],
    ] {
        repo.arc(&repo.root)
            .args(["brief", "missing-contract"])
            .args(flags)
            .assert()
            .failure()
            .stderr(predicates::str::contains("require a preceding brief"));
    }
    repo.arc(&repo.root)
        .args(["brief", "missing-contract", "--json"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("no brief recorded"));
}

#[test]
fn brief_probe_only_explicit_metadata_replaces_selected_fields() {
    let repo = Repo::new();
    repo.commit(&repo.root, "NOTES.md", "Context\n", "docs: context");
    begin(&repo, "probe-metadata");
    let first_plan = plan(&repo, "first-probe-plan");
    let second_plan = plan(&repo, "second-probe-plan");
    stdout(
        repo.arc(&repo.root)
            .args([
                "brief",
                "probe-metadata",
                "--body-file",
                "-",
                "--title",
                "First",
                "--plan-ref",
                &first_plan,
                "--plan-slice",
                "first",
                "--must-read",
                "HEAD:NOTES.md",
            ])
            .write_stdin("Contract\n"),
    );
    repo.commit(
        &repo.root,
        "OTHER.md",
        "Other context\n",
        "docs: other context",
    );
    stdout(repo.arc(&repo.root).args([
        "brief",
        "probe-metadata",
        "--probe",
        "smoke=true",
        "--cause-note",
        "maintenance",
        "--title",
        "Second",
        "--plan-ref",
        &second_plan,
        "--plan-slice",
        "second",
        "--must-read",
        "HEAD:OTHER.md",
        "--base",
        "HEAD",
    ]));
    let brief = json_stdout(
        repo.arc(&repo.root)
            .args(["brief", "probe-metadata", "--json"]),
    );
    assert_eq!(brief["brief"]["body"], "Contract\n");
    assert_eq!(brief["brief"]["title"], "Second");
    assert_eq!(brief["brief"]["plan_ref"], second_plan);
    assert_eq!(brief["brief"]["plan_slice"], "second");
    assert_eq!(brief["brief"]["base_revision"], repo.head(&repo.root));
    assert_eq!(brief["brief"]["must_read"].as_array().unwrap().len(), 1);
    assert_eq!(brief["brief"]["must_read"][0]["path"], "OTHER.md");
}

const VALID_BOUNDED_BODY: &str = "\
## Ledger
Plan slice 1.

## Siblings
Checked peer call sites; all accounted for.

```siblings
changed src/commands/scaffold.rs
unaffected src/guide.rs -- no unrelated changes
```

## Scope
Implement required brief sections.

## Out of scope
No unrelated refactors.

## Acceptance
Run area tests and gates.
";

#[test]
fn brief_bounded_scaffold_enforces_required_sections_and_records_metadata() {
    let repo = Repo::new();
    let change_id = begin(&repo, "bounded-brief");
    let before = event_count(&repo, &change_id);

    // Without --body-file, the caller body is empty and every required section
    // is named in declared order.
    repo.arc(&repo.root)
        .args(["brief", "bounded-brief", "--scaffold", "bounded"])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "brief is missing required section(s) for scaffold \"bounded\": \
             Ledger, Siblings, Scope, Out of scope, Acceptance",
        ));
    assert_eq!(event_count(&repo, &change_id), before);

    // Missing and empty/comment-only sections are both reported cleanly.
    let incomplete = "\
## Ledger
Plan slice 1.

## Scope

## Out of scope
<!-- placeholder -->

## Acceptance
Run tests.
";
    repo.arc(&repo.root)
        .args([
            "brief",
            "bounded-brief",
            "--scaffold",
            "bounded",
            "--body-file",
            "-",
        ])
        .write_stdin(incomplete)
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "brief is missing required section(s) for scaffold \"bounded\": \
             Siblings, Scope (empty), Out of scope (empty)",
        ));
    assert_eq!(event_count(&repo, &change_id), before);

    // Complete five-section body succeeds, strips front-matter, and records
    // scaffold metadata on write JSON, read JSON, text read, show, and status.
    let write_json = json_stdout(
        repo.arc(&repo.root)
            .args([
                "brief",
                "bounded-brief",
                "--scaffold",
                "bounded",
                "--body-file",
                "-",
                "--probe",
                "smoke=true",
                "--json",
            ])
            .write_stdin(VALID_BOUNDED_BODY),
    );
    let expected_required =
        serde_json::json!(["Ledger", "Siblings", "Scope", "Out of scope", "Acceptance"]);
    let expected_siblings = serde_json::json!([
        {"kind": "changed", "path": "src/commands/scaffold.rs"},
        {"kind": "unaffected", "path": "src/guide.rs", "reason": "no unrelated changes"},
    ]);
    assert_eq!(write_json["schema"], "arc-brief/2");
    assert_eq!(write_json["brief"]["scaffold"], "bounded");
    assert_eq!(write_json["brief"]["required_sections"], expected_required);
    assert_eq!(write_json["brief"]["siblings_mode"], "enforce");
    assert_eq!(write_json["brief"]["siblings"], expected_siblings);

    let read_json = json_stdout(
        repo.arc(&repo.root)
            .args(["brief", "bounded-brief", "--json"]),
    );
    assert_eq!(read_json["schema"], "arc-brief/2");
    assert_eq!(read_json["brief"]["scaffold"], "bounded");
    assert_eq!(read_json["brief"]["required_sections"], expected_required);
    assert_eq!(read_json["brief"]["siblings_mode"], "enforce");
    assert_eq!(read_json["brief"]["siblings"], expected_siblings);
    let body = read_json["brief"]["body"].as_str().unwrap();
    assert!(!body.contains("+++"), "raw front-matter leaked:\n{body}");
    assert!(body.contains("Bounded-plan slice brief."), "{body}");
    assert!(body.contains("## Ledger\nPlan slice 1."), "{body}");

    let text = stdout(repo.arc(&repo.root).args(["brief", "bounded-brief"]));
    assert!(text.contains("scaffold: bounded\n"), "{text}");
    assert!(!text.contains("+++"), "{text}");

    let shown = json_stdout(
        repo.arc(&repo.root)
            .args(["show", "bounded-brief", "--json"]),
    );
    assert_eq!(shown["schema"], "arc-state/3");
    assert_eq!(shown["briefs"][0]["scaffold"], "bounded");
    assert_eq!(shown["briefs"][0]["required_sections"], expected_required);
    assert_eq!(shown["briefs"][0]["siblings_mode"], "enforce");
    assert_eq!(shown["briefs"][0]["siblings"], expected_siblings);

    let status = json_stdout(
        repo.arc(&repo.root)
            .args(["status", "bounded-brief", "--json"]),
    );
    assert_eq!(status["schema"], "arc-status/27");
    assert_eq!(status["brief"]["scaffold"], "bounded");
    assert_eq!(status["brief"]["required_sections"], expected_required);
    assert_eq!(status["brief"]["siblings_mode"], "enforce");
    assert_eq!(status["brief"]["siblings"], expected_siblings);

    // Probe-only follow-up edit preserves scaffold metadata and parsed siblings.
    let edited_write = json_stdout(repo.arc(&repo.root).args([
        "brief",
        "bounded-brief",
        "--probe",
        "second=true",
        "--cause-note",
        "add probe",
        "--json",
    ]));
    assert_eq!(edited_write["brief"]["scaffold"], "bounded");
    assert_eq!(
        edited_write["brief"]["required_sections"],
        expected_required
    );
    assert_eq!(edited_write["brief"]["siblings_mode"], "enforce");
    assert_eq!(edited_write["brief"]["siblings"], expected_siblings);

    let edited_read = json_stdout(
        repo.arc(&repo.root)
            .args(["brief", "bounded-brief", "--json"]),
    );
    assert_eq!(edited_read["brief"]["scaffold"], "bounded");
    assert_eq!(edited_read["brief"]["required_sections"], expected_required);
    assert_eq!(edited_read["brief"]["siblings_mode"], "enforce");
    assert_eq!(edited_read["brief"]["siblings"], expected_siblings);
    assert_eq!(edited_read["brief"]["body"], read_json["brief"]["body"]);
}

#[test]
fn brief_repo_local_frontmatter_scaffolds_and_opt_in_built_ins() {
    let repo = Repo::new();
    begin(&repo, "custom-scaffold");
    fs::create_dir_all(repo.root.join(".arc/templates")).unwrap();
    fs::write(
        repo.root.join(".arc/templates/custom.md"),
        "+++\nrequired = [\"Summary\", \"Checks\"]\nsiblings = \"advisory\"\n+++\n\n> Custom brief.\n\n{{body}}\n",
    )
    .unwrap();

    // Missing section on custom template refuses.
    repo.arc(&repo.root)
        .args([
            "brief",
            "custom-scaffold",
            "--scaffold",
            "custom",
            "--body-file",
            "-",
        ])
        .write_stdin("## Summary\nAll good.\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "brief is missing required section(s) for scaffold \"custom\": Checks",
        ));

    // Satisfying custom template succeeds and strips front-matter.
    let write_json = json_stdout(
        repo.arc(&repo.root)
            .args([
                "brief",
                "custom-scaffold",
                "--scaffold",
                "custom",
                "--body-file",
                "-",
                "--json",
            ])
            .write_stdin("## Summary\nAll good.\n\n## Checks\nTests pass.\n"),
    );
    assert_eq!(write_json["brief"]["scaffold"], "custom");
    assert_eq!(
        write_json["brief"]["required_sections"],
        serde_json::json!(["Summary", "Checks"])
    );
    assert_eq!(write_json["brief"]["siblings_mode"], "advisory");

    // Shadowing built-in `bounded` uses the repo-local rules.
    fs::write(
        repo.root.join(".arc/templates/bounded.md"),
        "+++\nrequired = [\"Only\"]\n+++\n\n> Local bounded override.\n\n{{body}}\n",
    )
    .unwrap();
    begin(&repo, "shadow-bounded");
    let shadow = json_stdout(
        repo.arc(&repo.root)
            .args([
                "brief",
                "shadow-bounded",
                "--scaffold",
                "bounded",
                "--body-file",
                "-",
                "--json",
            ])
            .write_stdin("## Only\nSatisfies local override.\n"),
    );
    assert_eq!(shadow["brief"]["scaffold"], "bounded");
    assert_eq!(
        shadow["brief"]["required_sections"],
        serde_json::json!(["Only"])
    );
    assert!(shadow["brief"]["siblings_mode"].is_null());

    // Existing built-ins without front-matter keep their opt-in behavior.
    begin(&repo, "plain-sol-high");
    let sol = json_stdout(repo.arc(&repo.root).args([
        "brief",
        "plain-sol-high",
        "--scaffold",
        "sol-high",
        "--json",
    ]));
    assert_eq!(sol["brief"]["scaffold"], "sol-high");
    assert!(sol["brief"].get("required_sections").is_none());
    assert!(sol["brief"].get("siblings_mode").is_none());

    // Malformed front-matter refuses cleanly.
    fs::write(
        repo.root.join(".arc/templates/broken.md"),
        "+++\nunknown_key = true\n+++\n> Broken\n",
    )
    .unwrap();
    repo.arc(&repo.root)
        .args([
            "brief",
            "plain-sol-high",
            "--scaffold",
            "broken",
            "--cause-note",
            "try broken",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("invalid scaffold"));
}

#[test]
fn brief_required_sections_reject_empty_atx_headings_and_handle_inline_code_and_plus_body() {
    let repo = Repo::new();
    begin(&repo, "parser-edges");

    // Empty ATX headings must close the section and never satisfy it.
    for empty_heading in ["###", "## ", "## ###"] {
        let body = format!(
            "## Ledger\nSlice 1.\n\n## Siblings\nChecked: unaffected.\n\n## Scope\n{empty_heading}\n\n## Out of scope\nNone.\n\n## Acceptance\nTests.\n"
        );
        repo.arc(&repo.root)
            .args([
                "brief",
                "parser-edges",
                "--scaffold",
                "bounded",
                "--body-file",
                "-",
            ])
            .write_stdin(body)
            .assert()
            .failure()
            .stderr(predicates::str::contains("Scope (empty)"));
    }

    // Non-headings like `###notheading`, literal `<!--` inside single-line or
    // multiline inline code spans, and backslash-escaped `\<!--` count as
    // substantive prose and do not hide subsequent required headings.
    let valid_edge_body = "\
## Ledger
Document the `<!--` opener and \\<!-- escape.

Open `multiline
prose <!--
code` span.

## Siblings
Checked callers: `` `<!--` `` and `foo\\` unaffected.

```siblings
unaffected src/guide.rs -- docs unchanged
```

## Scope
###notheading

## Out of scope
None.

## Acceptance
Run tests.
";
    let written = json_stdout(
        repo.arc(&repo.root)
            .args([
                "brief",
                "parser-edges",
                "--scaffold",
                "bounded",
                "--body-file",
                "-",
                "--json",
            ])
            .write_stdin(valid_edge_body),
    );
    assert_eq!(written["brief"]["scaffold"], "bounded");
    let read_edges = json_stdout(
        repo.arc(&repo.root)
            .args(["brief", "parser-edges", "--json"]),
    );
    assert!(
        read_edges["brief"]["body"]
            .as_str()
            .unwrap()
            .contains("###notheading"),
        "{read_edges}"
    );

    // A repo template whose parsed body itself begins with a `+++` block retains
    // that body verbatim when rendered (front-matter is stripped only once).
    fs::create_dir_all(repo.root.join(".arc/templates")).unwrap();
    fs::write(
        repo.root.join(".arc/templates/plus-body.md"),
        "+++\nrequired = [\"Scope\"]\n+++\n\n+++\nRetain this scaffold text.\n+++\n\n{{body}}\n",
    )
    .unwrap();
    begin(&repo, "plus-body-brief");
    stdout(
        repo.arc(&repo.root)
            .args([
                "brief",
                "plus-body-brief",
                "--scaffold",
                "plus-body",
                "--body-file",
                "-",
            ])
            .write_stdin("## Scope\nKeep literal plus delimiters.\n"),
    );
    let plus_json = json_stdout(
        repo.arc(&repo.root)
            .args(["brief", "plus-body-brief", "--json"]),
    );
    let plus_body = plus_json["brief"]["body"].as_str().unwrap();
    assert!(
        plus_body.starts_with("+++\nRetain this scaffold text.\n+++\n"),
        "body lost literal +++ block:\n{plus_body}"
    );
    assert!(
        plus_body.contains("## Scope\nKeep literal plus delimiters.\n"),
        "{plus_body}"
    );

    // A Type 2 HTML comment block that closes on its opening line ends at the
    // end of that line: trailing `<!--` on the same line must not hide later
    // lines, and trailing text on that line must not satisfy an empty section.
    fs::write(
        repo.root.join(".arc/templates/two-sec.md"),
        "+++\nrequired = [\"Scope\", \"Acceptance\"]\n+++\n\n{{body}}\n",
    )
    .unwrap();
    begin(&repo, "same-line-html-block");
    repo.arc(&repo.root)
        .args([
            "brief",
            "same-line-html-block",
            "--scaffold",
            "two-sec",
            "--body-file",
            "-",
        ])
        .write_stdin("## Scope\n<!-- closed --> stray\n## Acceptance\nRun tests.\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains("Scope (empty)"));

    repo.arc(&repo.root)
        .args([
            "brief",
            "same-line-html-block",
            "--scaffold",
            "two-sec",
            "--body-file",
            "-",
        ])
        .write_stdin("## Scope\n<!-- closed --> <!--\nReal scope.\n## Acceptance\nRun tests.\n")
        .assert()
        .success();
}

#[test]
fn brief_probe_budget_and_timeout_flags_shorthand_json_and_refusals() {
    let repo = Repo::new();
    begin(&repo, "probe-bounds");

    // Shorthand bare duration with a single --probe sets budget and timeout.
    stdout(
        repo.arc(&repo.root)
            .args([
                "brief",
                "probe-bounds",
                "--body-file",
                "-",
                "--probe",
                "smoke=test -f marker.txt",
                "--probe-budget",
                "5s",
                "--probe-timeout",
                "30s",
            ])
            .write_stdin("Contract body\n"),
    );
    let text = stdout(repo.arc(&repo.root).args(["brief", "probe-bounds"]));
    assert!(
        text.contains("acceptance-probe: smoke = test -f marker.txt (budget 5s, timeout 30s)"),
        "{text}"
    );
    let json = json_stdout(
        repo.arc(&repo.root)
            .args(["brief", "probe-bounds", "--json"]),
    );
    assert_eq!(
        json["brief"]["acceptance_probes"],
        serde_json::json!([{
            "name": "smoke",
            "command": "test -f marker.txt",
            "budget_ms": 5000,
            "timeout_seconds": 30
        }])
    );

    // Probe-only budget/timeout edit preserves contract and requires a cause on v2+.
    repo.arc(&repo.root)
        .args(["brief", "probe-bounds", "--probe-budget", "smoke=2.5s"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("requires at least one cause"));
    stdout(repo.arc(&repo.root).args([
        "brief",
        "probe-bounds",
        "--probe-budget",
        "smoke=2.5s",
        "--probe-timeout",
        "smoke=15s",
        "--cause-note",
        "tighten probe bounds",
    ]));
    let json = json_stdout(
        repo.arc(&repo.root)
            .args(["brief", "probe-bounds", "--json"]),
    );
    assert_eq!(json["brief"]["body"], "Contract body\n");
    assert_eq!(
        json["brief"]["acceptance_probes"],
        serde_json::json!([{
            "name": "smoke",
            "command": "test -f marker.txt",
            "budget_ms": 2500,
            "timeout_seconds": 15
        }])
    );

    // Validation refusals leave brief version unchanged.
    for flags in [
        vec!["--probe-budget", "unknown=5s"],
        vec!["--probe-timeout", "unknown=10s"],
        vec!["--probe-budget", "smoke=0s"],
        vec!["--probe-timeout", "smoke=0s"],
        vec!["--probe-budget", "smoke=-1s"],
        vec!["--probe-timeout", "smoke=500ms"],
        vec!["--probe-budget", "5s"], // bare duration with 0 --probe flags
        vec!["--probe-timeout", "10s"],
        vec![
            "--probe",
            "a=true",
            "--probe",
            "b=false",
            "--probe-budget",
            "5s", // bare duration with >1 --probe flags
        ],
        vec![
            "--probe",
            "a=true",
            "--probe-budget",
            "5s",
            "--probe-budget",
            "a=3s", // duplicate budget
        ],
        vec![
            "--probe",
            "a=true",
            "--probe-timeout",
            "10s",
            "--probe-timeout",
            "a=20s", // duplicate timeout
        ],
        vec!["--withdraw-probe", "smoke", "--probe-budget", "smoke=1s"],
        vec!["--probes-json", "[]", "--probe-budget", "smoke=1s"],
        vec!["--probes-json", "[]", "--probe-timeout", "smoke=10s"],
        vec![
            "--probes-json",
            r#"[{"name":"smoke","command":"true","budget":"0s"}]"#,
        ],
        vec![
            "--probes-json",
            r#"[{"name":"smoke","command":"true","timeout":"0s"}]"#,
        ],
    ] {
        repo.arc(&repo.root)
            .args(["brief", "probe-bounds", "--cause-note", "bad edit"])
            .args(flags)
            .assert()
            .failure();
    }

    // --probes-json accepts string durations and numeric ms/seconds.
    stdout(repo.arc(&repo.root).args([
        "brief",
        "probe-bounds",
        "--cause-note",
        "json bounds",
        "--probes-json",
        r#"[
            {"name":"from-strings","command":"true","budget":"1.5s","timeout":"45s"},
            {"name":"from-numbers","command":"false","budget_ms":750,"timeout_seconds":20},
            {"name":"unbounded","command":"true"}
        ]"#,
    ]));
    let json = json_stdout(
        repo.arc(&repo.root)
            .args(["brief", "probe-bounds", "--json"]),
    );
    assert_eq!(
        json["brief"]["acceptance_probes"],
        serde_json::json!([
            {"name": "from-strings", "command": "true", "budget_ms": 1500, "timeout_seconds": 45},
            {"name": "from-numbers", "command": "false", "budget_ms": 750, "timeout_seconds": 20},
            {"name": "unbounded", "command": "true"}
        ])
    );
    let text = stdout(repo.arc(&repo.root).args(["brief", "probe-bounds"]));
    assert!(
        text.contains("acceptance-probe: from-strings = true (budget 1.5s, timeout 45s)"),
        "{text}"
    );
    assert!(
        text.contains("acceptance-probe: unbounded = true\n"),
        "{text}"
    );

    // Probe-only budget/timeout edit refuses when no preceding brief exists.
    begin(&repo, "no-prior-brief");
    for flags in [
        vec!["--probe-budget", "smoke=5s"],
        vec!["--probe-timeout", "smoke=10s"],
    ] {
        repo.arc(&repo.root)
            .args(["brief", "no-prior-brief"])
            .args(flags)
            .assert()
            .failure()
            .stderr(predicates::str::contains("require a preceding brief"));
    }
}

/// Claim: `arc brief --for` and `--probes-json` `items` bind probes to standing
/// local progress items, canonicalize stored refs to `<series-file>:<item>`,
/// display `for <topic>:<item>` on `brief`, `show`, and `rescue` reads, carry
/// items across redeclarations, and refuse invalid, non-standing, retired, or
/// cross-project references.
#[test]
fn brief_probe_item_binding_and_validation() {
    let repo = Repo::new();
    let series_file = stdout(repo.arc(&repo.root).args([
        "progress",
        "start",
        "widgets",
        "--title",
        "Widgets",
        "--item",
        "Build widget",
        "--item",
        "Test widget",
        "--item",
        "Dropped widget",
    ]))
    .lines()
    .next()
    .unwrap()
    .trim()
    .to_string();
    stdout(repo.arc(&repo.root).args([
        "progress",
        "drop",
        "widgets",
        "i3",
        "--reason",
        "out of scope",
    ]));

    // Start and retire a second series to test retired-series refusal.
    let retired_series = stdout(repo.arc(&repo.root).args([
        "progress", "start", "old-work", "--title", "Old", "--item", "Old item",
    ]))
    .lines()
    .next()
    .unwrap()
    .trim()
    .to_string();
    let (_, conclusion) = journal_artifact(&repo, "old-done", "conclusion", "# Done\n\nRetired.\n");
    stdout(
        repo.arc(&repo.root)
            .args(["progress", "retire", &retired_series, "--by", &conclusion]),
    );

    let change_id = begin(&repo, "bind-probes");
    // Probe-only --for refuses when no preceding brief exists.
    repo.arc(&repo.root)
        .args(["brief", &change_id, "--for", "smoke=widgets:i1"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("require a preceding brief"));

    // v1: shorthand bare `--for widgets:i1` with a single `--probe`.
    stdout(
        repo.arc(&repo.root)
            .args([
                "brief",
                &change_id,
                "--body-file",
                "-",
                "--probe",
                "smoke=true",
                "--for",
                "widgets:i1",
            ])
            .write_stdin("Widget contract\n"),
    );
    let v1 = json_stdout(repo.arc(&repo.root).args(["brief", &change_id, "--json"]));
    assert_eq!(
        v1["brief"]["acceptance_probes"],
        serde_json::json!([{
            "name": "smoke",
            "command": "true",
            "items": [format!("{series_file}:i1")]
        }])
    );

    // v2: probe-only `--for smoke=widgets:i2` merges and deduplicates cleanly.
    stdout(repo.arc(&repo.root).args([
        "brief",
        &change_id,
        "--for",
        "smoke=widgets:i2",
        "--for",
        "smoke=widgets:i1",
        "--cause-note",
        "cover i2 too",
    ]));
    let v2 = json_stdout(repo.arc(&repo.root).args(["brief", &change_id, "--json"]));
    assert_eq!(
        v2["brief"]["acceptance_probes"][0]["items"],
        serde_json::json!([format!("{series_file}:i1"), format!("{series_file}:i2")])
    );

    // Display `for widgets:i1, widgets:i2` on `brief`, `show`, and `rescue`.
    let brief_text = stdout(repo.arc(&repo.root).args(["brief", &change_id]));
    assert!(
        brief_text.contains("acceptance-probe: smoke = true (for widgets:i1, widgets:i2)"),
        "{brief_text}"
    );
    let show_text = stdout(repo.arc(&repo.root).args(["show", &change_id]));
    assert!(
        show_text.contains("for widgets:i1, widgets:i2"),
        "{show_text}"
    );
    let rescue_text = stdout(
        repo.arc(&repo.root)
            .args(["catchup", &change_id, "--transcript"]),
    );
    assert!(
        rescue_text.contains("for widgets:i1, widgets:i2"),
        "{rescue_text}"
    );

    // Invalid references refuse before writing.
    for bad_flags in [
        vec!["--for", "smoke=nonexistent:i1"],
        vec!["--for", "smoke=widgets:i99"],
        vec!["--for", "smoke=widgets:i3"],        // dropped item
        vec!["--for", "smoke=old-work:i1"],       // retired series
        vec!["--for", "smoke=other::widgets:i1"], // cross-project
        vec!["--for", "widgets:i1"],              // bare without single --probe
        vec![
            "--probe",
            "a=true",
            "--probe",
            "b=true",
            "--for",
            "widgets:i1",
        ],
        vec!["--withdraw-probe", "smoke", "--for", "smoke=widgets:i1"],
        vec!["--probes-json", "[]", "--for", "smoke=widgets:i1"],
        vec![
            "--probes-json",
            r#"[{"name":"x","command":"true","items":["other::widgets:i1"]}]"#,
        ],
        vec![
            "--probes-json",
            r#"[{"name":"x","command":"true","items":["widgets:i3"]}]"#,
        ],
    ] {
        repo.arc(&repo.root)
            .args(["brief", &change_id, "--cause-note", "bad ref"])
            .args(&bad_flags)
            .assert()
            .failure();
    }

    // --probes-json replaces items and canonicalizes refs.
    stdout(repo.arc(&repo.root).args([
        "brief",
        &change_id,
        "--cause-note",
        "replace via json",
        "--probes-json",
        r#"[{"name":"json-probe","command":"true","items":["widgets:i2"]}]"#,
    ]));
    let v3 = json_stdout(repo.arc(&repo.root).args(["brief", &change_id, "--json"]));
    assert_eq!(
        v3["brief"]["acceptance_probes"],
        serde_json::json!([{
            "name": "json-probe",
            "command": "true",
            "items": [format!("{series_file}:i2")]
        }])
    );

    // Undischargeable probe recovery recipe preserves `items` in `--probes-json`.
    let late_id = opened_change_id(&stdout(repo.arc(&repo.root).args(["begin", "late-bind"])));
    let late_wt = repo.home.join(".worktrees/repo-late-bind");
    repo.commit(
        &late_wt,
        "late.txt",
        "late\n",
        "feat: commit before late brief",
    );
    stdout(
        repo.arc(&late_wt)
            .args([
                "brief",
                &late_id,
                "--body-file",
                "-",
                "--probe",
                "late-probe=test -f late.txt",
                "--for",
                "widgets:i1",
            ])
            .write_stdin("Late base brief\n"),
    );
    stdout(repo.arc(&late_wt).args(["snapshot", &late_id]));
    let check_text = stdout_any_status(repo.arc(&late_wt).args(["check", &late_id]));
    assert!(
        check_text.contains(&format!("\"items\":[\"{series_file}:i1\"]")),
        "redeclared_probes must preserve items: {check_text}"
    );
}

#[test]
fn brief_siblings_block_parsing_refusals_and_deferred_journal_validation() {
    let repo = Repo::new();
    let change_id = begin(&repo, "siblings-parse");

    // Local progress series: standing i1, dropped i2, split i3, transferred i4, plus a retired series.
    let local_out = stdout(repo.arc(&repo.root).args([
        "progress",
        "start",
        "local-plan",
        "--title",
        "Local Plan",
        "--item",
        "Standing item",
        "--item",
        "Dropped item",
        "--item",
        "Split item",
        "--item",
        "Transferred item",
    ]));
    let local_series = local_out.lines().next().unwrap().trim().to_string();
    stdout(repo.arc(&repo.root).args([
        "progress",
        "drop",
        "local-plan",
        "i2",
        "--reason",
        "obsolete",
    ]));
    stdout(repo.arc(&repo.root).args([
        "progress",
        "split",
        "local-plan",
        "i3",
        "--into",
        "Part A",
        "--into",
        "Part B",
        "--reason",
        "split for testing",
    ]));
    stdout(repo.arc(&repo.root).args([
        "progress",
        "start",
        "dest-series",
        "--title",
        "Destination",
        "--item",
        "Initial",
    ]));
    stdout(repo.arc(&repo.root).args([
        "progress",
        "transfer",
        "local-plan",
        "i4",
        "--to",
        "dest-series",
        "--reason",
        "moved",
    ]));

    // Retired local series.
    stdout(repo.arc(&repo.root).args([
        "progress",
        "start",
        "retired-plan",
        "--title",
        "Retired",
        "--item",
        "Old item",
    ]));
    let conclusion_file = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "conclusion",
                "retired-plan-done",
                "--body-file",
                "-",
            ])
            .write_stdin("# Done\n"),
    );
    let conclusion_name = Path::new(conclusion_file.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    stdout(repo.arc(&repo.root).args([
        "progress",
        "retire",
        "retired-plan",
        "--by",
        &conclusion_name,
    ]));

    // Registered foreign project with a standing item and a dropped item.
    let foreign = repo.home.join("foreign-siblings");
    fs::create_dir_all(&foreign).unwrap();
    git(&foreign, &["init", "-b", "master"]);
    git(&foreign, &["config", "user.name", "Tester"]);
    git(&foreign, &["config", "user.email", "tester@arc.local"]);
    fs::write(foreign.join("README.md"), "# Foreign\n").unwrap();
    git(&foreign, &["add", "README.md"]);
    git(&foreign, &["commit", "-m", "chore: init foreign"]);
    let foreign_out = stdout(repo.arc(&foreign).args([
        "progress",
        "start",
        "remote-plan",
        "--title",
        "Remote Plan",
        "--item",
        "Remote standing",
        "--item",
        "Remote dropped",
    ]));
    let foreign_series = foreign_out.lines().next().unwrap().trim().to_string();
    stdout(repo.arc(&foreign).args([
        "progress",
        "drop",
        "remote-plan",
        "i2",
        "--reason",
        "dropped remotely",
    ]));
    // Opening a change in foreign registers it in the shared workspace registry.
    stdout(repo.arc(&foreign).args(["begin", "reg", "--no-worktree"]));
    let foreign_dir = stdout(repo.arc(&foreign).args(["journal", "dir"]));
    let foreign_slug = Path::new(foreign_dir.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();

    let before = event_count(&repo, &change_id);

    // 1. Missing `siblings` block under `bounded` (`siblings = "enforce"`) refuses.
    let bounded_no_block = "\
## Ledger
Plan slice.

## Siblings
Prose only, no fenced siblings block.

## Scope
Something.

## Out of scope
Nothing.

## Acceptance
Tests.
";
    repo.arc(&repo.root)
        .args([
            "brief",
            &change_id,
            "--scaffold",
            "bounded",
            "--body-file",
            "-",
        ])
        .write_stdin(bounded_no_block)
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "missing a required `siblings` fenced block",
        ));

    // 2. Two `siblings` blocks refuse even without a scaffold.
    let two_blocks = "```siblings\nchanged a.rs\n```\n\n~~~siblings\nchanged b.rs\n~~~\n";
    repo.arc(&repo.root)
        .args(["brief", &change_id, "--body-file", "-"])
        .write_stdin(two_blocks)
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "multiple `siblings` fenced blocks",
        ));

    // 3. Syntax, DA5 path, and deferred target refusals all reject without writing events.
    for (body, expected) in [
        ("```siblings\n   \n```\n", "is empty"),
        ("```siblings\nchanged a.rs\n", "unclosed `siblings`"),
        (
            "```siblings\nbogus src/a.rs\n```\n",
            "unknown siblings directive",
        ),
        (
            "```siblings\nunaffected src/a.rs\n```\n",
            "missing ` -- <REASON>`",
        ),
        (
            "```siblings\nunaffected src/a.rs --   \n```\n",
            "cannot be empty",
        ),
        ("```siblings\nchanged /abs.rs\n```\n", "leading `/`"),
        ("```siblings\nchanged /\n```\n", "leading `/`"),
        ("```siblings\nchanged ../up.rs\n```\n", "`.` or `..`"),
        ("```siblings\nchanged ./dot.rs\n```\n", "`.` or `..`"),
        (
            "```siblings\nchanged src/*.rs\n```\n",
            "glob metacharacters",
        ),
        (
            "```siblings\nchanged src/?.rs\n```\n",
            "glob metacharacters",
        ),
        (
            "```siblings\nchanged src/[ab].rs\n```\n",
            "glob metacharacters",
        ),
        ("```siblings\nchanged src\\a.rs\n```\n", "backslashes"),
        ("```siblings\nchanged src/a b.rs\n```\n", "whitespace"),
        (
            "```siblings\ndeferred src/a.rs -> no-such-series:i1\n```\n",
            "no series named",
        ),
        (
            "```siblings\ndeferred src/a.rs -> retired-plan:i1\n```\n",
            "was retired",
        ),
        (
            "```siblings\ndeferred src/a.rs -> local-plan:i99\n```\n",
            "has no item i99",
        ),
        (
            "```siblings\ndeferred src/a.rs -> local-plan:i2\n```\n",
            "no longer stands",
        ),
        (
            "```siblings\ndeferred src/a.rs -> local-plan:i3\n```\n",
            "no longer stands",
        ),
        (
            "```siblings\ndeferred src/a.rs -> local-plan:i4\n```\n",
            "no longer stands",
        ),
        (
            "```siblings\ndeferred src/a.rs -> unknown-project::remote-plan:i1\n```\n",
            "unknown-project",
        ),
        (
            "```siblings\ndeferred src/a.rs -> foreign-siblings::remote-plan:i2\n```\n",
            "no longer stands",
        ),
    ] {
        repo.arc(&repo.root)
            .args(["brief", &change_id, "--body-file", "-"])
            .write_stdin(body)
            .assert()
            .failure()
            .stderr(predicates::str::contains(expected));
    }
    assert_eq!(event_count(&repo, &change_id), before);

    // 4. Valid tilde fence with normalized trailing slash, unaffected reason, local deferred, and cross-project deferred.
    let valid_body = "\
Contract with checked siblings.

~~~siblings
changed src/commands/
unaffected src/guide.rs -- docs unchanged
deferred src/local.rs -> local-plan:i1
deferred src/remote.rs -> foreign-siblings::remote-plan:i1
~~~
";
    let write_json = json_stdout(
        repo.arc(&repo.root)
            .args(["brief", &change_id, "--body-file", "-", "--json"])
            .write_stdin(valid_body),
    );
    let expected_siblings = serde_json::json!([
        {"kind": "changed", "path": "src/commands"},
        {"kind": "unaffected", "path": "src/guide.rs", "reason": "docs unchanged"},
        {"kind": "deferred", "path": "src/local.rs", "target": format!("{local_series}:i1")},
        {"kind": "deferred", "path": "src/remote.rs", "target": format!("{foreign_slug}::{foreign_series}:i1")},
    ]);
    assert_eq!(write_json["brief"]["siblings"], expected_siblings);

    let read_json = json_stdout(repo.arc(&repo.root).args(["brief", &change_id, "--json"]));
    assert_eq!(read_json["brief"]["siblings"], expected_siblings);

    let show_json = json_stdout(repo.arc(&repo.root).args(["show", &change_id, "--json"]));
    assert_eq!(show_json["briefs"][0]["siblings"], expected_siblings);

    // Plain brief without a siblings block omits `siblings` everywhere.
    let plain_id = begin(&repo, "plain-no-siblings");
    let plain_write = json_stdout(
        repo.arc(&repo.root)
            .args(["brief", &plain_id, "--body-file", "-", "--json"])
            .write_stdin("Just prose.\n"),
    );
    assert!(plain_write["brief"].get("siblings").is_none());
    let plain_read = json_stdout(repo.arc(&repo.root).args(["brief", &plain_id, "--json"]));
    assert!(plain_read["brief"].get("siblings").is_none());

    // Literal `<!--` inside single-line or multiline inline code spans must NOT hide a following siblings block.
    let inline_bad = "Document the `<!--` opener.\n\n```siblings\nbogus file\n```\n";
    repo.arc(&repo.root)
        .args([
            "brief",
            &plain_id,
            "--cause-note",
            "test inline code",
            "--body-file",
            "-",
        ])
        .write_stdin(inline_bad)
        .assert()
        .failure()
        .stderr(predicates::str::contains("unknown siblings directive"));

    let multiline_inline_bad =
        "Open `foo\nprose <!--\nbar` close.\n\n```siblings\nbogus file\n```\n";
    repo.arc(&repo.root)
        .args([
            "brief",
            &plain_id,
            "--cause-note",
            "test multiline inline code",
            "--body-file",
            "-",
        ])
        .write_stdin(multiline_inline_bad)
        .assert()
        .failure()
        .stderr(predicates::str::contains("unknown siblings directive"));

    let bounded_multiline_second = "\
## Ledger
Item 1.

## Siblings
```siblings
changed src/a.rs
```

## Scope
Scope.

## Out of scope
None.

## Acceptance
Tests.

Note `multiline
prose <!--
code` span.

```siblings
changed src/b.rs
```
";
    repo.arc(&repo.root)
        .args([
            "brief",
            &plain_id,
            "--cause-note",
            "test bounded duplicate block after multiline inline code",
            "--scaffold",
            "bounded",
            "--body-file",
            "-",
        ])
        .write_stdin(bounded_multiline_second)
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "multiple `siblings` fenced blocks",
        ));

    // Unmatched backtick before a line-start `<!--` HTML comment block must NOT
    // pair across the block boundary and accept a commented-out siblings block.
    let bounded_commented_only = "\
## Ledger
Item 1.

## Siblings
Prose ending in unmatched `
<!-- comment with ` backtick
```siblings
unaffected base -- stable
```
-->

## Scope
Scope.

## Out of scope
None.

## Acceptance
Tests.
";
    repo.arc(&repo.root)
        .args([
            "brief",
            &plain_id,
            "--cause-note",
            "test commented-only siblings rejected",
            "--scaffold",
            "bounded",
            "--body-file",
            "-",
        ])
        .write_stdin(bounded_commented_only)
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "missing a required `siblings` fenced block",
        ));

    let inline_good = "Document the `<!--` opener.\n\n```siblings\nchanged src/main.rs\n```\n";
    let inline_write = json_stdout(
        repo.arc(&repo.root)
            .args([
                "brief",
                &plain_id,
                "--cause-note",
                "valid after inline code",
                "--body-file",
                "-",
                "--json",
            ])
            .write_stdin(inline_good),
    );
    assert_eq!(
        inline_write["brief"]["siblings"],
        serde_json::json!([{"kind": "changed", "path": "src/main.rs"}])
    );
}

#[test]
fn begin_item_inherits_milestone_scaffold_and_must_read_onto_first_brief() {
    let repo = Repo::new();
    let (_, plan) = journal_artifact(&repo, "bounded-plan", "plan", "# Bounded Plan\n");
    repo.commit(
        &repo.root,
        "README.md",
        "updated readme\n",
        "docs: update readme",
    );

    // Create two local progress series.
    let core_series = stdout(repo.arc(&repo.root).args([
        "progress", "start", "core", "--title", "Core", "--item", "Slice A", "--item", "Slice B",
        "--item", "Slice C",
    ]))
    .lines()
    .next()
    .unwrap()
    .to_string();
    let other_series = stdout(repo.arc(&repo.root).args([
        "progress",
        "start",
        "other",
        "--title",
        "Other",
        "--item",
        "Unrelated",
    ]))
    .lines()
    .next()
    .unwrap()
    .to_string();

    // Open milestone m1 declares bounded + plan must-read and attaches `core`.
    let m1 = stdout(repo.arc(&repo.root).args([
        "milestone",
        "start",
        "m1",
        "--title",
        "Milestone 1",
        "--follows",
        &plan,
        "--brief-scaffold",
        "bounded",
        "--must-read",
        &plan,
    ]))
    .trim()
    .to_string();
    stdout(
        repo.arc(&repo.root)
            .args(["milestone", "track", "add", &m1, &core_series]),
    );

    // Closed milestone with conflicting scaffold must NOT affect begin --item.
    let m_closed = stdout(repo.arc(&repo.root).args([
        "milestone",
        "start",
        "m-closed",
        "--title",
        "Closed Milestone",
        "--brief-scaffold",
        "sol-low",
        "--must-read",
        "HEAD:README.md",
    ]))
    .trim()
    .to_string();
    stdout(
        repo.arc(&repo.root)
            .args(["milestone", "track", "add", &m_closed, &core_series]),
    );
    stdout(
        repo.arc(&repo.root)
            .args(["milestone", "close", &m_closed, "--note", "superseded"]),
    );

    // Open milestone on an unrelated track must NOT conflict or contribute.
    let m_unrelated = stdout(repo.arc(&repo.root).args([
        "milestone",
        "start",
        "m-unrelated",
        "--title",
        "Unrelated Milestone",
        "--brief-scaffold",
        "sol-low",
    ]))
    .trim()
    .to_string();
    stdout(
        repo.arc(&repo.root)
            .args(["milestone", "track", "add", &m_unrelated, &other_series]),
    );

    // 1. Open change on core:i1 -> inherits `bounded` and `<plan>`.
    let begin_out = stdout(repo.arc(&repo.root).args([
        "begin",
        "slice-a",
        "--no-worktree",
        "--item",
        "core:i1",
    ]));
    assert!(begin_out.contains("brief-scaffold: bounded"), "{begin_out}");
    assert!(
        begin_out.contains(&format!("must-read: {plan}")),
        "{begin_out}"
    );

    let shown = json_stdout(repo.arc(&repo.root).args(["show", "slice-a", "--json"]));
    assert_eq!(shown["inherited_brief_scaffold"], "bounded");
    assert_eq!(shown["inherited_must_read"], serde_json::json!([plan]));

    // First brief without --scaffold enforces the inherited `bounded` scaffold.
    repo.arc(&repo.root)
        .args(["brief", "slice-a", "--body-file", "-"])
        .write_stdin("## Scope\nMissing required sections.\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "brief is missing required section(s) for scaffold \"bounded\": Ledger, Siblings, Out of scope, Acceptance",
        ));

    // Complete bounded body succeeds, applies `bounded`, and merges/deduplicates must-read.
    let full_bounded = "\
## Ledger
core:i1

## Siblings
```siblings
unaffected README.md -- untouched
```

## Scope
Deliver slice A.

## Out of scope
Unrelated work.

## Acceptance
Verified cleanly.
";
    let v1_json = json_stdout(
        repo.arc(&repo.root)
            .args([
                "brief",
                "slice-a",
                "--body-file",
                "-",
                "--must-read",
                &plan,
                "--must-read",
                "HEAD:README.md",
                "--json",
            ])
            .write_stdin(full_bounded),
    );
    assert_eq!(v1_json["brief"]["scaffold"], "bounded");
    assert_eq!(v1_json["brief"]["siblings_mode"], "enforce");
    assert_eq!(
        v1_json["brief"]["required_sections"],
        serde_json::json!(["Ledger", "Siblings", "Scope", "Out of scope", "Acceptance"])
    );
    let v1_reads = v1_json["brief"]["must_read"].as_array().unwrap();
    assert_eq!(
        v1_reads.len(),
        2,
        "duplicate plan locator must be deduplicated: {v1_reads:?}"
    );
    assert_eq!(v1_reads[0]["file"], plan);
    assert_eq!(v1_reads[1]["path"], "README.md");

    // Probe-only edit preserves inherited scaffold and must_read.
    let v2_json = json_stdout(repo.arc(&repo.root).args([
        "brief",
        "slice-a",
        "--probe",
        "smoke=true",
        "--cause-note",
        "add probe",
        "--json",
    ]));
    assert_eq!(v2_json["brief"]["scaffold"], "bounded");
    assert_eq!(v2_json["brief"]["must_read"].as_array().unwrap().len(), 2);

    // Full v3 rewrite without flags does NOT silently re-inject inherited contract.
    let v3_json = json_stdout(
        repo.arc(&repo.root)
            .args([
                "brief",
                "slice-a",
                "--body-file",
                "-",
                "--cause-note",
                "plain rewrite",
                "--json",
            ])
            .write_stdin("Plain replacement contract.\n"),
    );
    assert!(v3_json["brief"].get("scaffold").is_none());
    assert!(v3_json["brief"]["must_read"].as_array().unwrap().is_empty());

    // 2. Explicit --scaffold on the first brief overrides the inherited scaffold,
    //    while still inheriting must_read.
    stdout(repo.arc(&repo.root).args([
        "begin",
        "slice-b",
        "--target",
        "master",
        "--no-worktree",
        "--item",
        "core:i2",
    ]));
    let override_json = json_stdout(
        repo.arc(&repo.root)
            .args([
                "brief",
                "slice-b",
                "--scaffold",
                "sol-high",
                "--body-file",
                "-",
                "--json",
            ])
            .write_stdin("Freeform body allowed under sol-high.\n"),
    );
    assert_eq!(override_json["brief"]["scaffold"], "sol-high");
    assert!(override_json["brief"].get("siblings_mode").is_none());
    let override_reads = override_json["brief"]["must_read"].as_array().unwrap();
    assert_eq!(override_reads.len(), 1);
    assert_eq!(override_reads[0]["file"], plan);

    // 3. Two open milestones attaching `core` with different scaffolds refuse `begin --item`
    //    at preflight without creating a change or branch.
    let m_conflict = stdout(repo.arc(&repo.root).args([
        "milestone",
        "start",
        "m-conflict",
        "--title",
        "Conflicting Milestone",
        "--brief-scaffold",
        "sol-high",
        "--must-read",
        "HEAD:README.md",
    ]))
    .trim()
    .to_string();
    stdout(
        repo.arc(&repo.root)
            .args(["milestone", "track", "add", &m_conflict, &core_series]),
    );

    let conflict_out = repo
        .arc(&repo.root)
        .args([
            "begin",
            "slice-conflict",
            "--target",
            "master",
            "--no-worktree",
            "--item",
            "core:i3",
        ])
        .assert()
        .failure();
    let conflict_stderr = String::from_utf8_lossy(&conflict_out.get_output().stderr);
    assert!(
        conflict_stderr.contains("conflicting milestone brief scaffolds"),
        "{conflict_stderr}"
    );
    assert!(conflict_stderr.contains(&m1), "{conflict_stderr}");
    assert!(conflict_stderr.contains(&m_conflict), "{conflict_stderr}");
    assert!(conflict_stderr.contains("bounded"), "{conflict_stderr}");
    assert!(conflict_stderr.contains("sol-high"), "{conflict_stderr}");
    // Confirm no change or branch was created.
    repo.arc(&repo.root)
        .args(["show", "slice-conflict"])
        .assert()
        .failure();

    // 4. Agreeing open milestones union must_read locators without duplicates.
    stdout(
        repo.arc(&repo.root)
            .args(["milestone", "close", &m_conflict, "--note", "retired"]),
    );
    let m_agree = stdout(repo.arc(&repo.root).args([
        "milestone",
        "start",
        "m-agree",
        "--title",
        "Agreeing Milestone",
        "--brief-scaffold",
        "bounded",
        "--must-read",
        "HEAD:README.md",
    ]))
    .trim()
    .to_string();
    stdout(
        repo.arc(&repo.root)
            .args(["milestone", "track", "add", &m_agree, &core_series]),
    );

    let union_begin = stdout(repo.arc(&repo.root).args([
        "begin",
        "slice-c",
        "--target",
        "master",
        "--no-worktree",
        "--item",
        "core:i3",
    ]));
    assert!(
        union_begin.contains("brief-scaffold: bounded"),
        "{union_begin}"
    );
    assert!(
        union_begin.contains(&format!("must-read: {plan}")),
        "{union_begin}"
    );
    assert!(
        union_begin.contains("must-read: HEAD:README.md"),
        "{union_begin}"
    );

    let union_brief = json_stdout(
        repo.arc(&repo.root)
            .args(["brief", "slice-c", "--body-file", "-", "--json"])
            .write_stdin(full_bounded),
    );
    assert_eq!(union_brief["brief"]["scaffold"], "bounded");
    let union_reads = union_brief["brief"]["must_read"].as_array().unwrap();
    assert_eq!(union_reads.len(), 2);
    assert_eq!(union_reads[0]["file"], plan);
    assert_eq!(union_reads[1]["path"], "README.md");

    // 5. Distinct `--must-read` locators (`HEAD:README.md` and `<pinned_sha>:README.md`)
    //    are both preserved at `milestone start` even when `HEAD == <pinned_sha>`, so
    //    advancing `HEAD` later causes the first brief to require both revisions while
    //    resolving before `HEAD` moves still deduplicates at brief-write time.
    let pinned_rev = repo.head(&repo.root);
    let pinned_locator = format!("{pinned_rev}:README.md");
    let pin_series = stdout(repo.arc(&repo.root).args([
        "progress",
        "start",
        "pinned-track",
        "--title",
        "Pinned Track",
        "--item",
        "Before HEAD moves",
        "--item",
        "After HEAD moves",
    ]))
    .lines()
    .next()
    .unwrap()
    .to_string();
    let m_pin = stdout(repo.arc(&repo.root).args([
        "milestone",
        "start",
        "m-pin",
        "--title",
        "Pinned Milestone",
        "--must-read",
        "HEAD:README.md",
        "--must-read",
        &pinned_locator,
    ]))
    .trim()
    .to_string();
    stdout(
        repo.arc(&repo.root)
            .args(["milestone", "track", "add", &m_pin, &pin_series]),
    );
    let m_pin_json = json_stdout(repo.arc(&repo.root).args(["milestone", &m_pin, "--json"]));
    assert_eq!(
        m_pin_json["milestones"][0]["must_read"],
        serde_json::json!(["HEAD:README.md", pinned_locator])
    );

    // Before HEAD moves, brief deduplicates the two identically resolved requirements to 1.
    stdout(repo.arc(&repo.root).args([
        "begin",
        "pin-same",
        "--target",
        "master",
        "--no-worktree",
        "--item",
        "pinned-track:i1",
    ]));
    let same_brief = json_stdout(
        repo.arc(&repo.root)
            .args(["brief", "pin-same", "--body-file", "-", "--json"])
            .write_stdin("Before move.\n"),
    );
    assert_eq!(
        same_brief["brief"]["must_read"].as_array().unwrap().len(),
        1
    );
    assert_eq!(same_brief["brief"]["must_read"][0]["revision"], pinned_rev);

    // Advance master HEAD; next change's first brief must require BOTH the new HEAD and the pinned revision.
    git(&repo.root, &["checkout", "master"]);
    repo.commit(
        &repo.root,
        "README.md",
        "advanced readme\n",
        "docs: advance readme",
    );
    let advanced_rev = repo.head(&repo.root);
    assert_ne!(advanced_rev, pinned_rev);
    stdout(repo.arc(&repo.root).args([
        "begin",
        "pin-moved",
        "--target",
        "master",
        "--no-worktree",
        "--item",
        "pinned-track:i2",
    ]));
    let moved_brief = json_stdout(
        repo.arc(&repo.root)
            .args(["brief", "pin-moved", "--body-file", "-", "--json"])
            .write_stdin("After move.\n"),
    );
    let moved_reads = moved_brief["brief"]["must_read"].as_array().unwrap();
    assert_eq!(
        moved_reads.len(),
        2,
        "expected both HEAD and pinned rev: {moved_reads:?}"
    );
    assert_eq!(moved_reads[0]["revision"], advanced_rev);
    assert_eq!(moved_reads[1]["revision"], pinned_rev);
}

/// Claim: siblings evaluation diffs only the patchset's own commits
/// (`merge_base(patchset.base, patchset.head)..patchset.head`) using longest-prefix
/// classification, so rebasing past an upstream commit touching an `unaffected`
/// path reports zero `excluded_touched` and zero upstream `undeclared_scope`,
/// whereas touching an `unaffected` or `deferred` path in the change's own commit
/// reports it in `excluded_touched` (not `undeclared_scope`), blocks readiness
/// with exit 24 (`siblings-excluded`) when enforced, and emits an advisory
/// `excluded-scope-touched` without blocking when advisory.
#[test]
fn siblings_own_diff_ignores_upstream_rebase_and_splits_excluded_touched() {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join("src")).unwrap();
    fs::write(repo.root.join("src/mine.rs"), "fn mine() {}\n").unwrap();
    fs::write(repo.root.join("src/stable.rs"), "fn stable() {}\n").unwrap();
    fs::write(repo.root.join("src/later.rs"), "fn later() {}\n").unwrap();
    git(&repo.root, &["add", "src"]);
    git(&repo.root, &["commit", "-m", "chore: seed src files"]);

    // Create a standing progress item to serve as a valid `deferred` target.
    let series_file = stdout(repo.arc(&repo.root).args([
        "progress",
        "start",
        "follow",
        "--title",
        "Follow-up work",
        "--item",
        "Handle later.rs",
    ]))
    .lines()
    .next()
    .unwrap()
    .trim()
    .to_string();

    let change_id = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "own-diff-siblings",
        "--no-worktree",
    ])));
    let branch = git_out(&repo.root, &["rev-parse", "--abbrev-ref", "HEAD"]);

    let brief_body = "\
## Ledger
SC0 own-diff slice.

## Siblings
```siblings
changed src/
unaffected src/stable.rs -- unchanged by design
deferred src/later.rs -> follow:i1
```

## Scope
Update src/mine.rs only.

## Out of scope
src/stable.rs and src/later.rs.

## Acceptance
Rebasing past upstream edits to src/stable.rs stays clean; own edits to excluded paths land in excluded_touched.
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

    // Make an own commit touching only src/mine.rs (matched by `changed src/`).
    repo.commit(
        &repo.root,
        "src/mine.rs",
        "fn mine() { /* updated */ }\n",
        "feat: update mine",
    );

    // Advance master with an upstream commit touching `src/stable.rs` (declared unaffected)
    // and an unrelated upstream file.
    git(&repo.root, &["switch", "master"]);
    fs::write(
        repo.root.join("src/stable.rs"),
        "fn stable() { /* upstream */ }\n",
    )
    .unwrap();
    fs::write(repo.root.join("upstream_only.txt"), "upstream\n").unwrap();
    git(&repo.root, &["add", "src/stable.rs", "upstream_only.txt"]);
    git(
        &repo.root,
        &["commit", "-m", "chore: upstream touches unaffected path"],
    );

    // Rebase the change branch onto the moved master, snapshot, and approve.
    git(&repo.root, &["switch", &branch]);
    git(&repo.root, &["rebase", "master"]);
    stdout(repo.arc(&repo.root).args(["snapshot", &change_id]));
    stdout(
        repo.arc(&repo.root)
            .args(["review", &change_id, "--verdict", "approved"]),
    );

    // (a) Rebased past upstream commit touching `src/stable.rs` and `upstream_only.txt`:
    // own diff sees only `src/mine.rs`, so zero excluded_touched and zero upstream undeclared_scope.
    let check = json_stdout(repo.arc(&repo.root).args(["check", &change_id, "--json"]));
    assert_eq!(check["ready"], true, "{check}");
    assert_eq!(check["exit_code"], 0, "{check}");
    assert_eq!(check["siblings"]["enforced"], true);
    assert_eq!(check["siblings"]["missing_changed"], serde_json::json!([]));
    assert_eq!(check["siblings"]["excluded_touched"], serde_json::json!([]));
    assert_eq!(check["siblings"]["undeclared_scope"], serde_json::json!([]));
    assert!(check["siblings"].get("conflicts").is_none());
    let advisories_clean: Vec<&str> = check
        .get("advisories")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(|a| a["code"].as_str()).collect())
        .unwrap_or_default();
    assert!(
        !advisories_clean.contains(&"excluded-scope-touched"),
        "{advisories_clean:?}"
    );
    assert!(
        !advisories_clean.contains(&"undeclared-scope"),
        "{advisories_clean:?}"
    );

    // (b) Now touch `src/stable.rs` (unaffected), `src/later.rs` (deferred), and `extra.txt` (undeclared)
    // in the change's own commit.
    fs::write(
        repo.root.join("src/stable.rs"),
        "fn stable() { /* own edit */ }\n",
    )
    .unwrap();
    fs::write(
        repo.root.join("src/later.rs"),
        "fn later() { /* own edit */ }\n",
    )
    .unwrap();
    fs::write(repo.root.join("extra.txt"), "extra\n").unwrap();
    git(
        &repo.root,
        &["add", "src/stable.rs", "src/later.rs", "extra.txt"],
    );
    git(
        &repo.root,
        &["commit", "-m", "feat: touch excluded and undeclared paths"],
    );
    stdout(repo.arc(&repo.root).args(["snapshot", &change_id]));
    stdout(
        repo.arc(&repo.root)
            .args(["review", &change_id, "--verdict", "approved"]),
    );

    let expected_target = format!("{series_file}:i1");
    let expected_excluded = serde_json::json!([
        {
            "kind": "deferred",
            "path": "src/later.rs",
            "target": expected_target,
        },
        {
            "kind": "unaffected",
            "path": "src/stable.rs",
            "reason": "unchanged by design",
        },
    ]);

    let check2_out = repo
        .arc(&repo.root)
        .args(["check", &change_id, "--json"])
        .assert()
        .code(24)
        .get_output()
        .stdout
        .clone();
    let check2: serde_json::Value = serde_json::from_slice(&check2_out).unwrap();
    assert_eq!(check2["ready"], false, "{check2}");
    assert_eq!(check2["exit_code"], 24, "{check2}");
    assert!(
        check2["blockers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b["blocker"] == "siblings-excluded" && b["exit_code"] == 24),
        "{check2}"
    );
    assert_eq!(check2["siblings"]["missing_changed"], serde_json::json!([]));
    assert_eq!(check2["siblings"]["excluded_touched"], expected_excluded);
    assert_eq!(
        check2["siblings"]["undeclared_scope"],
        serde_json::json!(["extra.txt"])
    );
    assert!(
        !check2["advisories"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["code"] == "excluded-scope-touched"),
        "enforced exclusion should block rather than emit advisory: {check2}"
    );

    let status2 = json_stdout(repo.arc(&repo.root).args(["status", &change_id]));
    assert_eq!(status2["siblings"]["excluded_touched"], expected_excluded);
    assert_eq!(
        status2["siblings"]["undeclared_scope"],
        serde_json::json!(["extra.txt"])
    );
    assert_eq!(
        status2["next_action"],
        serde_json::json!("revert_excluded_sibling:src/later.rs")
    );

    let show_json = json_stdout(repo.arc(&repo.root).args(["show", &change_id, "--json"]));
    assert_eq!(show_json["siblings"]["excluded_touched"], expected_excluded);

    let show_text = stdout(repo.arc(&repo.root).args(["show", &change_id]));
    assert!(
        show_text.contains("Excluded scope touched (blocking):"),
        "{show_text}"
    );
    assert!(show_text.contains("src/stable.rs"), "{show_text}");
    assert!(show_text.contains("unchanged by design"), "{show_text}");
    assert!(show_text.contains("src/later.rs"), "{show_text}");
    assert!(show_text.contains(&expected_target), "{show_text}");

    let explain_out = repo
        .arc(&repo.root)
        .args(["check", &change_id, "--explain"])
        .assert()
        .code(24)
        .get_output()
        .stdout
        .clone();
    let explain = String::from_utf8_lossy(&explain_out);
    assert!(explain.contains("excluded siblings untouched"), "{explain}");
    assert!(explain.contains("src/stable.rs"), "{explain}");
    assert!(explain.contains("src/later.rs"), "{explain}");
    assert!(
        explain.contains("Exit code: 24 (siblings-excluded)"),
        "{explain}"
    );

    // (c) Advisory brief (no enforcing scaffold) touching excluded paths emits
    // `excluded-scope-touched` advisory without blocking readiness.
    stdout(
        repo.arc(&repo.root)
            .args([
                "brief",
                &change_id,
                "--cause-note",
                "switch to advisory siblings",
                "--body-file",
                "-",
            ])
            .write_stdin(brief_body),
    );
    stdout(repo.arc(&repo.root).args(["snapshot", &change_id]));
    stdout(
        repo.arc(&repo.root)
            .args(["review", &change_id, "--verdict", "approved"]),
    );
    let check3 = json_stdout(repo.arc(&repo.root).args(["check", &change_id, "--json"]));
    assert_eq!(check3["ready"], true, "{check3}");
    assert_eq!(check3["exit_code"], 0, "{check3}");
    assert_eq!(check3["siblings"]["enforced"], false);
    assert_eq!(check3["siblings"]["excluded_touched"], expected_excluded);
    let excluded_adv = check3["advisories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["code"] == "excluded-scope-touched")
        .unwrap_or_else(|| panic!("expected excluded-scope-touched advisory in {check3}"));
    let adv_detail = excluded_adv["detail"].as_str().unwrap();
    assert!(adv_detail.contains("src/stable.rs"), "{adv_detail}");
    assert!(adv_detail.contains("unchanged by design"), "{adv_detail}");
    assert!(adv_detail.contains("src/later.rs"), "{adv_detail}");
    assert!(adv_detail.contains(&expected_target), "{adv_detail}");
    let show_advisory = stdout(repo.arc(&repo.root).args(["show", &change_id]));
    assert!(
        show_advisory.contains("Excluded scope touched (advisory):"),
        "{show_advisory}"
    );
    let explain_advisory = stdout(
        repo.arc(&repo.root)
            .args(["check", &change_id, "--explain"]),
    );
    assert!(
        explain_advisory.contains("advisory: excluded scope touched:"),
        "{explain_advisory}"
    );
    assert!(
        explain_advisory.contains("Ready to integrate (exit 0)"),
        "{explain_advisory}"
    );
}

/// Claim: newly written briefs refuse exact-path directive contradictions in
/// `siblings` blocks (naming both conflicting lines), while already-recorded
/// legacy briefs holding an exact-path contradiction resolve that path as
/// `changed` and emit a non-blocking `siblings-conflict` advisory on `status`,
/// `show`, and `check`.
#[test]
fn siblings_refuses_new_exact_path_contradictions_and_handles_legacy_conflicts() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args([
        "progress",
        "start",
        "later",
        "--title",
        "Deferred series",
        "--item",
        "Item one",
    ]));

    let cid = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "conflict-brief",
        "--no-worktree",
    ])));

    // (c) New briefs refuse all three exact-path contradiction pairs (including trailing-slash normalization).
    for (block, kind_a, kind_b) in [
        (
            "```siblings\nchanged src/a.rs\nunaffected src/a.rs -- stable\n```\n",
            "changed",
            "unaffected",
        ),
        (
            "```siblings\nchanged src/dir/\nunaffected src/dir -- stable\n```\n",
            "changed",
            "unaffected",
        ),
        (
            "```siblings\nchanged src/a.rs\ndeferred src/a.rs -> later:i1\n```\n",
            "changed",
            "deferred",
        ),
        (
            "```siblings\nunaffected src/a.rs -- stable\ndeferred src/a.rs -> later:i1\n```\n",
            "unaffected",
            "deferred",
        ),
    ] {
        let out = repo
            .arc(&repo.root)
            .args(["brief", &cid, "--body-file", "-"])
            .write_stdin(block)
            .assert()
            .failure()
            .get_output()
            .stderr
            .clone();
        let stderr = String::from_utf8_lossy(&out);
        assert!(
            stderr.contains("conflicting `siblings` entries")
                && stderr.contains(kind_a)
                && stderr.contains(kind_b)
                && stderr.contains("siblings block line 1 (line 2)")
                && stderr.contains("siblings block line 2 (line 3)"),
            "expected contradiction refusal naming both lines, got: {stderr}"
        );
    }

    // Write a valid enforced brief first, then inject a legacy exact-path contradiction
    // directly into the recorded brief_recorded event to simulate a pre-SC0 recorded brief.
    let valid_body = "\
## Ledger
Legacy conflict slice.

## Siblings
```siblings
changed a.txt
```

## Scope
Touch a.txt.

## Out of scope
None.

## Acceptance
Legacy conflicts resolve as changed with siblings-conflict advisory.
";
    stdout(
        repo.arc(&repo.root)
            .args(["brief", &cid, "--scaffold", "bounded", "--body-file", "-"])
            .write_stdin(valid_body),
    );

    let events_dir = repo.root.join(".git/arc/changes").join(&cid).join("events");
    let mut patched = false;
    for entry in fs::read_dir(&events_dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let mut event: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        let is_brief = event.get("event_type").and_then(|t| t.as_str()) == Some("brief-recorded")
            || event
                .get("payload")
                .and_then(|p| p.get("event_type"))
                .and_then(|k| k.as_str())
                == Some("brief-recorded");
        if is_brief {
            let conflicting = serde_json::json!([
                {"kind": "changed", "path": "a.txt"},
                {"kind": "unaffected", "path": "a.txt", "reason": "legacy contradiction"},
                {"kind": "unaffected", "path": "b.txt", "reason": "legacy unaffected"},
                {"kind": "deferred", "path": "b.txt", "target": "later:i1"},
            ]);
            if let Some(payload) = event.get_mut("payload").and_then(|p| p.as_object_mut()) {
                payload.insert("siblings".into(), conflicting);
                patched = true;
            } else if let Some(obj) = event.as_object_mut() {
                obj.insert("siblings".into(), conflicting);
                patched = true;
            }
            fs::write(&path, serde_json::to_vec_pretty(&event).unwrap()).unwrap();
        }
    }
    assert!(patched, "expected to patch recorded brief_recorded event");

    fs::write(repo.root.join("a.txt"), "changed\n").unwrap();
    fs::write(repo.root.join("b.txt"), "also changed\n").unwrap();
    git(&repo.root, &["add", "a.txt", "b.txt"]);
    git(
        &repo.root,
        &["commit", "-m", "feat: touch conflicting paths"],
    );
    stdout(repo.arc(&repo.root).args(["snapshot", &cid]));
    stdout(
        repo.arc(&repo.root)
            .args(["review", &cid, "--verdict", "approved"]),
    );

    // (d) Legacy conflicting brief resolves conflicting paths as `changed` without blocking
    // and emits `siblings-conflict` advisory on check, status, and show.
    let expected_conflicts = serde_json::json!([
        "a.txt (changed vs unaffected)",
        "b.txt (unaffected vs deferred)",
    ]);

    let check = json_stdout(repo.arc(&repo.root).args(["check", &cid, "--json"]));
    assert_eq!(check["ready"], true, "{check}");
    assert_eq!(check["exit_code"], 0, "{check}");
    assert!(check["siblings"].get("error").is_none());
    assert_eq!(check["siblings"]["missing_changed"], serde_json::json!([]));
    assert_eq!(check["siblings"]["excluded_touched"], serde_json::json!([]));
    assert_eq!(check["siblings"]["undeclared_scope"], serde_json::json!([]));
    assert_eq!(check["siblings"]["conflicts"], expected_conflicts);
    assert!(check["advisories"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a["code"] == "siblings-conflict"
            && a["detail"].as_str().unwrap().contains("a.txt")
            && a["detail"].as_str().unwrap().contains("b.txt")));

    let status = json_stdout(repo.arc(&repo.root).args(["status", &cid]));
    assert_eq!(status["siblings"]["conflicts"], expected_conflicts);
    assert!(status["advisories"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a["code"] == "siblings-conflict"));

    let show_json = json_stdout(repo.arc(&repo.root).args(["show", &cid, "--json"]));
    assert_eq!(show_json["siblings"]["conflicts"], expected_conflicts);

    let show_text = stdout(repo.arc(&repo.root).args(["show", &cid]));
    assert!(
        show_text.contains("Conflicting declarations on recorded brief"),
        "{show_text}"
    );
    assert!(
        show_text.contains("a.txt (changed vs unaffected)"),
        "{show_text}"
    );
    assert!(
        show_text.contains("b.txt (unaffected vs deferred)"),
        "{show_text}"
    );

    let explain = stdout(repo.arc(&repo.root).args(["check", &cid, "--explain"]));
    assert!(
        explain.contains("advisory: siblings conflict (resolved as `changed`):"),
        "{explain}"
    );
    assert!(explain.contains("Ready to integrate (exit 0)"), "{explain}");
}

#[test]
fn begin_summary_alias_and_brief_inline_body_and_goal_alias() {
    let repo = Repo::new();

    // Hidden aliases stay out of --help while still accepted on the CLI.
    let begin_help = stdout(repo.arc(&repo.root).args(["begin", "--help"]));
    assert!(!begin_help.contains("--summary"), "{begin_help}");
    let brief_help = stdout(repo.arc(&repo.root).args(["brief", "--help"]));
    assert!(brief_help.contains("--body <BODY>"), "{brief_help}");
    assert!(!brief_help.contains("--goal"), "{brief_help}");
    assert!(
        brief_help.contains("standing regression suites")
            && brief_help.contains("arc verify --command"),
        "{brief_help}"
    );

    let change_id = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "alias-ux",
        "--summary",
        "Readable Summary Title",
        "--no-worktree",
    ])));
    let status = json_stdout(repo.arc(&repo.root).args(["status", &change_id]));
    assert_eq!(status["title"], "Readable Summary Title");

    // Inline --body records v1.
    let v1 = json_stdout(repo.arc(&repo.root).args([
        "brief",
        &change_id,
        "--body",
        "Inline contract body\n",
        "--json",
    ]));
    assert_eq!(v1["brief"]["version"], 1);
    let read_v1 = json_stdout(repo.arc(&repo.root).args(["brief", &change_id, "--json"]));
    assert_eq!(read_v1["brief"]["body"], "Inline contract body\n");

    // Hidden --goal alias records v2.
    let v2 = json_stdout(repo.arc(&repo.root).args([
        "brief",
        &change_id,
        "--goal",
        "Goal alias contract body\n",
        "--cause-note",
        "clarify goal",
        "--json",
    ]));
    assert_eq!(v2["brief"]["version"], 2);
    let read_v2 = json_stdout(repo.arc(&repo.root).args(["brief", &change_id, "--json"]));
    assert_eq!(read_v2["brief"]["body"], "Goal alias contract body\n");

    // --body and --body-file are mutually exclusive.
    repo.arc(&repo.root)
        .args([
            "brief",
            &change_id,
            "--body",
            "inline",
            "--body-file",
            "-",
            "--cause-note",
            "conflict",
        ])
        .write_stdin("from stdin\n")
        .assert()
        .failure();

    // Probe-only edits without --body or --scaffold preserve the preceding body.
    let v3 = json_stdout(repo.arc(&repo.root).args([
        "brief",
        &change_id,
        "--probe",
        "check-new=test -f added.txt",
        "--cause-note",
        "bind discriminating probe",
        "--json",
    ]));
    assert_eq!(v3["brief"]["version"], 3);
    let read_v3 = json_stdout(repo.arc(&repo.root).args(["brief", &change_id, "--json"]));
    assert_eq!(read_v3["brief"]["body"], "Goal alias contract body\n");
    assert_eq!(
        read_v3["brief"]["acceptance_probes"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        read_v3["brief"]["acceptance_probes"][0]["name"],
        "check-new"
    );
}

#[test]
fn brief_probe_overlay_flags_json_carry_forward_and_validation() {
    let repo = Repo::new();
    let change_id = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "probe-overlay-brief",
        "--no-worktree",
    ])));

    // v1: bare `--probe-overlay PATH` binds when exactly one `--probe` is passed.
    stdout(repo.arc(&repo.root).args([
        "brief",
        &change_id,
        "--body",
        "Overlay contract\n",
        "--probe",
        "check=sh tests/check.sh",
        "--probe-overlay",
        "tests/check.sh",
    ]));
    let v1 = json_stdout(repo.arc(&repo.root).args(["brief", &change_id, "--json"]));
    assert_eq!(
        v1["brief"]["acceptance_probes"],
        serde_json::json!([{
            "name": "check",
            "command": "sh tests/check.sh",
            "overlay_paths": ["tests/check.sh"]
        }])
    );
    let brief_text = stdout(repo.arc(&repo.root).args(["brief", &change_id]));
    assert!(
        brief_text.contains("acceptance-probe: check = sh tests/check.sh (overlay tests/check.sh)"),
        "{brief_text}"
    );

    // v2: probe-only `--probe-overlay PROBE=PATH` preserves body and appends cleanly.
    stdout(repo.arc(&repo.root).args([
        "brief",
        &change_id,
        "--probe-overlay",
        "check=tests/helper.sh",
        "--cause-note",
        "overlay helper too",
    ]));
    let v2 = json_stdout(repo.arc(&repo.root).args(["brief", &change_id, "--json"]));
    assert_eq!(v2["brief"]["body"], "Overlay contract\n");
    assert_eq!(
        v2["brief"]["acceptance_probes"][0]["overlay_paths"],
        serde_json::json!(["tests/check.sh", "tests/helper.sh"])
    );

    // v3: updating command via `--probe` carries `overlay_paths` forward.
    stdout(repo.arc(&repo.root).args([
        "brief",
        &change_id,
        "--probe",
        "check=sh tests/check.sh --strict",
        "--cause-note",
        "tighten command",
    ]));
    let v3 = json_stdout(repo.arc(&repo.root).args(["brief", &change_id, "--json"]));
    assert_eq!(
        v3["brief"]["acceptance_probes"][0]["command"],
        "sh tests/check.sh --strict"
    );
    assert_eq!(
        v3["brief"]["acceptance_probes"][0]["overlay_paths"],
        serde_json::json!(["tests/check.sh", "tests/helper.sh"])
    );

    // Invalid paths, duplicates, shorthand ambiguities, and conflicts refuse cleanly.
    for bad_flags in [
        vec!["--probe-overlay", "check=../escape.sh"],
        vec!["--probe-overlay", "check=/abs/test.sh"],
        vec!["--probe-overlay", "check="],
        vec!["--probe-overlay", "check=tests/"],
        vec!["--probe-overlay", "check=./tests/a.sh"],
        vec!["--probe-overlay", "check=tests//a.sh"],
        vec!["--probe-overlay", "check=.git/config"],
        vec!["--probe-overlay", "check=tests/check.sh"], // already declared
        vec![
            "--probe-overlay",
            "check=tests/dup.sh",
            "--probe-overlay",
            "check=tests/dup.sh",
        ],
        vec!["--probe-overlay", "tests/bare.sh"], // bare without single --probe
        vec![
            "--probe",
            "a=true",
            "--probe",
            "b=true",
            "--probe-overlay",
            "tests/bare.sh",
        ],
        vec!["--probe-overlay", "unknown=tests/a.sh"],
        vec![
            "--withdraw-probe",
            "check",
            "--probe-overlay",
            "check=tests/a.sh",
        ],
        vec!["--probes-json", "[]", "--probe-overlay", "check=tests/a.sh"],
        vec![
            "--probes-json",
            r#"[{"name":"x","command":"true","overlay_paths":["../escape.sh"]}]"#,
        ],
        vec![
            "--probes-json",
            r#"[{"name":"x","command":"true","overlay_paths":["/abs.sh"]}]"#,
        ],
        vec![
            "--probes-json",
            r#"[{"name":"x","command":"true","overlay_paths":["a.sh","a.sh"]}]"#,
        ],
    ] {
        repo.arc(&repo.root)
            .args(["brief", &change_id, "--cause-note", "bad overlay"])
            .args(&bad_flags)
            .assert()
            .failure();
    }

    // `--probes-json` accepts valid `overlay_paths` and replaces the array.
    stdout(repo.arc(&repo.root).args([
        "brief",
        &change_id,
        "--cause-note",
        "replace via json",
        "--probes-json",
        r#"[{"name":"json-probe","command":"sh tests/j.sh","overlay_paths":["tests/j.sh"]}]"#,
    ]));
    let v4 = json_stdout(repo.arc(&repo.root).args(["brief", &change_id, "--json"]));
    assert_eq!(
        v4["brief"]["acceptance_probes"],
        serde_json::json!([{
            "name": "json-probe",
            "command": "sh tests/j.sh",
            "overlay_paths": ["tests/j.sh"]
        }])
    );
}
