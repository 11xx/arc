use super::common::*;

#[test]
fn audit_empty_store_does_not_require_a_newer_event_format() {
    let repo = Repo::new();
    repo.arc(&repo.root)
        .args(["replica", "id", "--json"])
        .assert()
        .success();
    let config: serde_json::Value =
        serde_json::from_slice(&fs::read(repo.root.join(".git/arc/config.json")).unwrap()).unwrap();
    assert_eq!(config["schema_version"], 1, "{config}");
    repo.arc(&repo.root)
        .args(["begin", "format-base"])
        .assert()
        .success();
    let config: serde_json::Value =
        serde_json::from_slice(&fs::read(repo.root.join(".git/arc/config.json")).unwrap()).unwrap();
    assert_eq!(config["schema_version"], 1, "{config}");
}

/// Skipping an event type is safe for a comment and fatal for a closure: a
/// build that did not know an integration event would read the change as open
/// and close it a second way. So the bundle carries the format it was written
/// with, and an older importer refuses rather than half-reading it.
/// A bundle carrying an integration event makes the destination hold events
/// an older build would skip, exactly as recording one locally does. A stamp
/// applied on only one of those paths protects only half the ledgers.
#[test]
fn importing_an_integration_stamps_the_destination_store_format() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "shipped"]));
    let worktree = repo.home.join(".worktrees/repo-shipped");
    repo.commit(&worktree, "shipped.rs", "done\n", "feat: shipped");
    stdout(repo.arc(&worktree).args(["snapshot", "shipped"]));
    stdout(
        repo.arc(&repo.root)
            .args(["review", "shipped", "--verdict", "approved"]),
    );
    repo.arc(&repo.root)
        .args(["integrate", "shipped"])
        .assert()
        .success();
    let bundle = repo.home.join("shipped.json");
    repo.arc(&repo.root)
        .args([
            "replica",
            "bundle",
            "export",
            "shipped",
            "--output",
            bundle.to_str().unwrap(),
        ])
        .assert()
        .success();

    // A destination whose store predates the format.
    let other = Repo::new();
    deliver_git_objects(&repo, &other);
    stdout(
        other
            .arc(&other.root)
            .args(["begin", "seed", "--no-worktree"]),
    );
    let config_path = other.root.join(".git/arc/config.json");
    let mut config: serde_json::Value =
        serde_json::from_slice(&fs::read(&config_path).unwrap()).unwrap();
    config["schema_version"] = serde_json::json!(1);
    fs::write(&config_path, serde_json::to_vec_pretty(&config).unwrap()).unwrap();

    other
        .arc(&other.root)
        .args(["replica", "bundle", "import", bundle.to_str().unwrap()])
        .assert()
        .success();
    let config: serde_json::Value =
        serde_json::from_slice(&fs::read(&config_path).unwrap()).unwrap();
    assert_eq!(config["schema_version"], 7, "{config}");
}

/// A record that a change needs no changelog entry reads to an older build
/// as an entry with an empty category and body, so importing one stamps the
/// format recording it locally does.
#[test]
fn importing_a_no_entry_changelog_record_stamps_store_format_seven() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "internal"]));
    let worktree = repo.home.join(".worktrees/repo-internal");
    stdout(
        repo.arc(&worktree)
            .args(["changelog", "internal", "--none", "--reason", "test-only"]),
    );
    let bundle = repo.home.join("internal.json");
    repo.arc(&repo.root)
        .args([
            "replica",
            "bundle",
            "export",
            "internal",
            "--output",
            bundle.to_str().unwrap(),
        ])
        .assert()
        .success();

    let other = Repo::new();
    deliver_git_objects(&repo, &other);
    stdout(
        other
            .arc(&other.root)
            .args(["begin", "seed", "--no-worktree"]),
    );
    let config_path = other.root.join(".git/arc/config.json");
    other
        .arc(&other.root)
        .args(["replica", "bundle", "import", bundle.to_str().unwrap()])
        .assert()
        .success();
    let config: serde_json::Value =
        serde_json::from_slice(&fs::read(&config_path).unwrap()).unwrap();
    assert_eq!(config["schema_version"], 7, "{config}");
}

#[test]
fn importing_a_waiver_only_integration_stamps_store_format_three() {
    let source = Repo::new();
    stdout(source.arc(&source.root).args(["begin", "waiver-only"]));
    let worktree = source.home.join(".worktrees/repo-waiver-only");
    source.commit(
        &worktree,
        "waiver.txt",
        "review later\n",
        "feat: waiver only",
    );
    stdout(source.arc(&worktree).args(["snapshot", "waiver-only"]));
    source
        .arc(&source.root)
        .args(["integrate", "waiver-only", "--debt", "review later"])
        .assert()
        .success();
    let event_dir = source.root.join(".git/arc/changes");
    let integration_path = fs::read_dir(&event_dir)
        .unwrap()
        .flat_map(|change| fs::read_dir(change.unwrap().path().join("events")).unwrap())
        .map(|event| event.unwrap().path())
        .find(|path| {
            serde_json::from_slice::<serde_json::Value>(&fs::read(path).unwrap())
                .is_ok_and(|event| event["event_type"] == "change-integrated")
        })
        .unwrap();
    let mut integration: serde_json::Value =
        serde_json::from_slice(&fs::read(&integration_path).unwrap()).unwrap();
    integration["authorization"]["verdict_event_id"] = serde_json::Value::Null;
    integration["authorization"]["policy"]
        .as_object_mut()
        .unwrap()
        .remove("declared_by");
    for gate in integration["authorization"]["gates"]
        .as_object_mut()
        .unwrap()
        .values_mut()
    {
        gate.as_object_mut().unwrap().remove("declared_by");
    }
    fs::write(
        &integration_path,
        serde_json::to_vec_pretty(&integration).unwrap(),
    )
    .unwrap();
    let source_config_path = source.root.join(".git/arc/config.json");
    let mut source_config: serde_json::Value =
        serde_json::from_slice(&fs::read(&source_config_path).unwrap()).unwrap();
    source_config["schema_version"] = serde_json::json!(2);
    fs::write(
        &source_config_path,
        serde_json::to_vec_pretty(&source_config).unwrap(),
    )
    .unwrap();
    source
        .arc(&source.root)
        .args(["status", "waiver-only", "--json"])
        .assert()
        .success();
    let repaired: serde_json::Value =
        serde_json::from_slice(&fs::read(&source_config_path).unwrap()).unwrap();
    assert_eq!(repaired["schema_version"], 3, "{repaired}");

    let bundle = source.home.join("waiver-only.json");
    source
        .arc(&source.root)
        .args([
            "replica",
            "bundle",
            "export",
            "waiver-only",
            "--output",
            bundle.to_str().unwrap(),
        ])
        .assert()
        .success();
    assert!(worktree.is_dir());

    let destination = Repo::new();
    deliver_git_objects(&source, &destination);
    stdout(
        destination
            .arc(&destination.root)
            .args(["begin", "seed", "--no-worktree"]),
    );
    let config_path = destination.root.join(".git/arc/config.json");
    let mut config: serde_json::Value =
        serde_json::from_slice(&fs::read(&config_path).unwrap()).unwrap();
    config["schema_version"] = serde_json::json!(2);
    fs::write(&config_path, serde_json::to_vec_pretty(&config).unwrap()).unwrap();

    destination
        .arc(&destination.root)
        .args(["replica", "bundle", "import", bundle.to_str().unwrap()])
        .assert()
        .success();
    let config: serde_json::Value =
        serde_json::from_slice(&fs::read(&config_path).unwrap()).unwrap();
    assert_eq!(config["schema_version"], 7, "{config}");
}

/// Claim: import refuses a bundle stamped with a store format newer than this
/// arc reads. Rejects a reader importing, in whole or in part, events whose
/// semantics it does not understand.
#[test]
fn a_bundle_from_a_newer_arc_is_refused_rather_than_partially_imported() {
    let repo = Repo::new();
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "future", "--no-worktree"]),
    );
    let bundle = repo.home.join("future.json");
    repo.arc(&repo.root)
        .args([
            "replica",
            "bundle",
            "export",
            "future",
            "--output",
            bundle.to_str().unwrap(),
        ])
        .assert()
        .success();

    let mut value: serde_json::Value = serde_json::from_slice(&fs::read(&bundle).unwrap()).unwrap();
    assert!(value["store_format"].as_u64().is_some(), "{value}");
    value["store_format"] = serde_json::json!(9999);
    fs::write(&bundle, serde_json::to_vec_pretty(&value).unwrap()).unwrap();

    let other = Repo::new();
    deliver_git_objects(&repo, &other);
    other
        .arc(&other.root)
        .args(["replica", "bundle", "import", bundle.to_str().unwrap()])
        .assert()
        .failure();
}

/// Import reads the bundle version export writes and the one before it, and
/// refuses any other; a kept fact's citations survive the round trip.
#[test]
fn import_reads_the_previous_bundle_version_and_refuses_older() {
    let repo = Repo::new();
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "previous", "--no-worktree"]),
    );
    let earlier = stdout(repo.arc(&repo.root).args([
        "keep",
        "previous",
        "--kind",
        "constraint",
        "--body",
        "first",
    ]));
    let earlier = earlier.split_whitespace().last().unwrap().to_string();
    repo.arc(&repo.root)
        .args([
            "keep", "previous", "--kind", "verified", "--body", "second", "--cites", &earlier,
        ])
        .assert()
        .success();
    let bundle = repo.home.join("previous.json");
    repo.arc(&repo.root)
        .args([
            "replica",
            "bundle",
            "export",
            "previous",
            "--output",
            bundle.to_str().unwrap(),
        ])
        .assert()
        .success();
    let mut value: serde_json::Value = serde_json::from_slice(&fs::read(&bundle).unwrap()).unwrap();
    assert_eq!(value["schema"], "arc-bundle/6", "{value}");

    value["schema"] = serde_json::json!("arc-bundle/4");
    fs::write(&bundle, serde_json::to_vec_pretty(&value).unwrap()).unwrap();
    let older = Repo::new();
    deliver_git_objects(&repo, &older);
    older
        .arc(&older.root)
        .args(["replica", "bundle", "import", bundle.to_str().unwrap()])
        .assert()
        .failure()
        .stderr(predicates::str::contains("unsupported bundle schema"));

    value["schema"] = serde_json::json!("arc-bundle/5");
    fs::write(&bundle, serde_json::to_vec_pretty(&value).unwrap()).unwrap();
    let other = Repo::new();
    deliver_git_objects(&repo, &other);
    other
        .arc(&other.root)
        .args(["replica", "bundle", "import", bundle.to_str().unwrap()])
        .assert()
        .success();
    let show = json_stdout(other.arc(&other.root).args(["show", "previous", "--json"]));
    assert_eq!(
        show["kept"][1]["cites"],
        serde_json::json!([earlier]),
        "{show}"
    );
}

#[test]
fn export_is_deterministic() {
    let repo = Repo::new();
    change_with_patchset(&repo, "move-d");
    let first = repo.home.join("first.json");
    let second = repo.home.join("second.json");

    repo.arc(&repo.root)
        .args([
            "replica",
            "bundle",
            "export",
            "move-d",
            "--output",
            first.to_str().unwrap(),
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "replica",
            "bundle",
            "export",
            "move-d",
            "--output",
            second.to_str().unwrap(),
        ])
        .assert()
        .success();

    assert_same_exported_history(fs::read(first).unwrap(), fs::read(second).unwrap());
}

#[test]
fn bundle_roundtrip_preserves_claim_stage_and_snapshot_provenance_events() {
    let source = Repo::new();
    let opened = stdout(source.arc(&source.root).args(["begin", "move-claim"]));
    let change_id = opened_change_id(&opened);
    let worktree = source.home.join(".worktrees/repo-move-claim");
    source
        .arc(&worktree)
        .env("ARC_ACTOR", "Executor")
        .args([
            "claim",
            "move-claim",
            "--ttl",
            "5m",
            "--stage-budget",
            "implementing=2m",
        ])
        .assert()
        .success();
    source
        .arc(&worktree)
        .env("ARC_ACTOR", "Executor")
        .args(["stage", "move-claim", "implementing"])
        .assert()
        .success();
    source.commit(&worktree, "move.txt", "move\n", "feat: move claimed work");
    source
        .arc(&worktree)
        .args(["snapshot", "move-claim", "--solo"])
        .assert()
        .success();

    let bundle = source.home.join("claim-bundle.json");
    source
        .arc(&source.root)
        .args([
            "replica",
            "bundle",
            "export",
            "move-claim",
            "--output",
            bundle.to_str().unwrap(),
        ])
        .assert()
        .success();
    let exported: serde_json::Value = serde_json::from_slice(&fs::read(&bundle).unwrap()).unwrap();
    let event_types = exported["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event["event_type"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert!(event_types.contains(&"claim-set"));
    assert!(event_types.contains(&"stage-set"));
    let claim = exported["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|event| event["event_type"] == "claim-set")
        .unwrap();
    let stage = exported["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|event| event["event_type"] == "stage-set")
        .unwrap();
    let patchset = exported["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|event| event["event_type"] == "patchset-added")
        .unwrap();
    assert_eq!(patchset["author_name"], "Tester");
    assert_eq!(patchset["committer_email"], "tester@example.invalid");
    assert_eq!(stage["claim_id"], claim["claim_id"]);
    assert_eq!(patchset["claim_id"], claim["claim_id"]);
    assert_eq!(patchset["claim_actor"], "Executor");

    let destination = Repo::new();
    deliver_git_objects(&source, &destination);
    destination
        .arc(&destination.root)
        .args(["replica", "bundle", "import", bundle.to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicates::str::contains("unknown event type").not());
    let roundtrip = destination.home.join("claim-roundtrip.json");
    destination
        .arc(&destination.root)
        .args([
            "replica",
            "bundle",
            "export",
            &change_id,
            "--output",
            roundtrip.to_str().unwrap(),
        ])
        .assert()
        .success();
    assert_same_exported_history(fs::read(bundle).unwrap(), fs::read(roundtrip).unwrap());
}

#[test]
fn old_patchset_events_without_identity_fields_remain_readable() {
    let repo = Repo::new();
    let (change_id, _, _) = change_with_patchset(&repo, "old-patchset");
    rewrite_event(&repo, &change_id, "patchset-added", |event| {
        event.as_object_mut().unwrap().remove("author_name");
        event.as_object_mut().unwrap().remove("author_email");
        event.as_object_mut().unwrap().remove("committer_name");
        event.as_object_mut().unwrap().remove("committer_email");
    });

    let status: serde_json::Value = serde_json::from_str(&stdout(
        repo.arc(&repo.root).args(["status", "old-patchset"]),
    ))
    .unwrap();
    assert!(status["latest_patchset"]["author"].is_null());
    assert!(status["latest_patchset"]["committer"].is_null());
    repo.arc(&repo.root)
        .args(["show", "old-patchset"])
        .assert()
        .success();
}

#[test]
fn verdict_event_without_body_remains_readable() {
    let source = Repo::new();
    let (change_id, worktree, _) = change_with_patchset(&source, "old-verdict");
    source
        .arc(&worktree)
        .args([
            "review",
            "old-verdict",
            "--verdict",
            "approved",
            "--body",
            "temporary body",
        ])
        .assert()
        .success();
    rewrite_event(&source, &change_id, "verdict-recorded", |event| {
        assert!(event.as_object_mut().unwrap().remove("body").is_some());
    });

    let bundle = source.home.join("old-verdict.json");
    source
        .arc(&source.root)
        .args([
            "replica",
            "bundle",
            "export",
            "old-verdict",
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
    let status = json_stdout(
        destination
            .arc(&destination.root)
            .args(["status", &change_id]),
    );
    assert_eq!(
        status["verdict_assessments"][0]["admission_provenance"],
        "legacy-unknown"
    );
    assert_eq!(status["verdict_assessments"][0]["gating_eligible"], false);
    let recorded = json_stdout(
        destination
            .arc(&destination.root)
            .args(["show", &change_id, "--json"]),
    );
    assert_eq!(recorded["verdicts"][0]["verdict"], "approved");
}

#[test]
fn claim_events_without_generation_fields_are_rejected() {
    let repo = Repo::new();
    let opened =
        stdout(
            repo.arc(&repo.root)
                .args(["begin", "old-claim-generation", "--no-worktree"]),
        );
    let change_id = opened_change_id(&opened);
    repo.arc(&repo.root)
        .args(["claim", "old-claim-generation"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["stage", "old-claim-generation", "started"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["claim", "--release", "old-claim-generation"])
        .assert()
        .success();
    // The claim protocol shipped with generations from the start: the binary
    // always writes claim_id, so a claim event without one is corruption or a
    // forgery and must fail loud rather than replay through inference.
    rewrite_event(&repo, &change_id, "claim-set", |event| {
        event.as_object_mut().unwrap().remove("claim_id");
    });

    repo.arc(&repo.root)
        .args(["status", "old-claim-generation"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("malformed event file"));
}

#[test]
fn export_import_roundtrip_is_byte_identical() {
    let source = Repo::new();
    change_with_patchset(&source, "move-r");
    let bundle = source.home.join("bundle.json");
    source
        .arc(&source.root)
        .args([
            "replica",
            "bundle",
            "export",
            "move-r",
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
    let roundtrip = destination.home.join("roundtrip.json");
    destination
        .arc(&destination.root)
        .args([
            "replica",
            "bundle",
            "export",
            "move-r",
            "--output",
            roundtrip.to_str().unwrap(),
        ])
        .assert()
        .success();

    assert_same_exported_history(fs::read(bundle).unwrap(), fs::read(roundtrip).unwrap());

    // Continuing the change on the destination creates events with that
    // store's repository ID. Mixed provenance remains exportable/importable.
    destination
        .arc(&destination.root)
        .args(["hold", "move-r", "--reason", "continue elsewhere"])
        .assert()
        .success();
    let continued = destination.home.join("continued.json");
    destination
        .arc(&destination.root)
        .args([
            "replica",
            "bundle",
            "export",
            "move-r",
            "--output",
            continued.to_str().unwrap(),
        ])
        .assert()
        .success();
    let third = Repo::new();
    deliver_git_objects(&destination, &third);
    third
        .arc(&third.root)
        .args(["replica", "bundle", "import", continued.to_str().unwrap()])
        .assert()
        .success();
}

#[test]
fn import_is_idempotent() {
    let source = Repo::new();
    change_with_patchset(&source, "move-i");
    let bundle = source.home.join("bundle.json");
    source
        .arc(&source.root)
        .args([
            "replica",
            "bundle",
            "export",
            "move-i",
            "--output",
            bundle.to_str().unwrap(),
        ])
        .assert()
        .success();
    let event_count = serde_json::from_slice::<serde_json::Value>(&fs::read(&bundle).unwrap())
        .unwrap()["event_count"]
        .as_u64()
        .unwrap();

    let destination = Repo::new();
    deliver_git_objects(&source, &destination);
    destination
        .arc(&destination.root)
        .args(["replica", "bundle", "import", bundle.to_str().unwrap()])
        .assert()
        .success();
    destination
        .arc(&destination.root)
        .args(["replica", "bundle", "import", bundle.to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicates::str::contains(format!(
            "summary: new=0 skipped={event_count} conflicts=0"
        )));
}

#[test]
fn import_conflict_writes_nothing() {
    let source = Repo::new();
    let (change_id, _, _) = change_with_patchset(&source, "move-c");
    let bundle = source.home.join("bundle.json");
    source
        .arc(&source.root)
        .args([
            "replica",
            "bundle",
            "export",
            "move-c",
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
    let bundle_json: serde_json::Value =
        serde_json::from_slice(&fs::read(&bundle).unwrap()).unwrap();
    let event_id = bundle_json["events"][0]["event_id"].as_str().unwrap();
    let event_path = destination
        .root
        .join(".git/arc/changes")
        .join(&change_id)
        .join("events")
        .join(format!("{event_id}.json"));
    fs::create_dir_all(event_path.parent().unwrap()).unwrap();
    let mut tampered = bundle_json["events"][0].clone();
    tampered["actor"] = serde_json::Value::String("tampered".into());
    let tampered_bytes = json_file_bytes(&tampered);
    fs::write(&event_path, &tampered_bytes).unwrap();

    destination
        .arc(&destination.root)
        .args(["replica", "bundle", "import", bundle.to_str().unwrap()])
        .assert()
        .code(1)
        .stdout(predicates::str::contains(format!("conflict: {event_id}")))
        .stdout(predicates::str::contains(
            "aborted: no events or refs written",
        ));
    assert_eq!(fs::read(event_path).unwrap(), tampered_bytes);
}

/// Claim: a bundle carrying a known event with a malformed payload, a malformed
/// envelope, or a stage event with no session is refused before any event or
/// ref is written. Rejects decoding a recognized event as an opaque future one,
/// and a partial import.
#[test]
fn import_rejects_malformed_known_events_before_writing() {
    let source = Repo::new();
    stdout(
        source
            .arc(&source.root)
            .args(["begin", "move-malformed", "--no-worktree"]),
    );
    source
        .arc(&source.root)
        .args(["claim", "move-malformed"])
        .assert()
        .success();
    source
        .arc(&source.root)
        .args(["stage", "move-malformed", "started"])
        .assert()
        .success();
    let bundle_path = source.home.join("malformed.json");
    source
        .arc(&source.root)
        .args([
            "replica",
            "bundle",
            "export",
            "move-malformed",
            "--output",
            bundle_path.to_str().unwrap(),
        ])
        .assert()
        .success();
    let mut bundle: serde_json::Value =
        serde_json::from_slice(&fs::read(&bundle_path).unwrap()).unwrap();
    let original_bundle = bundle.clone();
    // A recognized tag must fail typed decoding when its payload is malformed;
    // it must never degrade to the opaque future-event path.
    let claim = bundle["events"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|event| event["event_type"] == "claim-set")
        .unwrap();
    claim["ttl_seconds"] = serde_json::Value::String("not-seconds".into());
    refresh_bundle_checksum(&mut bundle);
    fs::write(&bundle_path, json_file_bytes(&bundle)).unwrap();

    let destination = Repo::new();
    deliver_git_objects(&source, &destination);
    destination
        .arc(&destination.root)
        .args(["replica", "bundle", "import", bundle_path.to_str().unwrap()])
        .assert()
        .failure()
        .stderr(predicates::str::contains(" is malformed"));
    assert!(!destination.root.join(".git/arc").exists());

    let mut malformed_envelope = original_bundle.clone();
    malformed_envelope["events"][0]["created_at"] = serde_json::Value::String("not-a-date".into());
    refresh_bundle_checksum(&mut malformed_envelope);
    let malformed_envelope_path = source.home.join("malformed-envelope.json");
    fs::write(
        &malformed_envelope_path,
        json_file_bytes(&malformed_envelope),
    )
    .unwrap();
    let malformed_envelope_destination = Repo::new();
    deliver_git_objects(&source, &malformed_envelope_destination);
    malformed_envelope_destination
        .arc(&malformed_envelope_destination.root)
        .args([
            "replica",
            "bundle",
            "import",
            malformed_envelope_path.to_str().unwrap(),
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains(" is malformed"));
    assert!(!malformed_envelope_destination
        .root
        .join(".git/arc")
        .exists());

    let mut ownerless = original_bundle;
    let stage = ownerless["events"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|event| event["event_type"] == "stage-set")
        .unwrap();
    stage.as_object_mut().unwrap().remove("session");
    refresh_bundle_checksum(&mut ownerless);
    let ownerless_path = source.home.join("ownerless-stage.json");
    fs::write(&ownerless_path, json_file_bytes(&ownerless)).unwrap();
    let ownerless_destination = Repo::new();
    deliver_git_objects(&source, &ownerless_destination);
    ownerless_destination
        .arc(&ownerless_destination.root)
        .args([
            "replica",
            "bundle",
            "import",
            ownerless_path.to_str().unwrap(),
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("has no session"));
    assert!(!ownerless_destination.root.join(".git/arc").exists());
}

#[test]
fn import_rejects_malformed_changelog_before_writing() {
    let source = Repo::new();
    let (_, worktree, _) = change_with_patchset(&source, "move-changelog");
    let changelog_body = source.home.join("changelog-body.txt");
    fs::write(&changelog_body, "Reject malformed changelog events.\n").unwrap();
    source
        .arc(&worktree)
        .args([
            "changelog",
            "move-changelog",
            "--category",
            "fixed",
            "--body-file",
            changelog_body.to_str().unwrap(),
        ])
        .assert()
        .success();

    let bundle_path = source.home.join("malformed-changelog.json");
    source
        .arc(&source.root)
        .args([
            "replica",
            "bundle",
            "export",
            "move-changelog",
            "--output",
            bundle_path.to_str().unwrap(),
        ])
        .assert()
        .success();
    let mut bundle: serde_json::Value =
        serde_json::from_slice(&fs::read(&bundle_path).unwrap()).unwrap();
    let changelog = bundle["events"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|event| event["event_type"] == "changelog-recorded")
        .unwrap();
    assert!(changelog.as_object_mut().unwrap().remove("body").is_some());
    refresh_bundle_checksum(&mut bundle);
    fs::write(&bundle_path, json_file_bytes(&bundle)).unwrap();

    let destination = Repo::new();
    deliver_git_objects(&source, &destination);
    destination
        .arc(&destination.root)
        .args(["replica", "bundle", "import", bundle_path.to_str().unwrap()])
        .assert()
        .failure()
        .stderr(predicates::str::contains(" is malformed"));
    assert!(!destination.root.join(".git/arc").exists());
}

#[test]
fn import_replays_combined_history_before_writing() {
    let source = Repo::new();
    let opened = stdout(
        source
            .arc(&source.root)
            .args(["begin", "move-combined", "--no-worktree"]),
    );
    let change_id = opened_change_id(&opened);
    let bundle_path = source.home.join("combined.json");
    source
        .arc(&source.root)
        .args([
            "replica",
            "bundle",
            "export",
            "move-combined",
            "--output",
            bundle_path.to_str().unwrap(),
        ])
        .assert()
        .success();
    let bundle: serde_json::Value =
        serde_json::from_slice(&fs::read(&bundle_path).unwrap()).unwrap();
    let bundled_open = bundle["events"][0].clone();
    let bundled_event_id = bundled_open["event_id"].as_str().unwrap().to_string();

    let destination = Repo::new();
    deliver_git_objects(&source, &destination);
    stdout(
        destination
            .arc(&destination.root)
            .args(["begin", "seed-store", "--no-worktree"]),
    );
    let config: serde_json::Value =
        serde_json::from_slice(&fs::read(destination.root.join(".git/arc/config.json")).unwrap())
            .unwrap();
    let mut local_open = bundled_open;
    local_open["event_id"] = serde_json::Value::String("00000000000000000000000000".into());
    local_open["repository_id"] = config["repository_id"].clone();
    let local_dir = event_dir(&destination, &change_id);
    fs::create_dir_all(&local_dir).unwrap();
    fs::write(
        local_dir.join("00000000000000000000000000.json"),
        json_file_bytes(&local_open),
    )
    .unwrap();

    destination
        .arc(&destination.root)
        .args(["replica", "bundle", "import", bundle_path.to_str().unwrap()])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "combined local and bundled known events are not replayable",
        ));
    assert!(!local_dir.join(format!("{bundled_event_id}.json")).exists());
}

#[test]
fn stale_imported_release_stage_and_snapshot_cannot_mutate_a_replacement_claim() {
    let source = Repo::new();
    let opened = stdout(source.arc(&source.root).args(["begin", "move-stale-claim"]));
    let change_id = opened_change_id(&opened);
    let worktree = source.home.join(".worktrees/repo-move-stale-claim");
    source
        .arc(&worktree)
        .env("ARC_ACTOR", "Source Executor")
        .args(["claim", "move-stale-claim"])
        .assert()
        .success();
    let initial = source.home.join("initial.json");
    source
        .arc(&source.root)
        .args([
            "replica",
            "bundle",
            "export",
            "move-stale-claim",
            "--output",
            initial.to_str().unwrap(),
        ])
        .assert()
        .success();

    let destination = Repo::new();
    deliver_git_objects(&source, &destination);
    destination
        .arc(&destination.root)
        .args(["replica", "bundle", "import", initial.to_str().unwrap()])
        .assert()
        .success();
    destination
        .arc(&destination.root)
        .env("ARC_SESSION", "lead")
        .args(["claim", "--release", "move-stale-claim"])
        .assert()
        .success();
    destination
        .arc(&destination.root)
        .env("ARC_ACTOR", "Replacement Executor")
        .env("ARC_SESSION", "replacement-session")
        .args(["claim", "move-stale-claim"])
        .assert()
        .success();
    let replacement: serde_json::Value = serde_json::from_str(&stdout(
        destination
            .arc(&destination.root)
            .args(["status", "move-stale-claim"]),
    ))
    .unwrap();
    let replacement_claim_id = replacement["claim"]["claim_id"].clone();

    thread::sleep(Duration::from_millis(5));
    source
        .arc(&worktree)
        .env("ARC_ACTOR", "Source Executor")
        .args(["stage", "move-stale-claim", "started"])
        .assert()
        .success();
    source.commit(
        &worktree,
        "stale.txt",
        "source snapshot\n",
        "test: snapshot source claim",
    );
    source
        .arc(&worktree)
        .args(["snapshot", "move-stale-claim", "--solo"])
        .assert()
        .success();
    source
        .arc(&source.root)
        .env("ARC_SESSION", "source-lead")
        .args(["claim", "--release", "move-stale-claim"])
        .assert()
        .success();
    let updated = source.home.join("updated.json");
    source
        .arc(&source.root)
        .args([
            "replica",
            "bundle",
            "export",
            "move-stale-claim",
            "--output",
            updated.to_str().unwrap(),
        ])
        .assert()
        .success();

    deliver_git_objects(&source, &destination);
    destination
        .arc(&destination.root)
        .args(["replica", "bundle", "import", updated.to_str().unwrap()])
        .assert()
        .success();
    let status: serde_json::Value = serde_json::from_str(&stdout(
        destination
            .arc(&destination.root)
            .args(["status", "move-stale-claim"]),
    ))
    .unwrap();
    assert_eq!(status["claim"]["claim_id"], replacement_claim_id);
    assert_eq!(status["claim"]["owner"]["actor"], "Replacement Executor");
    assert_eq!(status["claim"]["stage"], "launch");
    assert!(status["claim"]["snapshot_author"].is_null());

    let state: serde_json::Value = serde_json::from_str(&stdout(
        destination
            .arc(&destination.root)
            .args(["show", &change_id, "--json"]),
    ))
    .unwrap();
    let patchset = state["patchsets"].as_array().unwrap().last().unwrap();
    assert_eq!(patchset["claim_actor"], "Source Executor");
    assert_ne!(patchset["claim_id"], replacement_claim_id);
}

#[test]
fn import_dry_run_into_fresh_repo_writes_nothing() {
    let source = Repo::new();
    change_with_patchset(&source, "move-p");
    let bundle = source.home.join("bundle.json");
    source
        .arc(&source.root)
        .args([
            "replica",
            "bundle",
            "export",
            "move-p",
            "--output",
            bundle.to_str().unwrap(),
        ])
        .assert()
        .success();
    let event_count = serde_json::from_slice::<serde_json::Value>(&fs::read(&bundle).unwrap())
        .unwrap()["event_count"]
        .as_u64()
        .unwrap();

    let destination = Repo::new();
    deliver_git_objects(&source, &destination);
    destination
        .arc(&destination.root)
        .args([
            "replica",
            "bundle",
            "import",
            bundle.to_str().unwrap(),
            "--dry-run",
        ])
        .assert()
        .success()
        .stdout(predicates::str::contains(format!(
            "summary: new={event_count} skipped=0 conflicts=0"
        )))
        .stdout(predicates::str::contains(
            "dry-run: no events or refs written",
        ));
    assert!(!destination.root.join(".git/arc").exists());
}

#[test]
fn import_restores_patchset_retention_refs() {
    let repo = Repo::new();
    let (change_id, _, head) = change_with_patchset(&repo, "move-k");
    let bundle = repo.home.join("bundle.json");
    repo.arc(&repo.root)
        .args([
            "replica",
            "bundle",
            "export",
            "move-k",
            "--output",
            bundle.to_str().unwrap(),
        ])
        .assert()
        .success();
    let change_dir = repo.root.join(".git/arc/changes").join(&change_id);
    fs::remove_dir_all(change_dir).unwrap();
    let retention_ref = format!("refs/arc/keep/{change_id}/ps-01");
    git(&repo.root, &["update-ref", "-d", &retention_ref]);

    repo.arc(&repo.root)
        .args(["replica", "bundle", "import", bundle.to_str().unwrap()])
        .assert()
        .success();
    assert_eq!(git_out(&repo.root, &["rev-parse", &retention_ref]), head);
}

#[test]
fn import_preserves_unknown_event_bytes() {
    let source = Repo::new();
    let out = stdout(
        source
            .arc(&source.root)
            .args(["begin", "move-u", "--no-worktree"]),
    );
    let change_id = out
        .lines()
        .find_map(|line| line.strip_prefix("change: "))
        .unwrap();
    let config: serde_json::Value =
        serde_json::from_slice(&fs::read(source.root.join(".git/arc/config.json")).unwrap())
            .unwrap();
    let event_id = "ZZZZZZZZZZZZZZZZZZZZZZZZZZ";
    // A complete envelope with an unrecognized tag pins the opaque side of the
    // classifier partition while remaining readable by typed consumers.
    let unknown = serde_json::json!({
        "schema_version": 1,
        "event_id": event_id,
        "repository_id": config["repository_id"],
        "change_id": change_id,
        "actor": "future-agent",
        "created_at": "2026-07-16T00:00:00Z",
        "event_type": "future-thing",
        "future_payload": {"kept": [1, 2, 3], "nested": true}
    });
    let source_event = source
        .root
        .join(".git/arc/changes")
        .join(change_id)
        .join("events")
        .join(format!("{event_id}.json"));
    let unknown_bytes = json_file_bytes(&unknown);
    fs::write(&source_event, &unknown_bytes).unwrap();
    let bundle = source.home.join("bundle.json");
    source
        .arc(&source.root)
        .args([
            "replica",
            "bundle",
            "export",
            "move-u",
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
        .success()
        .stdout(predicates::str::contains(format!(
            "unknown event type: {event_id} future-thing"
        )));
    let records: Vec<_> = fs::read_dir(destination.root.join(".git/arc/imports"))
        .unwrap()
        .map(|entry| {
            serde_json::from_slice::<serde_json::Value>(&fs::read(entry.unwrap().path()).unwrap())
                .unwrap()
        })
        .collect();
    assert!(records
        .iter()
        .any(|batch| batch["events"].as_array().unwrap().contains(&unknown)));

    let streamed = stdout(destination.arc(&destination.root).args([
        "events",
        "--change",
        "move-u",
        "--type",
        "future-thing",
    ]));
    let streamed: serde_json::Value = serde_json::from_str(streamed.trim()).unwrap();
    assert_eq!(streamed, unknown);
}

#[test]
fn export_import_roundtrips_message_events() {
    let source = Repo::new();
    change_with_patchset(&source, "msg-move");
    source
        .arc(&source.root)
        .args([
            "message",
            "msg-move",
            "--type",
            "status",
            "--summary",
            "portable announcement",
            "--json",
            "{\"k\":\"v\"}",
        ])
        .assert()
        .success();
    let bundle = source.home.join("bundle.json");
    source
        .arc(&source.root)
        .args([
            "replica",
            "bundle",
            "export",
            "msg-move",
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
    let roundtrip = destination.home.join("roundtrip.json");
    destination
        .arc(&destination.root)
        .args([
            "replica",
            "bundle",
            "export",
            "msg-move",
            "--output",
            roundtrip.to_str().unwrap(),
        ])
        .assert()
        .success();
    assert_same_exported_history(fs::read(&bundle).unwrap(), fs::read(&roundtrip).unwrap());

    let messages = json_stdout(
        destination
            .arc(&destination.root)
            .args(["message", "--list", "--json"]),
    );
    let messages = messages.as_array().unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0]["summary"], "portable announcement");
    assert_eq!(messages[0]["metadata"]["k"], "v");
}

#[test]
fn export_import_preserves_plan_links_on_every_brief_version() {
    let source = Repo::new();
    let base_revision = source.head(&source.root);
    stdout(
        source
            .arc(&source.root)
            .args(["begin", "brief-bundle", "--no-worktree"]),
    );
    let mut plans = Vec::new();
    for topic in ["portable-first", "portable-second"] {
        let path = stdout(
            source
                .arc(&source.root)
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
        plans.push(
            Path::new(path.trim())
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
        );
    }
    for (index, (plan_ref, plan_slice, body)) in [
        (&plans[0], "first-slice", "first contract\n"),
        (&plans[1], "second-slice", "second contract\n"),
    ]
    .into_iter()
    .enumerate()
    {
        let first = index == 0;
        source
            .arc(&source.root)
            .args([
                "brief",
                "brief-bundle",
                "--body-file",
                "-",
                "--plan-ref",
                plan_ref,
                "--plan-slice",
                plan_slice,
            ])
            .args(if first {
                vec![]
            } else {
                vec!["--cause-note", "fixture revision"]
            })
            .write_stdin(body)
            .assert()
            .success();
    }

    let bundle = source.home.join("brief-bundle.json");
    source
        .arc(&source.root)
        .args([
            "replica",
            "bundle",
            "export",
            "brief-bundle",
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
    for (version, plan_ref, plan_slice, body) in [
        (1, &plans[0], "first-slice", "first contract\n"),
        (2, &plans[1], "second-slice", "second contract\n"),
    ] {
        destination
            .arc(&destination.root)
            .args(["brief", "brief-bundle", "--version", &version.to_string()])
            .assert()
            .success()
            .stdout(predicates::str::starts_with(format!("base-revision: {base_revision}\nplan-ref: {plan_ref}\nplan-slice: {plan_slice}\n"))
                .and(predicates::str::contains("plan-sha256:"))
                .and(predicates::str::ends_with(body)));
        let args = [
            "brief",
            "brief-bundle",
            "--version",
            &version.to_string(),
            "--json",
        ];
        assert_eq!(
            json_stdout(source.arc(&source.root).args(args)),
            json_stdout(destination.arc(&destination.root).args(args))
        );
    }
}

fn bundle_events(path: &Path) -> Vec<serde_json::Value> {
    let value: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    value["events"].as_array().unwrap().clone()
}

fn bundle_checksum(events: &[serde_json::Value]) -> String {
    let mut digest = Sha256::new();
    for event in events {
        digest.update(serde_json::to_vec(event).unwrap());
        digest.update(b"\n");
    }
    hex::encode(digest.finalize())
}

fn event_files(repo: &Repo, change_id: &str) -> Vec<(String, Vec<u8>)> {
    let mut files = fs::read_dir(event_dir(repo, change_id))
        .into_iter()
        .flatten()
        .map(|entry| {
            let entry = entry.unwrap();
            (
                entry.file_name().to_string_lossy().to_string(),
                fs::read(entry.path()).unwrap(),
            )
        })
        .collect::<Vec<_>>();
    let imports = repo.root.join(".git/arc/imports");
    if imports.is_dir() {
        for entry in fs::read_dir(imports).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_none_or(|extension| extension != "json") {
                continue;
            }
            let batch: serde_json::Value =
                serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
            if batch["change_id"].as_str() == Some(change_id) {
                for event in batch["events"].as_array().unwrap() {
                    files.push((
                        format!("{}.json", event["event_id"].as_str().unwrap()),
                        json_file_bytes(event),
                    ));
                }
            }
        }
    }
    files.sort();
    files
}

/// A delta bundle carries the suffix after a prefix the receiver already
/// holds. Its own checksum covers that prefix and the suffix together, so the
/// receiver can verify both halves without the prefix travelling again.
#[test]
fn a_delta_bundle_extends_a_verified_prefix() {
    let source = Repo::new();
    let recipient = Repo::new();
    let (change_id, worktree, _head) = change_with_patchset(&source, "delta");
    let full = source.home.join("delta-full.json");
    let reported = stdout(source.arc(&source.root).args([
        "replica",
        "bundle",
        "export",
        &change_id,
        "--output",
        full.to_str().unwrap(),
    ]));
    let token = reported
        .lines()
        .find_map(|line| line.strip_prefix("sha256: "))
        .unwrap()
        .to_string();
    let prefix_events = bundle_events(&full).len();
    deliver_git_objects(&source, &recipient);
    recipient
        .arc(&recipient.root)
        .args(["replica", "bundle", "import", full.to_str().unwrap()])
        .assert()
        .success();
    let prefix_only = event_files(&recipient, &change_id);

    source.commit(&worktree, "delta-more.txt", "more\n", "feat: delta more");
    stdout(source.arc(&worktree).args(["snapshot", "delta"]));
    let delta = source.home.join("delta-suffix.json");
    let reported = stdout(source.arc(&source.root).args([
        "replica",
        "bundle",
        "export",
        &change_id,
        "--since",
        &token,
        "--output",
        delta.to_str().unwrap(),
    ]));
    assert!(
        reported.contains(&format!("prefix: {token} ({prefix_events} events)")),
        "{reported}"
    );
    let value: serde_json::Value = serde_json::from_slice(&fs::read(&delta).unwrap()).unwrap();
    assert_eq!(value["schema"], "arc-bundle/6", "{value}");
    assert_eq!(value["since"]["sha256"], token.as_str(), "{value}");
    assert_eq!(
        value["since"]["event_count"].as_u64(),
        Some(prefix_events as u64),
        "{value}"
    );
    let suffix = bundle_events(&delta);
    assert!(!suffix.is_empty());
    assert_ne!(
        value["events_sha256"].as_str().unwrap(),
        bundle_checksum(&suffix),
        "a suffix bundle's checksum covers the history it extends"
    );

    deliver_git_objects(&source, &recipient);
    let preview = stdout(recipient.arc(&recipient.root).args([
        "replica",
        "bundle",
        "import",
        delta.to_str().unwrap(),
        "--dry-run",
    ]));
    assert!(
        preview.contains(&format!(
            "prefix: {token} ({prefix_events} events verified)"
        )),
        "{preview}"
    );
    recipient
        .arc(&recipient.root)
        .args(["replica", "bundle", "import", delta.to_str().unwrap()])
        .assert()
        .success();

    // The delta-imported store holds what a full import of the same history
    // would have produced.
    let full_after = source.home.join("delta-full-after.json");
    source
        .arc(&source.root)
        .args([
            "replica",
            "bundle",
            "export",
            &change_id,
            "--output",
            full_after.to_str().unwrap(),
        ])
        .assert()
        .success();
    let other = Repo::new();
    deliver_git_objects(&source, &other);
    other
        .arc(&other.root)
        .args(["replica", "bundle", "import", full_after.to_str().unwrap()])
        .assert()
        .success();
    assert_eq!(
        event_files(&recipient, &change_id),
        event_files(&other, &change_id)
    );
    assert_ne!(prefix_only, event_files(&recipient, &change_id));

    // Re-importing the same suffix changes nothing.
    let after = event_files(&recipient, &change_id);
    let again = stdout(recipient.arc(&recipient.root).args([
        "replica",
        "bundle",
        "import",
        delta.to_str().unwrap(),
    ]));
    assert!(again.contains("summary: new=0"), "{again}");
    assert_eq!(event_files(&recipient, &change_id), after);

    // A receiver already at the end has nothing to extend: the checksum of
    // the current history names it, and no events follow.
    let current = value["events_sha256"].as_str().unwrap();
    let empty = source.home.join("empty.json");
    source
        .arc(&source.root)
        .args([
            "replica",
            "bundle",
            "export",
            &change_id,
            "--since",
            current,
            "--output",
            empty.to_str().unwrap(),
        ])
        .assert()
        .code(1)
        .stderr(predicates::str::contains("nothing to export"));
    assert!(!empty.exists());
}

/// A suffix means nothing without the prefix it extends: an export names a
/// checksum no prefix produces, a receiver missing the prefix refuses the
/// import, and a tampered suffix is caught against the prefix it claims.
#[test]
fn a_suffix_over_an_unheld_prefix_is_refused() {
    let source = Repo::new();
    let (change_id, worktree, _head) = change_with_patchset(&source, "wrong-prefix");
    let bogus = source.home.join("bogus.json");
    source
        .arc(&source.root)
        .args([
            "replica",
            "bundle",
            "export",
            &change_id,
            "--since",
            &"0".repeat(64),
            "--output",
            bogus.to_str().unwrap(),
        ])
        .assert()
        .code(1)
        .stderr(predicates::str::contains("no prefix"));
    assert!(!bogus.exists());

    let full = source.home.join("wrong-full.json");
    let reported = stdout(source.arc(&source.root).args([
        "replica",
        "bundle",
        "export",
        &change_id,
        "--output",
        full.to_str().unwrap(),
    ]));
    let token = reported
        .lines()
        .find_map(|line| line.strip_prefix("sha256: "))
        .unwrap()
        .to_string();
    let prefix_events = bundle_events(&full).len();
    source.commit(&worktree, "wrong-more.txt", "more\n", "feat: wrong more");
    stdout(source.arc(&worktree).args(["snapshot", "wrong-prefix"]));
    let delta = source.home.join("wrong-suffix.json");
    source
        .arc(&source.root)
        .args([
            "replica",
            "bundle",
            "export",
            &change_id,
            "--since",
            &token,
            "--output",
            delta.to_str().unwrap(),
        ])
        .assert()
        .success();
    let delta_value: serde_json::Value =
        serde_json::from_slice(&fs::read(&delta).unwrap()).unwrap();
    assert_eq!(
        delta_value["since"]["event_count"].as_u64(),
        Some(prefix_events as u64),
        "{delta_value}"
    );

    let fresh = Repo::new();
    deliver_git_objects(&source, &fresh);
    fresh
        .arc(&fresh.root)
        .args(["replica", "bundle", "import", delta.to_str().unwrap()])
        .assert()
        .code(1)
        .stderr(predicates::str::contains("nothing was imported"));
    assert!(!event_dir(&fresh, &change_id).exists());

    let holder = Repo::new();
    deliver_git_objects(&source, &holder);
    holder
        .arc(&holder.root)
        .args(["replica", "bundle", "import", full.to_str().unwrap()])
        .assert()
        .success();
    let before = event_files(&holder, &change_id);
    let mut value: serde_json::Value = serde_json::from_slice(&fs::read(&delta).unwrap()).unwrap();
    value["events"][0]["actor"] = serde_json::json!("tampered");
    fs::write(&delta, json_file_bytes(&value)).unwrap();
    holder
        .arc(&holder.root)
        .args(["replica", "bundle", "import", delta.to_str().unwrap()])
        .assert()
        .code(1)
        .stderr(predicates::str::contains("does not cover prefix"));
    assert_eq!(event_files(&holder, &change_id), before);
}

#[test]
fn importing_previous_bundles_preserves_absent_model_provenance() {
    let source = Repo::new();
    let opened = stdout(
        source
            .arc(&source.root)
            .env("ARC_MODEL", "legacy-model#low")
            .args(["begin", "legacy-model", "--no-worktree"]),
    );
    let change = opened_change_id(&opened);
    let mut fixture = json_stdout(
        source
            .arc(&source.root)
            .args(["replica", "bundle", "export", &change, "--output", "-"]),
    );
    fixture.as_object_mut().unwrap().remove("objects");
    fixture["store_format"] = serde_json::json!(6);
    for event in fixture["events"].as_array_mut().unwrap() {
        event["schema_version"] = serde_json::json!(6);
        let object = event.as_object_mut().unwrap();
        object.remove("model_source");
        object.remove("model_observation");
        object.remove("model_disagreement");
    }
    fixture["events_sha256"] =
        serde_json::json!(bundle_checksum(fixture["events"].as_array().unwrap()));
    for schema in ["arc-bundle/6", "arc-bundle/5"] {
        let recipient = Repo::new();
        fixture["schema"] = serde_json::json!(schema);
        let path = source.home.join("legacy-bundle.json");
        fs::write(&path, serde_json::to_vec(&fixture).unwrap()).unwrap();
        recipient
            .arc(&recipient.root)
            .args(["replica", "bundle", "import", path.to_str().unwrap()])
            .assert()
            .success();
        let state = json_stdout(
            recipient
                .arc(&recipient.root)
                .args(["show", &change, "--json"]),
        );
        assert_eq!(state["opened_model"], "legacy-model#low");
        assert_eq!(state["model_attributions"], serde_json::json!({}));
        let exported = json_stdout(
            recipient
                .arc(&recipient.root)
                .args(["replica", "bundle", "export", &change, "--output", "-"]),
        );
        assert_eq!(exported["schema"], "arc-bundle/6");
        assert_eq!(exported["events"], fixture["events"]);
    }
}

#[test]
fn export_objects_include_against_evidence_and_retained_trees() {
    let repo = Repo::new();
    repo.declare_gates_locally("[gates.build]\ncommand = 'true'\n");
    stdout(repo.arc(&repo.root).args(["begin", "closure"]));
    let worktree = repo.home.join(".worktrees/repo-closure");
    repo.commit(&worktree, "work.txt", "work\n", "test: work");
    stdout(repo.arc(&worktree).args(["snapshot", "closure"]));
    repo.commit(&repo.root, "target.txt", "target\n", "test: target");
    fs::write(worktree.join("dirty.txt"), "uncommitted\n").unwrap();
    stdout(repo.arc(&worktree).args(["verify", "closure", "--all"]));
    stdout(
        repo.arc(&worktree)
            .args(["verify", "closure", "--against", "master"]),
    );
    let objects_path = repo.home.join("objects.json");
    let bundle = json_stdout(repo.arc(&worktree).args([
        "replica",
        "bundle",
        "export",
        "closure",
        "--output",
        "-",
        "--objects-json",
        objects_path.to_str().unwrap(),
    ]));
    let objects = bundle["objects"].as_array().unwrap();
    let standalone: serde_json::Value =
        serde_json::from_slice(&fs::read(objects_path).unwrap()).unwrap();
    assert_eq!(standalone["schema"], "arc-bundle-objects/1");
    assert_eq!(standalone["objects"], bundle["objects"]);
    for event in bundle["events"].as_array().unwrap() {
        if event["event_type"] == "patchset-added" {
            for (field, role) in [("base", "patchset-base"), ("head", "patchset-head")] {
                assert!(objects.contains(&serde_json::json!({"oid": event[field], "role": role})));
            }
        }
        if event["event_type"] == "verification-recorded" {
            for field in ["tree", "tested_tree"] {
                assert!(objects
                    .contains(&serde_json::json!({"oid": event[field], "role": "evaluated-tree"})));
            }
            if event["against_target"].is_string() {
                assert!(objects.contains(
                    &serde_json::json!({"oid": event["revision"], "role": "synthesized-merge"})
                ));
            }
            let name = format!(
                "refs/arc/tree/{}/{}",
                bundle["change_id"].as_str().unwrap(),
                event["event_id"].as_str().unwrap()
            );
            let retained = git_out(&repo.root, &["rev-parse", &name]);
            assert!(
                objects.contains(&serde_json::json!({"oid": retained, "role": "retention-commit"}))
            );
        }
    }
    let path = repo.home.join("closure.json");
    fs::write(&path, serde_json::to_vec(&bundle).unwrap()).unwrap();
    let recipient = Repo::new();
    recipient
        .arc(&recipient.root)
        .args(["replica", "bundle", "import", path.to_str().unwrap()])
        .assert()
        .failure()
        .stderr(predicates::str::contains("evaluated-tree"))
        .stderr(predicates::str::contains("synthesized-merge"));
    deliver_git_objects(&repo, &recipient);
    stdout(recipient.arc(&recipient.root).args([
        "replica",
        "bundle",
        "import",
        path.to_str().unwrap(),
    ]));
}

#[test]
fn import_objects_refuses_missing_before_writing_and_allows_provenance_only() {
    let source = Repo::new();
    stdout(
        source
            .arc(&source.root)
            .args(["begin", "missing-closure", "--no-worktree"]),
    );
    let mut bundle = json_stdout(source.arc(&source.root).args([
        "replica",
        "bundle",
        "export",
        "missing-closure",
        "--output",
        "-",
    ]));
    let oid = "0123456789012345678901234567890123456789";
    bundle["objects"] = serde_json::json!([{ "oid": oid, "role": "evaluated-tree" }]);
    let path = source.home.join("missing.json");
    fs::write(&path, serde_json::to_vec(&bundle).unwrap()).unwrap();
    let recipient = Repo::new();
    for extra in [None, Some("--dry-run")] {
        let mut command = recipient.arc(&recipient.root);
        command.args(["replica", "bundle", "import", path.to_str().unwrap()]);
        if let Some(extra) = extra {
            command.arg(extra);
        }
        let output = command.assert().failure().get_output().clone();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            text.contains(oid) && text.contains("evaluated-tree"),
            "{text}"
        );
        assert!(!recipient.root.join(".git/arc").exists());
    }
    let text = stdout(recipient.arc(&recipient.root).args([
        "replica",
        "bundle",
        "import",
        path.to_str().unwrap(),
        "--provenance-only",
    ]));
    assert!(
        text.contains(oid) && text.contains("evaluated-tree"),
        "{text}"
    );
    stdout(
        recipient
            .arc(&recipient.root)
            .args(["show", "missing-closure"]),
    );
}

fn partial_clone_import_checks_are_local(dry_run: bool, provenance_only: bool, legacy: bool) {
    fn files_under(root: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
        let mut files = std::collections::BTreeMap::new();
        for entry in fs::read_dir(root).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                files.extend(files_under(&path));
            } else {
                files.insert(path.clone(), fs::read(path).unwrap());
            }
        }
        files
    }

    let source = Repo::new();
    stdout(
        source
            .arc(&source.root)
            .args(["begin", "promised", "--no-worktree"]),
    );
    git(&source.root, &["config", "uploadpack.allowFilter", "true"]);
    let recipient = Repo::new();
    let clone = recipient.home.join("partial");
    git(
        &recipient.root,
        &[
            "clone",
            "--filter=blob:none",
            "--no-checkout",
            &format!("file://{}", source.root.display()),
            clone.to_str().unwrap(),
        ],
    );
    assert_eq!(
        git_out(&clone, &["config", "remote.origin.promisor"]),
        "true"
    );
    source.commit(
        &source.root,
        "remote.txt",
        "promised content\n",
        "test: remote content",
    );
    stdout(source.arc(&source.root).args(["snapshot", "promised"]));
    let blob = git_out(&source.root, &["rev-parse", "HEAD:README.md"]);
    let head = source.head(&source.root);
    for oid in [&blob, &head] {
        assert!(!Command::new("git")
            .env("GIT_NO_LAZY_FETCH", "1")
            .current_dir(&clone)
            .args(["cat-file", "-e", oid])
            .output()
            .unwrap()
            .status
            .success());
        git(&source.root, &["cat-file", "-e", oid]);
    }
    let contact = recipient.home.join("promisor-contact");
    let upload_pack = recipient.home.join("upload-pack.sh");
    fs::write(
        &upload_pack,
        "printf contacted > \"$ARC_TEST_PROMISOR_CONTACT\"\nexec git-upload-pack \"$@\"\n",
    )
    .unwrap();
    git(
        &clone,
        &[
            "config",
            "remote.origin.uploadpack",
            &format!("sh {}", upload_pack.display()),
        ],
    );
    let mut bundle = json_stdout(
        source
            .arc(&source.root)
            .args(["replica", "bundle", "export", "promised", "--output", "-"]),
    );
    if legacy {
        bundle.as_object_mut().unwrap().remove("objects");
    } else {
        bundle["objects"] = serde_json::json!([{ "oid": blob, "role": "cited-blob" }]);
    }
    let path = recipient.home.join("promised.json");
    fs::write(&path, serde_json::to_vec(&bundle).unwrap()).unwrap();
    let before = files_under(&clone.join(".git"));
    let mut command = recipient.arc(&clone);
    command
        .args(["replica", "bundle", "import", path.to_str().unwrap()])
        .env("GIT_NO_LAZY_FETCH", "0")
        .env("ARC_TEST_PROMISOR_CONTACT", &contact);
    if dry_run {
        command.arg("--dry-run");
    }
    if provenance_only {
        command.arg("--provenance-only");
    }
    let output = command.output().unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!contact.exists(), "promisor was contacted: {text}");
    assert_eq!(
        files_under(&clone.join(".git")),
        before,
        "import wrote Git files: {text}"
    );
    assert!(!clone.join(".git/arc").exists());
    if legacy || provenance_only {
        assert!(output.status.success(), "{text}");
        assert!(text.contains(&head), "{text}");
    } else {
        assert!(!output.status.success(), "{text}");
        assert!(
            text.contains("missing bundled Git objects")
                && text.contains(&blob)
                && text.contains("cited-blob"),
            "{text}"
        );
    }
    // The fixture's promisor can actually serve the missing object.
    let fetched = Command::new("git")
        .current_dir(&clone)
        .env_remove("GIT_NO_LAZY_FETCH")
        .env("ARC_TEST_PROMISOR_CONTACT", &contact)
        .args(["cat-file", "-e", &blob])
        .output()
        .unwrap();
    assert!(
        fetched.status.success(),
        "{}",
        String::from_utf8_lossy(&fetched.stderr)
    );
    assert!(contact.exists());
}

#[test]
fn import_objects_partial_clone_refuses_without_fetching() {
    partial_clone_import_checks_are_local(false, false, false);
}

#[test]
fn import_objects_partial_clone_dry_run_refuses_without_fetching() {
    partial_clone_import_checks_are_local(true, false, false);
}

#[test]
fn import_objects_partial_clone_provenance_dry_run_never_fetches() {
    partial_clone_import_checks_are_local(true, true, false);
}

#[test]
fn import_objects_partial_clone_advisory_dry_run_never_fetches() {
    partial_clone_import_checks_are_local(true, false, true);
}

#[test]
fn delta_export_objects_only_describe_exported_events() {
    let repo = Repo::new();
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "delta-closure", "--no-worktree"]),
    );
    stdout(repo.arc(&repo.root).args(["snapshot", "delta-closure"]));
    let prefix = json_stdout(repo.arc(&repo.root).args([
        "replica",
        "bundle",
        "export",
        "delta-closure",
        "--output",
        "-",
    ]));
    stdout(repo.arc(&repo.root).args([
        "rounds",
        "comment",
        "delta-closure",
        "--body",
        "suffix without Git objects",
    ]));
    let delta = json_stdout(repo.arc(&repo.root).args([
        "replica",
        "bundle",
        "export",
        "delta-closure",
        "--output",
        "-",
        "--since",
        prefix["events_sha256"].as_str().unwrap(),
    ]));
    assert_eq!(delta["objects"], serde_json::json!([]));
}

#[test]
fn delta_export_objects_include_only_the_suffix_patchset() {
    let repo = Repo::new();
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "delta-patchsets", "--no-worktree"]),
    );
    repo.commit(&repo.root, "work.txt", "first\n", "test: first head");
    stdout(repo.arc(&repo.root).args(["snapshot", "delta-patchsets"]));
    let first_head = repo.head(&repo.root);
    let prefix = json_stdout(repo.arc(&repo.root).args([
        "replica",
        "bundle",
        "export",
        "delta-patchsets",
        "--output",
        "-",
    ]));
    repo.commit(&repo.root, "work.txt", "second\n", "test: second head");
    stdout(repo.arc(&repo.root).args(["snapshot", "delta-patchsets"]));
    let delta = json_stdout(repo.arc(&repo.root).args([
        "replica",
        "bundle",
        "export",
        "delta-patchsets",
        "--output",
        "-",
        "--since",
        prefix["events_sha256"].as_str().unwrap(),
    ]));
    let objects = delta["objects"].as_array().unwrap();
    assert!(objects
        .iter()
        .all(|object| ["patchset-base", "patchset-head", "cited-commit"]
            .iter()
            .any(|role| object["role"] == *role)));
    assert!(objects
        .contains(&serde_json::json!({"oid": repo.head(&repo.root), "role": "patchset-head"})));
    assert!(!objects.iter().any(|object| object["oid"] == first_head));
    let patchset = delta["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|event| event["event_type"] == "patchset-added")
        .unwrap();
    assert!(
        objects.contains(&serde_json::json!({"oid": patchset["base"], "role": "patchset-base"}))
    );
}

#[test]
fn export_objects_label_disposition_commits() {
    let repo = Repo::new();
    let opened =
        stdout(
            repo.arc(&repo.root)
                .args(["begin", "disposition-closure", "--no-worktree"]),
        );
    let change = opened_change_id(&opened);
    stdout(repo.arc(&repo.root).args([
        "rounds",
        "finding",
        "disposition-closure",
        "--summary",
        "fixture finding",
    ]));
    stdout(repo.arc(&repo.root).args([
        "rounds",
        "comment",
        "disposition-closure",
        "--body",
        "fixture envelope",
    ]));
    let files = event_files(&repo, &change);
    let finding: serde_json::Value = serde_json::from_slice(&files[1].1).unwrap();
    let (name, bytes) = files.last().unwrap();
    let mut disposition: serde_json::Value = serde_json::from_slice(bytes).unwrap();
    disposition["event_type"] = serde_json::json!("disposition-recorded");
    disposition["finding_id"] = finding["finding_id"].clone();
    disposition["status"] = serde_json::json!("resolved");
    disposition["commit"] = serde_json::json!(repo.head(&repo.root));
    fs::write(
        event_dir(&repo, &change).join(name),
        serde_json::to_vec(&disposition).unwrap(),
    )
    .unwrap();
    let bundle = json_stdout(repo.arc(&repo.root).args([
        "replica",
        "bundle",
        "export",
        "disposition-closure",
        "--output",
        "-",
    ]));
    assert!(bundle["objects"].as_array().unwrap().contains(
        &serde_json::json!({"oid": repo.head(&repo.root), "role": "disposition-commit"})
    ));
}

fn assert_same_exported_history(left: Vec<u8>, right: Vec<u8>) {
    let mut left: serde_json::Value = serde_json::from_slice(&left).unwrap();
    let mut right: serde_json::Value = serde_json::from_slice(&right).unwrap();
    left.as_object_mut().unwrap().remove("source_replica_id");
    left.as_object_mut().unwrap().remove("store_format");
    right.as_object_mut().unwrap().remove("source_replica_id");
    right.as_object_mut().unwrap().remove("store_format");
    assert_eq!(left, right);
}

#[test]
fn final_round_max_lines_stamps_store_format_16_only_when_persisted() {
    let read_schema = |repo: &Repo| -> u64 {
        let cfg: serde_json::Value =
            serde_json::from_slice(&fs::read(repo.root.join(".git/arc/config.json")).unwrap())
                .unwrap();
        cfg["schema_version"].as_u64().unwrap()
    };

    // Plain change (no final_round_max_lines) keeps store format below 16 on both
    // source and import receiver.
    let plain = Repo::new();
    let plain_id = opened_change_id(&stdout(plain.arc(&plain.root).args([
        "begin",
        "plain-fmt",
        "--no-worktree",
    ])));
    assert!(read_schema(&plain) < 16, "plain={}", read_schema(&plain));
    let plain_bundle = plain.home.join("plain.json");
    stdout(plain.arc(&plain.root).args([
        "replica",
        "bundle",
        "export",
        &plain_id,
        "--output",
        plain_bundle.to_str().unwrap(),
    ]));
    let plain_recv = Repo::new();
    deliver_git_objects(&plain, &plain_recv);
    stdout(plain_recv.arc(&plain_recv.root).args([
        "replica",
        "bundle",
        "import",
        plain_bundle.to_str().unwrap(),
    ]));
    assert!(
        read_schema(&plain_recv) < 16,
        "plain_recv={}",
        read_schema(&plain_recv)
    );

    // Local `begin --final-round-max-lines` stamps 16 locally and on import.
    let src_open = Repo::new();
    let open_id = opened_change_id(&stdout(src_open.arc(&src_open.root).args([
        "begin",
        "open-fmt16",
        "--no-worktree",
        "--final-round-max-lines",
        "20",
    ])));
    assert_eq!(read_schema(&src_open), 16);
    let open_bundle = src_open.home.join("open16.json");
    stdout(src_open.arc(&src_open.root).args([
        "replica",
        "bundle",
        "export",
        &open_id,
        "--output",
        open_bundle.to_str().unwrap(),
    ]));
    let recv_open = Repo::new();
    deliver_git_objects(&src_open, &recv_open);
    stdout(recv_open.arc(&recv_open.root).args([
        "replica",
        "bundle",
        "import",
        open_bundle.to_str().unwrap(),
    ]));
    assert_eq!(read_schema(&recv_open), 16);

    // Local brief capturing a plan `arc-policy` `final_round_max_lines` stamps 16
    // locally and on import.
    let src_plan = Repo::new();
    let plan_path = stdout(
        src_plan
            .arc(&src_plan.root)
            .args(["journal", "plan", "fmt16-plan", "--body-file", "-"])
            .write_stdin(
                "# Plan 16\n\n```arc-policy\n[review]\nfinal_round_max_lines = 15\n```\n\nBody.\n",
            ),
    );
    let plan_file = std::path::Path::new(plan_path.lines().next().unwrap().trim())
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let plan_id = opened_change_id(&stdout(src_plan.arc(&src_plan.root).args([
        "begin",
        "plan-fmt16",
        "--no-worktree",
    ])));
    assert!(read_schema(&src_plan) < 16);
    stdout(
        src_plan
            .arc(&src_plan.root)
            .args([
                "brief",
                &plan_id,
                "--plan-ref",
                &plan_file,
                "--plan-slice",
                "s1",
                "--body-file",
                "-",
            ])
            .write_stdin("Plan brief.\n"),
    );
    assert_eq!(read_schema(&src_plan), 16);
    let plan_bundle = src_plan.home.join("plan16.json");
    stdout(src_plan.arc(&src_plan.root).args([
        "replica",
        "bundle",
        "export",
        &plan_id,
        "--output",
        plan_bundle.to_str().unwrap(),
    ]));
    let recv_plan = Repo::new();
    deliver_git_objects(&src_plan, &recv_plan);
    stdout(recv_plan.arc(&recv_plan.root).args([
        "replica",
        "bundle",
        "import",
        plan_bundle.to_str().unwrap(),
    ]));
    assert_eq!(read_schema(&recv_plan), 16);

    // Inherited milestone `milestone_final_round_max_lines` stamps 16 locally and on import.
    let src_ms = Repo::new();
    let series = stdout(src_ms.arc(&src_ms.root).args([
        "progress", "start", "ms16", "--title", "MS16", "--item", "Slice",
    ]))
    .lines()
    .next()
    .unwrap()
    .trim()
    .to_string();
    let ms = stdout(src_ms.arc(&src_ms.root).args([
        "milestone",
        "start",
        "ms16",
        "--title",
        "MS16",
        "--final-round-max-lines",
        "12",
    ]))
    .lines()
    .next()
    .unwrap()
    .trim()
    .to_string();
    stdout(
        src_ms
            .arc(&src_ms.root)
            .args(["milestone", "track", "add", &ms, &series]),
    );
    let ms_id = opened_change_id(&stdout(src_ms.arc(&src_ms.root).args([
        "begin",
        "ms-fmt16",
        "--no-worktree",
        "--item",
        &format!("{series}:i1"),
    ])));
    assert_eq!(read_schema(&src_ms), 16);
    let ms_bundle = src_ms.home.join("ms16.json");
    stdout(src_ms.arc(&src_ms.root).args([
        "replica",
        "bundle",
        "export",
        &ms_id,
        "--output",
        ms_bundle.to_str().unwrap(),
    ]));
    let recv_ms = Repo::new();
    deliver_git_objects(&src_ms, &recv_ms);
    stdout(recv_ms.arc(&recv_ms.root).args([
        "replica",
        "bundle",
        "import",
        ms_bundle.to_str().unwrap(),
    ]));
    assert_eq!(read_schema(&recv_ms), 16);
}

/// Claim: scoped change delivery includes transitive rewrites, withdrawals,
/// required related changes (such as supersession), dispatches, and bindings
/// while omitting unrelated repository events; explicit `--scope full-repository`
/// remains distinct and `arc export --json` emits `arc-export/1`.
#[test]
fn scoped_export_includes_required_dependencies_and_excludes_unrelated_events() {
    let source = Repo::new();

    // 1. Unrelated change U with an unrelated rewrite and dispatch.
    let unrelated = opened_change_id(&stdout(source.arc(&source.root).args([
        "begin",
        "unrelated-u",
        "--no-worktree",
    ])));
    let u_base = source.head(&source.root);
    let u_tree = git_out(&source.root, &["rev-parse", &format!("{u_base}^{{tree}}")]);
    let u_c1 = git_out(
        &source.root,
        &["commit-tree", &u_tree, "-p", &u_base, "-m", "u1"],
    );
    let u_c2 = git_out(
        &source.root,
        &["commit-tree", &u_tree, "-p", &u_base, "-m", "u2"],
    );
    let u_rw = stdout(
        source
            .arc(&source.root)
            .args([
                "history",
                "rewrite",
                "--map",
                "-",
                "--reason",
                "unrelated u map",
            ])
            .write_stdin(format!("{u_c1} {u_c2}\n")),
    )
    .lines()
    .find_map(|line| line.strip_prefix("event: "))
    .unwrap()
    .trim()
    .to_string();
    let u_dispatch = stdout(source.arc(&source.root).args([
        "run",
        "dispatch",
        "--change",
        &unrelated,
        "--route",
        "implement",
        "--worktree",
        source.root.to_str().unwrap(),
    ]))
    .lines()
    .find_map(|line| line.strip_prefix("event: "))
    .unwrap()
    .trim()
    .to_string();

    // 2. Successor change S with a transitive rewrite chain (s0 -> s1 -> s2)
    // and a withdrawn rewrite (s0 -> s_bad + withdrawal).
    let successor = opened_change_id(&stdout(
        source
            .arc(&source.root)
            .args(["begin", "succ-s", "--target", "master"]),
    ));
    let succ_wt = source.home.join(".worktrees/repo-succ-s");
    source.commit(&succ_wt, "succ.txt", "succ\n", "feat: succ");
    let s0 = source.head(&succ_wt);
    stdout(source.arc(&succ_wt).args(["snapshot", &successor]));
    let s_tree = git_out(&source.root, &["rev-parse", &format!("{s0}^{{tree}}")]);
    let s_parent = git_out(&source.root, &["rev-parse", &format!("{s0}^")]);
    let s1 = git_out(
        &source.root,
        &["commit-tree", &s_tree, "-p", &s_parent, "-m", "s1"],
    );
    let s2 = git_out(
        &source.root,
        &["commit-tree", &s_tree, "-p", &s_parent, "-m", "s2"],
    );
    let s_bad = git_out(
        &source.root,
        &["commit-tree", &s_tree, "-p", &s_parent, "-m", "s-bad"],
    );
    git(&source.root, &["update-ref", "refs/test/s1", &s1]);
    git(&source.root, &["update-ref", "refs/test/s2", &s2]);
    git(&source.root, &["update-ref", "refs/test/s-bad", &s_bad]);
    let rw_bad = stdout(
        source
            .arc(&source.root)
            .args(["history", "rewrite", "--map", "-", "--reason", "bad step"])
            .write_stdin(format!("{s0} {s_bad}\n")),
    )
    .lines()
    .find_map(|line| line.strip_prefix("event: "))
    .unwrap()
    .trim()
    .to_string();
    let wd_bad = stdout(source.arc(&source.root).args([
        "history",
        "withdraw",
        &rw_bad,
        "--reason",
        "retract bad step",
    ]))
    .lines()
    .find_map(|line| line.strip_prefix("event: "))
    .unwrap()
    .trim()
    .to_string();
    let rw_step1 = stdout(
        source
            .arc(&source.root)
            .args(["history", "rewrite", "--map", "-", "--reason", "step 1"])
            .write_stdin(format!("{s0} {s1}\n")),
    )
    .lines()
    .find_map(|line| line.strip_prefix("event: "))
    .unwrap()
    .trim()
    .to_string();
    let rw_step2 = stdout(
        source
            .arc(&source.root)
            .args(["history", "rewrite", "--map", "-", "--reason", "step 2"])
            .write_stdin(format!("{s1} {s2}\n")),
    )
    .lines()
    .find_map(|line| line.strip_prefix("event: "))
    .unwrap()
    .trim()
    .to_string();

    // 3. Target change T superseded by S, with its own dispatch & binding.
    let target = opened_change_id(&stdout(
        source
            .arc(&source.root)
            .args(["begin", "target-t", "--target", "master"]),
    ));
    let target_wt = source.home.join(".worktrees/repo-target-t");
    source.commit(&target_wt, "target.txt", "target\n", "feat: target");
    stdout(source.arc(&target_wt).args(["snapshot", &target]));
    stdout(
        source
            .arc(&source.root)
            .args(["close", &target, "--superseded", &successor]),
    );
    let t_dispatch = stdout(source.arc(&source.root).args([
        "run",
        "dispatch",
        "--change",
        &target,
        "--route",
        "implement",
        "--worktree",
        target_wt.to_str().unwrap(),
    ]))
    .lines()
    .find_map(|line| line.strip_prefix("event: "))
    .unwrap()
    .trim()
    .to_string();
    let t_binding = stdout(source.arc(&source.root).args([
        "run",
        "bind",
        &t_dispatch,
        "--executor-harness",
        "codex",
        "--executor-session",
        "sess-t",
    ]))
    .lines()
    .find_map(|line| line.strip_prefix("event: "))
    .unwrap()
    .trim()
    .to_string();

    // Export T with default scoped delivery (`change-closure`).
    let bundle_path = source.home.join("target-scoped.json");
    let objects_path = source.home.join("target-objects.json");
    let summary = json_stdout(source.arc(&source.root).args([
        "replica",
        "bundle",
        "export",
        &target,
        "--output",
        bundle_path.to_str().unwrap(),
        "--objects-json",
        objects_path.to_str().unwrap(),
        "--json",
    ]));
    assert_eq!(summary["schema"], "arc-export/1");
    assert_eq!(summary["scope"], "change-closure");
    assert_eq!(
        summary["inventory"]["related_change_ids"],
        serde_json::json!([successor])
    );
    let repo_ids: Vec<&str> = summary["inventory"]["repository_event_ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    for expected in [
        &rw_bad,
        &wd_bad,
        &rw_step1,
        &rw_step2,
        &t_dispatch,
        &t_binding,
    ] {
        assert!(
            repo_ids.contains(&expected.as_str()),
            "missing required dependency {expected} in {repo_ids:?}"
        );
    }
    for excluded in [&u_rw, &u_dispatch] {
        assert!(
            !repo_ids.contains(&excluded.as_str()),
            "unrelated event {excluded} leaked into scoped delivery: {repo_ids:?}"
        );
    }

    // Explicit `--scope full-repository` includes U's repository events too.
    let broad_path = source.home.join("target-full.json");
    let broad_summary = json_stdout(source.arc(&source.root).args([
        "replica",
        "bundle",
        "export",
        &target,
        "--scope",
        "full-repository",
        "--output",
        broad_path.to_str().unwrap(),
        "--json",
    ]));
    assert_eq!(broad_summary["schema"], "arc-export/1");
    assert_eq!(broad_summary["scope"], "full-repository");
    let broad_ids: Vec<&str> = broad_summary["inventory"]["repository_event_ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(broad_ids.contains(&u_rw.as_str()));
    assert!(broad_ids.contains(&u_dispatch.as_str()));

    // Import scoped bundle into a fresh receiver and verify idempotence & health.
    let receiver = Repo::new();
    deliver_git_objects(&source, &receiver);
    for _ in 0..2 {
        receiver
            .arc(&receiver.root)
            .args(["replica", "bundle", "import", bundle_path.to_str().unwrap()])
            .assert()
            .success();
    }
    receiver
        .arc(&receiver.root)
        .args(["show", &target, "--json"])
        .assert()
        .success();
    receiver
        .arc(&receiver.root)
        .args(["show", &successor, "--json"])
        .assert()
        .success();
    let doctor = json_stdout(receiver.arc(&receiver.root).args(["doctor", "--json"]));
    assert_eq!(doctor["problems"], serde_json::json!([]), "{doctor}");
}

/// Claim: cyclic, incomplete, and contradictory required dependencies refuse
/// atomically at export and import preflight, naming the blocking event ID and
/// a remedy while leaving output files and receiver stores untouched.
#[test]
fn scoped_export_and_import_refuse_cyclic_incomplete_and_contradictory_dependencies_atomically() {
    // 1. Cyclic superseded-by dependency refuses at export and import without writes.
    let cyclic = Repo::new();
    let a = opened_change_id(&stdout(cyclic.arc(&cyclic.root).args([
        "begin",
        "cyc-a",
        "--target",
        "master",
        "--no-worktree",
    ])));
    let b = opened_change_id(&stdout(cyclic.arc(&cyclic.root).args([
        "begin",
        "cyc-b",
        "--target",
        "master",
        "--no-worktree",
    ])));
    stdout(
        cyclic
            .arc(&cyclic.root)
            .args(["close", &b, "--superseded", &a]),
    );
    // Inject a cyclic change-closed event on `a` (simulating concurrent replicas
    // that mutually superseded each other) to prove export and import both
    // refuse cyclic dependency closures atomically.
    let cyc_repo_id = json_stdout(cyclic.arc(&cyclic.root).args(["replica", "id", "--json"]))
        ["repository_id"]
        .as_str()
        .unwrap()
        .to_string();
    let cycle_ev = "01ZZZCYCLICSUPERSED0000001".to_string();
    let cycle_event_json = serde_json::json!({
        "schema_version": 7,
        "event_id": cycle_ev,
        "repository_id": cyc_repo_id,
        "change_id": a,
        "actor": "tester",
        "created_at": "2026-10-10T00:00:05Z",
        "event_type": "change-closed",
        "outcome": "abandoned",
        "superseded_by": b,
    });
    let cycle_event_path = cyclic
        .root
        .join(".git/arc/changes")
        .join(&a)
        .join("events")
        .join(format!("{cycle_ev}.json"));
    fs::write(&cycle_event_path, json_file_bytes(&cycle_event_json)).unwrap();
    let cyc_out = cyclic.home.join("cyc.json");
    let refused = cyclic
        .arc(&cyclic.root)
        .args([
            "replica",
            "bundle",
            "export",
            &a,
            "--output",
            cyc_out.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!refused.status.success());
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains("cyclic superseded-by dependency")
            && stderr.contains(&cycle_ev)
            && stderr.contains("remedy:"),
        "{stderr}"
    );
    assert!(!cyc_out.exists());

    // Also prove import refuses a cyclic bundle atomically with unchanged store.
    let valid_b_path = cyclic.home.join("valid-b.json");
    fs::remove_file(&cycle_event_path).unwrap();
    stdout(cyclic.arc(&cyclic.root).args([
        "replica",
        "bundle",
        "export",
        &b,
        "--output",
        valid_b_path.to_str().unwrap(),
    ]));
    let mut cyclic_bundle: serde_json::Value =
        serde_json::from_slice(&fs::read(&valid_b_path).unwrap()).unwrap();
    let rel_a = &mut cyclic_bundle["related_changes"][0];
    rel_a["events"]
        .as_array_mut()
        .unwrap()
        .push(cycle_event_json);
    rel_a["event_count"] = serde_json::json!(rel_a["events"].as_array().unwrap().len());
    rel_a["events_sha256"] =
        serde_json::json!(bundle_checksum(rel_a["events"].as_array().unwrap()));
    let cyclic_bundle_path = cyclic.home.join("cyclic-import.json");
    fs::write(&cyclic_bundle_path, json_file_bytes(&cyclic_bundle)).unwrap();
    let cyc_receiver = Repo::new();
    deliver_git_objects(&cyclic, &cyc_receiver);
    for dry_run in [true, false] {
        let mut cmd = cyc_receiver.arc(&cyc_receiver.root);
        cmd.args([
            "replica",
            "bundle",
            "import",
            cyclic_bundle_path.to_str().unwrap(),
        ]);
        if dry_run {
            cmd.arg("--dry-run");
        }
        let out = cmd.output().unwrap();
        assert!(!out.status.success());
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            err.contains("cyclic superseded-by dependency")
                && err.contains(&cycle_ev)
                && err.contains("remedy:"),
            "{err}"
        );
        assert!(!cyc_receiver.root.join(".git/arc/config.json").exists());
        assert!(!cyc_receiver.root.join(".git/arc/changes").exists());
    }

    // 2. Incomplete scoped bundle (stripped superseded-by successor) refuses atomically on import.
    let source = Repo::new();
    let succ = opened_change_id(&stdout(source.arc(&source.root).args([
        "begin",
        "dep-s",
        "--target",
        "master",
        "--no-worktree",
    ])));
    let child = opened_change_id(&stdout(source.arc(&source.root).args([
        "begin",
        "dep-c",
        "--target",
        "master",
        "--no-worktree",
    ])));
    stdout(
        source
            .arc(&source.root)
            .args(["close", &child, "--superseded", &succ]),
    );
    let valid_path = source.home.join("valid-dep.json");
    stdout(source.arc(&source.root).args([
        "replica",
        "bundle",
        "export",
        &child,
        "--output",
        valid_path.to_str().unwrap(),
    ]));
    let mut incomplete: serde_json::Value =
        serde_json::from_slice(&fs::read(&valid_path).unwrap()).unwrap();
    let closing_id = incomplete["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["event_type"] == "change-closed")
        .unwrap()["event_id"]
        .as_str()
        .unwrap()
        .to_string();
    incomplete
        .as_object_mut()
        .unwrap()
        .remove("related_changes");
    let incomplete_path = source.home.join("incomplete-dep.json");
    fs::write(&incomplete_path, json_file_bytes(&incomplete)).unwrap();

    let receiver = Repo::new();
    deliver_git_objects(&source, &receiver);
    for dry_run in [true, false] {
        let mut cmd = receiver.arc(&receiver.root);
        cmd.args([
            "replica",
            "bundle",
            "import",
            incomplete_path.to_str().unwrap(),
        ]);
        if dry_run {
            cmd.arg("--dry-run");
        }
        let out = cmd.output().unwrap();
        assert!(!out.status.success());
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            err.contains("incomplete dependency closure")
                && err.contains(&closing_id)
                && err.contains(&succ)
                && err.contains("remedy:"),
            "{err}"
        );
        assert!(!receiver.root.join(".git/arc/config.json").exists());
        assert!(!receiver.root.join(".git/arc/changes").exists());
    }

    // 3. Contradictory required rewrite in closure refuses at export before writing.
    let head = source.head(&source.root);
    let tree = git_out(&source.root, &["rev-parse", &format!("{head}^{{tree}}")]);
    let s1 = git_out(
        &source.root,
        &["commit-tree", &tree, "-p", &head, "-m", "s1"],
    );
    let s2 = git_out(
        &source.root,
        &["commit-tree", &tree, "-p", &head, "-m", "s2"],
    );
    let repo_events_dir = source.root.join(".git/arc/repository/events");
    fs::create_dir_all(&repo_events_dir).unwrap();
    let repo_id = json_stdout(source.arc(&source.root).args(["replica", "id", "--json"]))
        ["repository_id"]
        .as_str()
        .unwrap()
        .to_string();
    for (ev_id, succ_sha) in [
        ("01ZZZCONFLICTEXPORT000001", &s1),
        ("01ZZZCONFLICTEXPORT000002", &s2),
    ] {
        let ev = serde_json::json!({
            "schema_version": 7,
            "event_id": ev_id,
            "repository_id": repo_id,
            "change_id": "repository",
            "actor": "tester",
            "created_at": "2026-10-10T00:00:00Z",
            "event_type": "history-rewritten",
            "mapping": { head.clone(): succ_sha },
            "reason": "conflicting map",
        });
        fs::write(
            repo_events_dir.join(format!("{ev_id}.json")),
            json_file_bytes(&ev),
        )
        .unwrap();
    }
    let conflict_out = source.home.join("conflict-export.json");
    let refused_export = source
        .arc(&source.root)
        .args([
            "replica",
            "bundle",
            "export",
            &succ,
            "--output",
            conflict_out.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!refused_export.status.success());
    let err = String::from_utf8_lossy(&refused_export.stderr);
    assert!(
        err.contains("01ZZZCONFLICTEXPORT000001") && err.contains("01ZZZCONFLICTEXPORT000002"),
        "{err}"
    );
    assert!(!conflict_out.exists());
}

/// Claim: `blocked_by` scheduling prerequisites stay outside ordinary delivery
/// closure: an untrusted rewrite on a prerequisite never enters an independent
/// blocked change's bundle (so a facts-only paired authority admits it cleanly),
/// and a store holding a blocked change without its prerequisite exports it
/// cleanly in both `change-closure` and `full-repository` scopes.
#[test]
fn blocked_by_prerequisite_with_untrusted_rewrite_and_absent_blocker_export_cleanly() {
    let source = Repo::new();
    let authority = Repo::new();

    // Pair authority and source so source is a project member, enrolled on
    // authority with facts-only capability (no `rewrite` role).
    let source_id = json_stdout(source.arc(&source.root).args(["replica", "id", "--json"]))
        ["repository_id"]
        .as_str()
        .unwrap()
        .to_string();
    stdout(
        authority
            .arc(&authority.root)
            .args(["replica", "init", "authority"]),
    );
    stdout(authority.arc(&authority.root).args([
        "replica",
        "pair",
        "worker",
        "--repository-id",
        &source_id,
    ]));
    let pairing = authority.home.join("pairing.json");
    stdout(authority.arc(&authority.root).args([
        "replica",
        "export",
        "--output",
        pairing.to_str().unwrap(),
    ]));
    let authority_id = json_stdout(
        authority
            .arc(&authority.root)
            .args(["replica", "id", "--json"]),
    )["repository_id"]
        .as_str()
        .unwrap()
        .to_string();
    source.declare_gates_locally(&format!(
        "[[replica.publishers]]\nprincipal='authority-channel'\nsource_replica_id='{authority_id}'\n\
         [[replica.publishers.origins]]\nreplica_id='{authority_id}'\nroles=['authority']\nactors=['tester']\n"
    ));
    stdout(source.arc(&source.root).args([
        "replica",
        "import",
        pairing.to_str().unwrap(),
        "--publisher",
        "authority-channel",
        "--received-sha256",
        &hex::encode(Sha256::digest(fs::read(&pairing).unwrap())),
    ]));
    authority.declare_gates_locally(&format!(
        "[[replica.publishers]]\nprincipal='worker-channel'\nsource_replica_id='{source_id}'\n\
         [[replica.publishers.origins]]\nreplica_id='{source_id}'\nroles=['facts']\nactors=[]\n"
    ));

    // Probe 1: Store A has prerequisite P with an unsigned/untrusted rewrite,
    // and independent change X declaring `--blocked-by P`.
    let prereq = opened_change_id(&stdout(
        source
            .arc(&source.root)
            .args(["begin", "prereq-p", "--target", "master"]),
    ));
    let prereq_wt = source.home.join(".worktrees/repo-prereq-p");
    source.commit(&prereq_wt, "prereq.txt", "prereq\n", "feat: prereq");
    let p_head = source.head(&prereq_wt);
    stdout(source.arc(&prereq_wt).args(["snapshot", &prereq]));
    stdout(source.arc(&prereq_wt).args([
        "history",
        "rewrite",
        "trailers",
        "--from",
        &p_head,
        "--no-sign",
        "--append",
        "Planned-by: Local <local@example.invalid>",
    ]));

    let target = opened_change_id(&stdout(source.arc(&source.root).args([
        "begin",
        "target-x",
        "--target",
        "master",
        "--blocked-by",
        &prereq,
    ])));
    let target_wt = source.home.join(".worktrees/repo-target-x");
    source.commit(&target_wt, "target.txt", "target\n", "feat: independent x");
    stdout(source.arc(&target_wt).args(["snapshot", &target]));

    let x_bundle_path = source.home.join("target-x.json");
    let x_summary = json_stdout(source.arc(&source.root).args([
        "replica",
        "bundle",
        "export",
        &target,
        "--output",
        x_bundle_path.to_str().unwrap(),
        "--json",
    ]));
    assert_eq!(x_summary["schema"], "arc-export/1");
    assert_eq!(x_summary["scope"], "change-closure");
    assert_eq!(
        x_summary["inventory"]["related_change_ids"],
        serde_json::json!([])
    );
    assert_eq!(
        x_summary["inventory"]["repository_event_ids"],
        serde_json::json!([])
    );
    let x_bundle: serde_json::Value =
        serde_json::from_slice(&fs::read(&x_bundle_path).unwrap()).unwrap();
    assert!(x_bundle
        .get("related_changes")
        .and_then(serde_json::Value::as_array)
        .is_none_or(Vec::is_empty));
    assert!(x_bundle
        .get("repository_events")
        .and_then(serde_json::Value::as_array)
        .is_none_or(Vec::is_empty));

    // Facts-only paired authority admits X cleanly despite P's untrusted rewrite.
    deliver_git_objects(&source, &authority);
    let digest = hex::encode(Sha256::digest(fs::read(&x_bundle_path).unwrap()));
    authority
        .arc(&authority.root)
        .args([
            "replica",
            "bundle",
            "import",
            x_bundle_path.to_str().unwrap(),
            "--publisher",
            "worker-channel",
            "--received-sha256",
            &digest,
        ])
        .assert()
        .success();

    // Probe 2: Authority (Store B) holds X (with `--blocked-by P`) while P is
    // absent; exporting X succeeds cleanly in both default and full-repository
    // scopes without demanding `arc metadata X --unblock P`.
    let b_scoped_path = authority.home.join("b-scoped.json");
    let b_scoped = json_stdout(authority.arc(&authority.root).args([
        "replica",
        "bundle",
        "export",
        &target,
        "--output",
        b_scoped_path.to_str().unwrap(),
        "--json",
    ]));
    assert_eq!(b_scoped["schema"], "arc-export/1");
    assert_eq!(b_scoped["scope"], "change-closure");
    assert_eq!(
        b_scoped["inventory"]["related_change_ids"],
        serde_json::json!([])
    );

    let b_full_path = authority.home.join("b-full.json");
    let b_full = json_stdout(authority.arc(&authority.root).args([
        "replica",
        "bundle",
        "export",
        &target,
        "--scope",
        "full-repository",
        "--output",
        b_full_path.to_str().unwrap(),
        "--json",
    ]));
    assert_eq!(b_full["schema"], "arc-export/1");
    assert_eq!(b_full["scope"], "full-repository");
    assert_eq!(
        b_full["inventory"]["related_change_ids"],
        serde_json::json!([])
    );
}

#[test]
fn export_git_bundle_carries_evaluated_tree_keep_and_retained_objects_read_only() {
    let source = Repo::new();
    fs::create_dir_all(source.root.join(".arc")).unwrap();
    source.commit(
        &source.root,
        ".arc/gates.toml",
        "[gates.ok]\ncommand = \"true\"\n",
        "chore: add gate",
    );
    let base = source.head(&source.root);

    let opened = stdout(
        source
            .arc(&source.root)
            .args(["begin", "nonbranch", "--no-worktree"]),
    );
    let change = opened_change_id(&opened);
    let branch = git_out(&source.root, &["branch", "--show-current"]);
    source.commit(&source.root, "feat.txt", "v1\n", "feat: initial");
    stdout(
        source
            .arc(&source.root)
            .args(["snapshot", &change, "--contributors", "worker"]),
    );
    let ps1_head = source.head(&source.root);

    // Move target and evaluate a merged tree so refs/arc/tree/<change>/* holds
    // both a raw evaluated-tree and a synthesized-merge commit outside refs/heads/<branch>.
    git(&source.root, &["checkout", "master"]);
    source.commit(&source.root, "target.txt", "moved\n", "chore: move target");
    git(&source.root, &["checkout", &branch]);
    stdout(
        source
            .arc(&source.root)
            .args(["verify", &change, "--against", "master"]),
    );

    // Rewrite commit trailers so refs/arc/retained/<change>/* holds the replaced
    // commit ps1_head outside refs/heads/<branch> while keep pins move forward.
    stdout(source.arc(&source.root).args([
        "history",
        "rewrite",
        "trailers",
        "--from",
        &ps1_head,
        "--no-sign",
        "--append",
        "Planned-by: Planner <planner@example.invalid>",
    ]));
    let rewritten_head = source.head(&source.root);
    assert_ne!(rewritten_head, ps1_head);
    assert!(!git_out(
        &source.root,
        &["for-each-ref", &format!("refs/arc/tree/{change}/")]
    )
    .is_empty());
    assert!(!git_out(
        &source.root,
        &["for-each-ref", &format!("refs/arc/keep/{change}/")]
    )
    .is_empty());
    assert!(!git_out(
        &source.root,
        &["for-each-ref", &format!("refs/arc/retained/{change}/")]
    )
    .is_empty());

    // Overlapping --output and --git-bundle refuses before writing anything.
    let overlap_path = source.home.join("overlap.out");
    source
        .arc(&source.root)
        .args([
            "replica",
            "bundle",
            "export",
            &change,
            "--output",
            overlap_path.to_str().unwrap(),
            "--git-bundle",
            overlap_path.to_str().unwrap(),
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("export destinations overlap"));
    assert!(!overlap_path.exists());

    // Export bundle + companion Git bundle; source refs must stay untouched.
    let refs_before = git_out(&source.root, &["for-each-ref"]);
    let bundle_path = source.home.join("nonbranch.bundle.json");
    let git_bundle_path = source.home.join("nonbranch.objects.bundle");
    let summary = json_stdout(source.arc(&source.root).args([
        "replica",
        "bundle",
        "export",
        &change,
        "--output",
        bundle_path.to_str().unwrap(),
        "--git-bundle",
        git_bundle_path.to_str().unwrap(),
        "--json",
    ]));
    assert_eq!(git_out(&source.root, &["for-each-ref"]), refs_before);
    assert_eq!(summary["schema"], "arc-export/1");
    assert_eq!(summary["scope"], "change-closure");
    assert_eq!(
        summary["git_bundle"]["path"],
        git_bundle_path.to_str().unwrap()
    );
    assert_eq!(
        summary["git_bundle"]["sha256"],
        hex::encode(Sha256::digest(fs::read(&git_bundle_path).unwrap()))
    );
    assert!(summary["git_bundle"]["refs"].as_u64().unwrap() >= 4);
    git(
        &source.root,
        &["bundle", "verify", git_bundle_path.to_str().unwrap()],
    );

    // Receiver with ONLY refs/heads/<branch> fetched refuses with actionable remedy.
    let receiver = Repo::new();
    git(
        &receiver.root,
        &[
            "fetch",
            source.root.to_str().unwrap(),
            &format!("+refs/heads/{branch}:refs/heads/{branch}"),
        ],
    );
    git(&receiver.root, &["update-ref", "refs/heads/master", &base]);
    receiver
        .arc(&receiver.root)
        .args(["replica", "bundle", "import", bundle_path.to_str().unwrap()])
        .assert()
        .failure()
        .stderr(
            predicates::str::contains("missing bundled Git objects")
                .and(predicates::str::contains("evaluated-tree"))
                .and(predicates::str::contains("--git-bundle"))
                .and(predicates::str::contains("git bundle unbundle"))
                .and(predicates::str::contains("--provenance-only")),
        );
    assert!(!receiver.root.join(".git/arc/changes").exists());

    // Unpack the companion Git bundle and import cleanly.
    git(
        &receiver.root,
        &["bundle", "unbundle", git_bundle_path.to_str().unwrap()],
    );
    stdout(receiver.arc(&receiver.root).args([
        "replica",
        "bundle",
        "import",
        bundle_path.to_str().unwrap(),
    ]));

    // Receiver pins evaluated-tree, synthesized-merge, keep, and retained refs.
    assert!(!git_out(
        &receiver.root,
        &["for-each-ref", &format!("refs/arc/tree/{change}/")]
    )
    .is_empty());
    assert!(!git_out(
        &receiver.root,
        &["for-each-ref", &format!("refs/arc/keep/{change}/")]
    )
    .is_empty());
    assert!(!git_out(
        &receiver.root,
        &["for-each-ref", &format!("refs/arc/retained/{change}/")]
    )
    .is_empty());

    // Repeat unbundle + import is idempotent with zero new events and healthy doctor.
    let refs_after_first = git_out(&receiver.root, &["for-each-ref"]);
    git(
        &receiver.root,
        &["bundle", "unbundle", git_bundle_path.to_str().unwrap()],
    );
    let second = json_stdout(receiver.arc(&receiver.root).args([
        "replica",
        "bundle",
        "import",
        bundle_path.to_str().unwrap(),
        "--json",
    ]));
    assert_eq!(second["published"], false);
    assert_eq!(second["introduced_event_ids"], serde_json::json!([]));
    assert_eq!(git_out(&receiver.root, &["for-each-ref"]), refs_after_first);
    let doctor = json_stdout(receiver.arc(&receiver.root).args(["doctor", "--json"]));
    assert_eq!(doctor["problems"], serde_json::json!([]));
}
