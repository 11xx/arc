use super::common::*;
use serde_json::{json, Value};

fn list(repo: &Repo, args: &[&str]) -> Value {
    json_stdout(
        repo.arc(&repo.root)
            .args(["list", "--debt", "--json"])
            .args(args),
    )
}

fn ledger(dir: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
    let mut result = std::collections::BTreeMap::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.file_name().and_then(|n| n.to_str()) == Some("cache") && path.is_dir() {
            continue;
        }
        if path.is_dir() {
            result.extend(ledger(&path));
            result.insert(path, vec![]);
        } else {
            result.insert(path.clone(), fs::read(path).unwrap());
        }
    }
    result
}

#[test]
fn empty_discovery_creates_nothing_and_reads_do_not_grant_write_roles() {
    let repo = Repo::new();
    let root = repo.root.join(".git/arc");
    assert!(!root.exists());
    assert_eq!(list(&repo, &[])["items"], json!([]));
    assert_eq!(list(&repo, &["--packet"])["receipt"], Value::Null);
    assert!(!root.exists());
    let (id, _, _) = change_with_patchset(&repo, "list");
    stdout(
        repo.arc(&repo.root)
            .args(["debt", "list", "--reason", "later"]),
    );
    stdout(
        repo.arc(&repo.root)
            .args(["debt", "list", "--importance", "high"]),
    );
    assert_eq!(list(&repo, &[])["items"], json!([]));
    stdout(repo.arc(&repo.root).args(["integrate", "list"]));
    let before = ledger(&root);
    for role in ["implementer", "reviewer"] {
        let text = stdout(
            repo.arc(&repo.root)
                .env("ARC_ROLE", role)
                .args(["list", "--debt"]),
        );
        assert!(text.starts_with(&format!("{id} [high]")), "{text}");
        let packet = json_stdout(
            repo.arc(&repo.root)
                .env("ARC_ROLE", role)
                .args(["list", "--debt", "--packet"]),
        );
        assert_eq!(packet["items"][0]["change_id"], id);
        repo.arc(&repo.root)
            .env("ARC_ROLE", role)
            .args(["debt", "list", "--importance", "low"])
            .assert()
            .code(9);
    }
    assert_eq!(before, ledger(&root));
    fs::rename(root.join("config.json"), root.join("saved.json")).unwrap();
    repo.arc(&repo.root)
        .args(["list", "--debt", "--json"])
        .assert()
        .failure()
        .stdout("")
        .stderr(predicates::str::contains("no config.json"));
    assert!(!root.join("config.json").exists());
}

#[test]
fn production_filters_intersect_in_inbox_order_and_unknown_models_stay_unresolved() {
    let repo = Repo::new();
    let (plain, _, _) = change_with_patchset(&repo, "plain");
    stdout(repo.arc(&repo.root).args([
        "integrate",
        "plain",
        "--debt",
        "later",
        "--importance",
        "low",
        "--kind",
        "independent-review",
    ]));
    let id = opened_change_id(&stdout(repo.arc(&repo.root).args(["begin", "delegated"])));
    let wt = repo.home.join(".worktrees/repo-delegated");
    stdout(
        repo.arc(&wt)
            .env("ARC_SESSION", "planner")
            .args(["brief", &id, "--body-file", "-"])
            .write_stdin("Write a file.\n"),
    );
    repo.commit(&wt, "work.txt", "work\n", "feat: work");
    stdout(
        repo.arc(&wt)
            .env("ARC_SESSION", "orchestrator")
            .env("ARC_MODEL", "lead#high")
            .args([
                "snapshot",
                &id,
                "--on-behalf-of",
                "codex:worker:writer#medium",
            ]),
    );
    stdout(repo.arc(&repo.root).env("ARC_SESSION", "integrator").args([
        "integrate",
        &id,
        "--debt",
        "owed",
        "--importance",
        "high",
    ]));
    let inbox = json_stdout(repo.arc(&repo.root).args(["catchup", "--json"]))["ledger"].clone();
    let all = list(&repo, &["--session", "unrelated"]);
    assert_eq!(all["schema"], "arc-debt-list/1");
    assert_eq!(all["items"].as_array().unwrap().len(), 2);
    let packet = list(&repo, &["--packet"]);
    for (i, expected) in [&id, &plain].into_iter().enumerate() {
        assert_eq!(all["items"][i]["change_id"], *expected);
        assert_eq!(inbox["debt-owed"][i]["change_id"], *expected);
        assert_eq!(packet["items"][i]["change_id"], *expected);
        assert_eq!(
            packet["receipt"]["items"][i]["subject"]["change"],
            *expected
        );
    }
    let since = all["items"][0]["debt"]["declared_at"].as_str().unwrap();
    for role in ["planner", "orchestrator", "integrator", "worker"] {
        let matched = list(
            &repo,
            &[
                "--production-session",
                role,
                "--author",
                "writer",
                "--kind",
                "nothing-read",
                "--importance",
                "high",
                "--since",
                since,
                "--packet",
            ],
        );
        assert_eq!(
            matched["items"].as_array().unwrap().len(),
            1,
            "{role}: {matched:#}"
        );
        assert_eq!(matched["receipt"]["items"][0]["subject"]["change"], id);
    }
    for filters in [
        ["--author", "writer#low"],
        ["--author", "lead"],
        ["--since", "2999-01-01T00:00:00Z"],
        ["--kind", "repair-unread"],
        ["--importance", "critical"],
        ["--production-session", "writer"],
    ] {
        assert_eq!(list(&repo, &filters)["items"], json!([]), "{filters:?}");
    }
    let filtered = list(&repo, &["--author", "writer#medium"]);
    assert_eq!(filtered["items"][0]["change_id"], id);
    assert_eq!(filtered["unresolved"], json!([plain]));
    assert_eq!(
        list(&repo, &["--kind", "independent-review"])["items"][0]["change_id"],
        plain
    );
    assert_eq!(
        list(&repo, &["--importance", "low", "--importance", "high"]),
        all
    );
    assert_eq!(
        list(&repo, &["--since", since])["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        list(&repo, &["--production-session", "session-a"])["items"][0]["change_id"],
        plain
    );
}

#[test]
fn packet_pins_what_landed_and_round_trips_through_the_receipt_guards() {
    let repo = Repo::new();
    let id = opened_change_id(&stdout(repo.arc(&repo.root).args(["begin", "range"])));
    let wt = repo.home.join(".worktrees/repo-range");
    stdout(
        repo.arc(&wt)
            .args(["brief", &id, "--body-file", "-"])
            .write_stdin("Bound work.\n"),
    );
    let original = repo.head(&repo.root);
    repo.commit(&repo.root, "parallel", "unrelated\n", "feat: parallel");
    let base = repo.head(&repo.root);
    repo.commit(&wt, "work", "line\n", "feat: work");
    git(&wt, &["merge", "--no-edit", "master"]);
    stdout(repo.arc(&wt).args(["snapshot", &id, "--base", &original]));
    stdout(
        repo.arc(&repo.root)
            .args(["integrate", &id, "--debt", "owed"]),
    );
    let head = repo.head(&repo.root);
    let before = ledger(&repo.root.join(".git/arc"));
    let export = || stdout(repo.arc(&repo.root).args(["list", "--debt", "--packet"]));
    let raw = export();
    assert_eq!(raw, export());
    let packet: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(packet["schema"], "arc-audit-packet/1");
    let item = &packet["items"][0];
    assert_eq!(item["range"], format!("{base}..{head}"));
    assert_eq!(
        item["footprint"],
        json!({"files":1,"insertions":1,"deletions":0,"paths":["work"]})
    );
    assert_eq!(
        item["brief"]["body"].as_str().unwrap().trim(),
        "Bound work."
    );
    assert!(item["brief"]["event_id"].is_string());
    let mut receipt = packet["receipt"].clone();
    assert_eq!(receipt["schema"], "arc-review-receipt/1");
    let events = stdout(repo.arc(&repo.root).args(["events", "--change", &id]));
    let latest = events
        .lines()
        .map(|line| {
            serde_json::from_str::<Value>(line).unwrap()["created_at"]
                .as_str()
                .unwrap()
                .parse::<chrono::DateTime<chrono::Utc>>()
                .unwrap()
        })
        .max()
        .unwrap();
    assert_eq!(receipt["issued_at"], json!(latest));
    let template = json_stdout(
        repo.arc(&repo.root)
            .args(["receipt", "template", "--audit", &id]),
    );
    assert_eq!(
        receipt["items"][0]["subject"],
        template["items"][0]["subject"]
    );
    assert_eq!(receipt["items"][0]["subject"]["revision"], head);
    assert!(receipt["items"][0]["verdict"].is_null());
    let path = repo.home.join("receipt.json");
    fs::write(&path, json_file_bytes(&receipt)).unwrap();
    repo.arc(&repo.root)
        .args(["audit", "--receipt"])
        .arg(&path)
        .assert()
        .failure();
    assert_eq!(before, ledger(&repo.root.join(".git/arc")));
    receipt["reviewer"] = json!({"harness":"codex","session":"01a12b77-6c25-7c01-b325-6e5e44523cc4","model":"other#high"});
    receipt["items"][0]["verdict"] = json!("approved");
    fs::write(&path, json_file_bytes(&receipt)).unwrap();
    repo.arc(&repo.root)
        .args(["audit", "--receipt"])
        .arg(&path)
        .assert()
        .success();
    assert_eq!(list(&repo, &[])["items"], json!([]));
}

#[test]
fn unreadable_changes_or_missing_range_objects_cannot_produce_a_partial_packet() {
    let repo = Repo::new();
    let (id, _, _) = change_with_patchset(&repo, "broken");
    stdout(
        repo.arc(&repo.root)
            .args(["integrate", &id, "--debt", "owed"]),
    );
    rewrite_event(&repo, &id, "change-integrated", |event| {
        event["target_before"] = json!("f".repeat(40))
    });
    assert_eq!(list(&repo, &[])["items"][0]["change_id"], id);
    repo.arc(&repo.root)
        .args(["list", "--debt", "--packet"])
        .assert()
        .failure()
        .stdout("")
        .stderr(predicates::str::contains("cannot read integrated range"));
    rewrite_event(&repo, &id, "change-integrated", |event| {
        event["event_type"] = json!("integration-asserted");
        event.as_object_mut().unwrap().remove("target_before");
    });
    repo.arc(&repo.root)
        .args(["list", "--debt", "--packet"])
        .assert()
        .failure()
        .stdout("")
        .stderr(predicates::str::contains("no recorded integration base"));
    let path = fs::read_dir(event_dir(&repo, &id))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    fs::write(path, "corrupt").unwrap();
    for flag in ["--packet", "--json"] {
        repo.arc(&repo.root)
            .args(["list", "--debt", flag])
            .assert()
            .failure()
            .stdout("")
            .stderr(predicates::str::contains(&id));
    }
}
