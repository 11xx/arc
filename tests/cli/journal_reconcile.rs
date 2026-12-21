use super::common::*;
use serde_json::Value;

fn report(repo: &Repo, args: &[&str]) -> Value {
    json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "reconcile", "--json"])
            .args(args),
    )
}

fn row<'a>(report: &'a Value, file: &str) -> &'a Value {
    report["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["file"] == file)
        .unwrap_or_else(|| panic!("missing {file}: {report}"))
}

fn slice(repo: &Repo, file: &str, slug: &str, part: &str) {
    stdout(repo.arc(&repo.root).args(["begin", slug]));
    stdout(
        repo.arc(&repo.root)
            .args([
                "brief",
                slug,
                "--plan-ref",
                file,
                "--plan-slice",
                part,
                "--probe",
                "sentinel=test -f sentinel",
                "--body-file",
                "-",
            ])
            .write_stdin(format!("Deliver {part}\n")),
    );
}

#[test]
fn a_landed_slice_leaves_the_plan_open_and_preserves_the_residual() {
    let repo = Repo::new();
    let (dir, plan) = journal_artifact(&repo, "build", "plan", "# Delivery\nOne and two.\n");
    let (_, other) = journal_artifact(&repo, "distinct", "plan", "# Delivery\nAnother intent.\n");
    age_journal_events(&dir, 20 * 86400);
    slice(&repo, &plan, "first", "one");
    let tree = repo.home.join(".worktrees/repo-first");
    repo.commit(&tree, "sentinel", "present", "feat: mark first slice");
    stdout(repo.arc(&tree).args(["snapshot", "first"]));
    stdout(
        repo.arc(&tree)
            .args(["verify", "first", "--probe", "sentinel"]),
    );
    let head = repo.head(&tree);
    git(&repo.root, &["merge", "--ff-only", &head]);
    stdout(
        repo.arc(&tree)
            .args(["close", "first", "--assert-integrated", &head]),
    );
    slice(&repo, &plan, "second", "two");
    let before = report(&repo, &[]);
    assert_eq!(before["counts"]["total"], 2);
    assert_eq!(before["counts"]["integrated"], 1);
    assert_eq!(before["counts"]["open_pickup"], 1);
    assert_eq!(row(&before, &other)["fate"], "stale");
    assert_eq!(row(&before, &plan)["fate"], "taken");
    assert_eq!(before["hints"][0]["basis"]["rule"], "title");
    assert_eq!(before["inferred"], serde_json::json!([]));
    let first = &row(&before, &plan)["links"]["promotions"][0];
    assert_eq!(first["comparison"], "same");
    assert_eq!(first["promotion"]["closure"]["integrated_commit"], head);
    assert_eq!(first["probe_results"][0]["result"], "pass");
    assert_eq!(first["probe_results"][0]["revision"], head);
    assert_eq!(first["landed_brief"], true);
    stdout(
        repo.arc(&repo.root)
            .args(["close", "second", "--abandoned"]),
    );
    stdout(repo.arc(&repo.root).args([
        "journal", "correct", &plan, "--target", "artifact", "--field", "title", "--value",
        "Revised",
    ]));
    stdout(
        repo.arc(&repo.root)
            .args(["journal", "append", &plan, "--body-file", "-"])
            .write_stdin("Remaining work.\n"),
    );
    let after = report(&repo, &[&plan]);
    let item = row(&after, &plan);
    assert_eq!(after["counts"]["total"], 1);
    assert!(item["raw_title"].is_null());
    assert_eq!(item["effective_title"], "Revised");
    assert_eq!(item["links"]["promotions"][1]["promotion"]["slice"], "two");
    assert_eq!(item["links"]["promotions"][1]["comparison"], "amended");
    assert_eq!(item["links"]["citations"][0]["comparison"], "amended");
    assert_eq!(item["pickup"]["abandoned"].as_array().unwrap().len(), 1);
    assert_eq!(item["pickup"]["abandoned_only"], false);
    assert_eq!(item["pickup"]["mixed_outcomes"], true);
    assert!(item["resolution"].is_null());
    for field in ["acceptance", "scope_coverage", "deployment"] {
        assert_eq!(item[field], "unknown");
    }
    let text = stdout(repo.arc(&repo.root).args(["journal", "reconcile", &plan]));
    for part in [
        "Revised",
        "abandoned",
        "amended",
        "acceptance",
        "arc journal show",
        &head,
    ] {
        assert!(text.contains(part), "{text}");
    }
}

#[test]
fn cohort_bounds_precede_counts_and_lost_pickups_are_outside_current_work() {
    let repo = Repo::new();
    let (dir, old) = journal_artifact(&repo, "outside", "todo", "# Outside\n");
    let (_, lost) = journal_artifact(&repo, "lost", "todo", "# Track\n");
    let (_, done) = journal_artifact(&repo, "done-item", "todo", "# Done\n");
    let (_, review) = journal_artifact(&repo, "notes", "review", "# Reference\n");
    let (_, feedback) = journal_artifact(&repo, "report", "feedback", "# Feedback\n");
    begin_without_checkout(&repo, "lost", &["--from-journal", &lost]);
    stdout(repo.arc(&repo.root).args(["close", "lost", "--abandoned"]));
    stdout(repo.arc(&repo.root).args(["journal", "archive", &lost]));
    stdout(
        repo.arc(&repo.root)
            .args(["journal", "consume", &done, "--outcome", "done"]),
    );
    let mut events = journal_event_log(&dir);
    for e in events.iter_mut().filter(|e| e["event"] == "note") {
        e["ts"] = if e["file"] == old {
            "2026-10-03T00:00:00Z"
        } else {
            "2026-10-01T00:00:00Z"
        }
        .into();
    }
    let log = dir.join("events.jsonl");
    fs::write(
        &log,
        events.iter().map(|e| format!("{e}\n")).collect::<String>(),
    )
    .unwrap();
    let ordinary = || {
        let filed = json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "list", "--filed", "--json"]),
        );
        let backlog =
            json_stdout(
                repo.arc(&repo.root)
                    .args(["workspace", "backlog", "--here", "--json"]),
            );
        let projects = backlog["projects"].as_array().unwrap();
        assert_eq!(projects.len(), 1, "{backlog}");
        (
            filed["counts"].clone(),
            projects[0]["open_items"].as_u64().unwrap(),
            fs::read(&log).unwrap(),
            fs::read(dir.join(&feedback)).unwrap(),
            fs::read(dir.join("bindings.jsonl")).unwrap(),
        )
    };
    let baseline = ordinary();
    let current = report(&repo, &[]);
    assert_eq!(current["counts"]["total"], 2, "{current}");
    assert_eq!(row(&current, &feedback)["actionable"], true);
    assert_eq!(current["possible_lost_follow_ups"][0]["file"], lost);
    let cohort = report(
        &repo,
        &[
            "--scope",
            "actionable",
            "--since",
            "20261001T000000Z",
            "--until",
            "2026-10-03T00:00:00Z",
        ],
    );
    assert_eq!(cohort["counts"]["total"], 3);
    assert_eq!(cohort["counts"]["abandoned_only"], 1);
    assert_eq!(cohort["counts"]["by_fate"]["done"], 1);
    assert_eq!(cohort["coverage"]["bodies_read"], 3);
    assert_eq!(
        row(&cohort, &lost)["pickup"]["closed_without_landing"],
        true
    );
    let exact = report(&repo, &[&lost]);
    assert_eq!(row(&exact, &lost)["storage"], "archived");
    assert_eq!(row(&exact, &lost)["resolution"], "superseded");
    let refs = report(&repo, &["--scope", "all", "--kind", "review"]);
    assert_eq!(refs["counts"]["reference"], 1);
    assert_eq!(refs["coverage"]["bodies_read"], 1);
    assert_eq!(row(&refs, &review)["actionable"], false);
    assert_eq!(baseline, ordinary());
}

#[test]
fn keyed_receipts_remain_distinct_and_withdrawal_survives_archive() {
    let repo = Repo::new();
    let (dir, a) = journal_artifact(&repo, "first", "todo", "# First\n");
    let (_, b) = journal_artifact(&repo, "second", "todo", "# Second\n");
    let append = |file: &str, key: &str| {
        stdout(
            repo.arc(&repo.root)
                .args([
                    "journal",
                    "evidence",
                    file,
                    "--source",
                    "harness=miner session=one ts=2026-01-02T03:04:05Z",
                    "--item-key",
                    key,
                    "--body-file",
                    "-",
                ])
                .write_stdin("Observation."),
        )
    };
    let receipt = append(&a, "a");
    let id = receipt.split_whitespace().last().unwrap();
    append(&b, "b");
    let view = report(&repo, &[]);
    assert_eq!(view["inferred"], serde_json::json!([]));
    let source = &row(&view, &a)["sources"][0];
    assert_eq!(source["item_key"], "a");
    assert_eq!(source["evidence_id"], id);
    assert!(source["payload_digest"].is_string());
    assert_eq!(source["receipt_verified"], true);
    assert_eq!(source["source"]["session"], "one");
    stdout(repo.arc(&repo.root).args(["journal", "consume", &a]));
    stdout(repo.arc(&repo.root).args(["journal", "archive", &a]));
    stdout(
        repo.arc(&repo.root)
            .args(["journal", "retract", &a, "--target", id, "--body-file", "-"])
            .write_stdin("Withdrawn."),
    );
    let log = fs::read(dir.join("events.jsonl")).unwrap();
    assert_eq!(
        row(&report(&repo, &[&a]), &a)["sources"][0]["retracted"],
        true
    );
    assert_eq!(
        append(&b, "a"),
        format!("existing: {a} [consumed:done] {id}\n")
    );
    assert_eq!(log, fs::read(dir.join("events.jsonl")).unwrap());
}

#[test]
fn lease_expiry_is_distinct_from_inactivity_and_verification() {
    let repo = Repo::new();
    begin_change(&repo, "setup", None);
    let (dir, item) = journal_artifact(&repo, "queued", "todo", "# Work\n");
    stdout(repo.arc(&repo.root).args(["claim", &item, "--ttl", "1m"]));
    stdout(
        repo.arc(&repo.root)
            .args(["journal", "checkpoint", &item, "--body-file", "-"])
            .write_stdin("Read this."),
    );
    age_journal_events(&dir, 180);
    let view = report(&repo, &[]);
    let entry = row(&view, &item);
    assert_eq!(entry["claims"][0]["condition"], "expired");
    assert_eq!(
        entry["claims"][0]["checkpoint_tips"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(entry["activity"]["event"], "checkpoint");
    assert_eq!(entry["fate"], "open");
    assert!(entry["verified"].is_null());
    age_journal_events(&dir, 20 * 86400);
    assert_eq!(row(&report(&repo, &[]), &item)["fate"], "stale");
    stdout(repo.arc(&repo.root).args(["claim", &item]));
    assert_eq!(
        row(&report(&repo, &[]), &item)["claims"][1]["condition"],
        "active"
    );
}

#[test]
fn unavailable_ledger_keeps_recorded_promotions_and_refuses_legacy_inference() {
    let repo = Repo::new();
    let (dir, file) = journal_artifact(&repo, "taken", "todo", "# Pick up\n");
    begin_without_checkout(&repo, "picked", &["--from-journal", &file]);
    fs::write(repo.root.join(".git/config"), "[bad\n").unwrap();
    let broken = || {
        json_stdout(repo.arc(&repo.root).env("ARC_JOURNAL_DIR", &dir).args([
            "journal",
            "reconcile",
            &file,
            "--json",
        ]))
    };
    let explicit = broken();
    assert_eq!(explicit["partial"], true);
    assert_eq!(explicit["coverage"]["ledger"], "unreadable");
    assert!(explicit["coverage"]["gaps"]
        .to_string()
        .contains("bad config"));
    assert_eq!(row(&explicit, &file)["fate"], "taken");
    assert_eq!(explicit["counts"]["unknown_pickup"], 1);
    let mut events = journal_event_log(&dir);
    for e in &mut events {
        e.as_object_mut().unwrap().remove("promotion");
    }
    fs::write(
        dir.join("events.jsonl"),
        events.iter().map(|e| format!("{e}\n")).collect::<String>(),
    )
    .unwrap();
    assert_eq!(row(&broken(), &file)["fate"], "unknown");
}

#[test]
fn operator_history_is_explicit_and_local_matches_are_separate_from_hints() {
    let repo = Repo::new();
    let (_, a) = journal_artifact(&repo, "a", "todo", "# Shared\nExact body.\n");
    let (_, b) = journal_artifact(&repo, "b", "todo", "# Shared\nExact body.\n");
    let path = stdout(repo.arc(&repo.root).args([
        "journal", "--global", "todo", "operator", "--title", "Private",
    ]));
    let file = Path::new(path.trim())
        .file_name()
        .unwrap()
        .to_str()
        .unwrap();
    let project = report(&repo, &[]);
    assert_eq!(project["counts"]["total"], 2);
    assert_eq!(project["inferred"][0]["basis"]["rule"], "body");
    assert_eq!(project["inferred"][0]["files"], serde_json::json!([a, b]));
    assert_eq!(project["hints"][0]["basis"]["rule"], "title");
    assert!(!project.to_string().contains(file));
    let global = report(&repo, &["--global"]);
    assert_eq!(global["coverage"]["ledger"], "out-of-scope");
    assert_eq!(global["counts"]["total"], 1);
    assert!(row(&global, file)["inspect"]
        .as_str()
        .unwrap()
        .contains("--global"));
    for flags in [
        &["../outside-todo.md"][..],
        &["other::20260101T000000Z-topic-todo.md"],
        &["--since", "20261201T000000Z", "--until", "20260101T000000Z"],
    ] {
        repo.arc(&repo.root)
            .args(["journal", "reconcile"])
            .args(flags)
            .assert()
            .failure();
    }
    let guide = stdout(repo.arc(&repo.root).args(["guide", "orient"]));
    assert!(guide.contains("arc journal reconcile"));
    let help = stdout(
        repo.arc(&repo.root)
            .args(["journal", "reconcile", "--help"]),
    );
    for word in [
        "--since",
        "--until",
        "--kind",
        "--scope",
        "--stale",
        "--json",
        "[FILE]",
        "acceptance",
    ] {
        assert!(help.contains(word), "{help}");
    }
}

#[test]
fn transitions_need_publication_and_incomplete_history_stays_partial() {
    let repo = Repo::new();
    let (dir, source) = journal_artifact(&repo, "move", "todo", "# Work\n");
    stdout(
        repo.arc(&repo.root)
            .args(["journal", "transition", &source, "--to", "plan"]),
    );
    let events = journal_event_log(&dir);
    let target = events.iter().find(|e| e["event"] == "transition").unwrap()["file"]
        .as_str()
        .unwrap();
    let view = report(&repo, &[]);
    assert_eq!(row(&view, target)["lineage"][0]["from"], source);
    assert_eq!(
        row(&report(&repo, &[&source]), &source)["lineage"][0]["to"],
        target
    );
    fs::write(dir.join(target), "truncated").unwrap();
    let partial = report(&repo, &[]);
    assert_eq!(partial["partial"], true);
    assert_eq!(partial["pending_transitions"][0]["file"], target);
    assert_eq!(partial["counts"]["total"], 0);
    fs::remove_file(dir.join("events.jsonl")).unwrap();
    let missing = report(&repo, &[target]);
    assert_eq!(missing["partial"], true);
    assert!(row(&missing, target)["activity"]["at"].is_null());
    assert_eq!(row(&missing, target)["fate"], "unknown");
}

#[test]
fn question_waits_keep_their_progress_and_milestone_origins() {
    let repo = Repo::new();
    let (dir, discussion) = journal_artifact(&repo, "choice", "discussion", "# Choose\n");
    stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "question",
                &discussion,
                "--placement",
                "opening",
                "--option",
                "a",
                "--option",
                "b",
                "--body-file",
                "-",
            ])
            .write_stdin("Which?"),
    );
    let events = journal_event_log(&dir);
    let id = events.iter().find(|e| e["event"] == "question").unwrap()["question_id"]
        .as_str()
        .unwrap();
    stdout(repo.arc(&repo.root).args([
        "progress", "start", "system", "--title", "System", "--item", "One",
    ]));
    stdout(repo.arc(&repo.root).args([
        "progress",
        "wait",
        "system",
        "i1",
        &discussion,
        "--question",
        id,
    ]));
    stdout(
        repo.arc(&repo.root)
            .args(["milestone", "start", "launch", "--title", "Launch"]),
    );
    stdout(repo.arc(&repo.root).args([
        "milestone",
        "wave",
        "add",
        "launch",
        "one",
        "--after-question",
        &format!("{discussion}:{id}"),
    ]));
    for state in ["open", "answered"] {
        let view = report(&repo, &[]);
        let entry = row(&view, &discussion);
        assert_eq!(entry["questions"][0]["state"], state);
        let waits = entry["links"]["progress"].as_array().unwrap();
        assert_eq!(waits.len(), 2);
        for wait in waits {
            assert_eq!(wait["wait"]["state"], state);
        }
        if state == "open" {
            stdout(
                repo.arc(&repo.root)
                    .args([
                        "journal",
                        "answer",
                        &discussion,
                        "--question",
                        id,
                        "--option",
                        "a",
                        "--body-file",
                        "-",
                    ])
                    .write_stdin("Use a."),
            );
        }
    }
}

#[test]
fn pinned_and_missing_bodies_do_not_supply_current_overlap() {
    let repo = Repo::new();
    let (dir, a) = journal_artifact(&repo, "pin", "todo", "# Shared\n");
    let (_, b) = journal_artifact(&repo, "same", "todo", "# Shared\n");
    stdout(
        repo.arc(&repo.root)
            .args(["journal", "pin", &a, "--reason", "reference"]),
    );
    let current = report(&repo, &[]);
    assert_eq!(current["counts"]["total"], 1);
    assert_eq!(current["inferred"], serde_json::json!([]));
    let focused = report(&repo, &[&a]);
    assert_eq!(row(&focused, &a)["pinned"], true);
    assert_eq!(focused["inferred"][0]["basis"]["rule"], "body");
    fs::remove_file(dir.join(&b)).unwrap();
    std::os::unix::fs::symlink(dir.join(&a), dir.join(&b)).unwrap();
    let unavailable = report(&repo, &["--scope", "actionable"]);
    assert_eq!(unavailable["partial"], true);
    assert_eq!(unavailable["inferred"], serde_json::json!([]));
    assert!(row(&unavailable, &b)["body_digest"].is_null());
}

#[test]
fn shared_briefs_and_slice_references_explain_overlap_without_merging_filings() {
    let repo = Repo::new();
    let (_, a) = journal_artifact(&repo, "one", "plan", "# First\n");
    let (_, b) = journal_artifact(&repo, "two", "plan", "# Second\n");
    slice(&repo, &a, "alpha", "common");
    slice(&repo, &b, "beta", "common");
    slice(&repo, &b, "gamma", "common");
    let view = report(&repo, &[]);
    assert_eq!(view["counts"]["total"], 2);
    assert_eq!(view["counts"]["open_pickup"], 2);
    assert_eq!(view["inferred"][0]["basis"]["rule"], "brief");
    assert_eq!(
        row(&view, &b)["links"]["same_plan_slice"]["common"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        row(&view, &a)["links"]["same_plan_slice"],
        serde_json::json!({})
    );
}

#[test]
fn a_non_git_binding_needs_only_the_matching_project_directory() {
    let repo = Repo::new();
    let project = repo.root.parent().unwrap().join("plain");
    fs::create_dir(&project).unwrap();
    stdout(repo.arc(&project).args(["journal", "bind"]));
    let path = stdout(
        repo.arc(&project)
            .args(["journal", "todo", "plain", "--title", "Own"]),
    );
    let other = Path::new(path.trim())
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("unrelated");
    fs::create_dir(&other).unwrap();
    fs::create_dir(other.join("bindings.jsonl")).unwrap();
    let view = json_stdout(repo.arc(&project).args(["journal", "reconcile", "--json"]));
    assert_eq!(view["counts"]["total"], 1);
    assert_eq!(view["items"][0]["effective_title"], "Own");
    assert_eq!(view["coverage"]["ledger"], "absent");
}

#[test]
fn historical_source_matches_require_both_origin_and_key() {
    let repo = Repo::new();
    let (dir, a) = journal_artifact(&repo, "alpha", "todo", "# First\n");
    let (_, b) = journal_artifact(&repo, "beta", "todo", "# Second\n");
    let (_, c) = journal_artifact(&repo, "gamma", "todo", "# Third\n");
    let (_, d) = journal_artifact(&repo, "delta", "todo", "# Fourth\n");
    let mut events = journal_event_log(&dir);
    for e in events.iter_mut().filter(|e| e["event"] == "note") {
        e["source"] = serde_json::json!({"harness":"miner","session":if e["file"]==c {"other"} else {"one"},
            "ts":if e["file"]==a {"2026-01-01T00:00:00Z"} else {"2026-06-01T00:00:00Z"}});
        e["item_key"] = if e["file"] == d {
            "different"
        } else {
            "shared"
        }
        .into();
    }
    fs::write(
        dir.join("events.jsonl"),
        events.iter().map(|e| format!("{e}\n")).collect::<String>(),
    )
    .unwrap();
    let view = report(&repo, &[]);
    let matches = view["inferred"].as_array().unwrap();
    assert_eq!(matches.len(), 1, "{view}");
    assert_eq!(matches[0]["basis"]["rule"], "keyed-source");
    assert_eq!(matches[0]["files"], serde_json::json!([a, b]));
    assert_eq!(view["counts"]["total"], 4);
}

#[test]
fn history_joins_archived_rejection_and_kept_claims_without_reviving_work() {
    let repo = Repo::new();
    let (dir, source) = journal_artifact(&repo, "finding", "incident", "# Counterexample\n");
    let (_, decision) = journal_artifact(
        &repo,
        "choice",
        "decision",
        "# Rejected\nCannot preserve order.\n",
    );
    let (_, residual) = journal_artifact(&repo, "remaining", "todo", "# Retest ordering\n");
    let (_, context) = journal_artifact(&repo, "choice", "conclusion", "# Another scope\n");
    let (_, plan) = journal_artifact(&repo, "attempt", "todo", "# Try ordering\n");
    let change = begin_without_checkout(&repo, "attempt", &["--from-journal", &plan]);
    for (kind, text) in [
        ("rejected", "lost descending order"),
        ("hypothesis", "maybe stable"),
        ("constraint", "preserve duplicates"),
    ] {
        stdout(
            repo.arc(&repo.root)
                .args(["keep", &change, "--kind", kind, "--body", text]),
        );
    }
    stdout(repo.arc(&repo.root).args(["close", &change, "--abandoned"]));
    stdout(repo.arc(&repo.root).args(["journal", "archive", &plan]));
    let before = report(&repo, &[&plan, "--history"]);
    let prior = &before["history"]["changes"][0];
    assert_eq!(prior["closure"], "abandoned");
    assert_eq!(prior["kept"][1]["kind"], "hypothesis");
    assert_eq!(prior["kept"][1]["basis"], "claim");
    let event = prior["kept"][2]["event_id"].as_str().unwrap();
    stdout(repo.arc(&repo.root).args(["journal", "archive", &decision]));
    let target = report(&repo, &[&decision]);
    let basis = row(&target, &decision)["body_digest"].as_str().unwrap();
    let append = |change: &str, event: &str| {
        let mut cmd = repo.arc(&repo.root);
        cmd.args([
            "journal",
            "append",
            &source,
            "--relation",
            "partial",
            "--ref",
            &decision,
            "--basis",
            basis,
            "--cite-change",
            change,
            "--cite-event",
            event,
            "--reason",
            "Only covers ascending order",
            "--portion",
            "ascending",
            "--residual",
            &residual,
            "--condition",
            "if stability holds",
            "--body-file",
            "-",
        ])
        .write_stdin("Synthetic finding.");
        cmd
    };
    append(&change, "missing").assert().failure();
    append("../other", event).assert().failure();
    let written = stdout(&mut append(&change, event));
    let id = written.split_whitespace().last().unwrap();
    for selector in [
        &[&decision[..], "--context-topic", "choice"][..],
        &[id],
        &["--cite-change", &change, "--cite-event", event],
    ] {
        let mut args = vec!["--history"];
        args.extend(selector);
        let view = report(&repo, &args);
        let history = &view["history"];
        assert_eq!(history["relations"].as_array().unwrap().len(), 1);
        assert_eq!(history["relations"][0]["standing"], "recorded", "{view}");
        assert_eq!(history["relations"][0]["ledger_event_found"], true);
        assert_eq!(history["relations"][0]["relation"]["residual"], residual);
        assert_eq!(history["artifacts"][&decision]["storage"], "archived");
        assert!(history["artifacts"][&decision]["excerpt"]["text"]
            .as_str()
            .unwrap()
            .contains("Cannot preserve order"));
        assert_eq!(
            history["changes"][0]["kept"][0]["body"]["text"],
            "lost descending order"
        );
        assert_eq!(history["acceptance"], "unknown");
        if selector.len() == 3 {
            assert!(history["possible_context"].to_string().contains(&context));
        }
    }
    let rendered =
        stdout(
            repo.arc(&repo.root)
                .args(["journal", "reconcile", &decision, "--history"]),
        );
    assert!(
        rendered.contains("lost descending order")
            && rendered.contains("Only covers ascending order")
    );
    assert_eq!(row(&report(&repo, &[&residual]), &residual)["fate"], "open");
    fs::write(repo.root.join(".git/config"), "[bad\n").unwrap();
    let broken = json_stdout(repo.arc(&repo.root).env("ARC_JOURNAL_DIR", &dir).args([
        "journal",
        "reconcile",
        id,
        "--history",
        "--json",
    ]));
    assert_eq!(broken["coverage"]["ledger"], "unreadable");
    assert_eq!(broken["history"]["relations"][0]["standing"], "unknown");
    assert_eq!(
        broken["history"]["relations"][0]["relation"]["condition"],
        "if stability holds"
    );
}

#[test]
fn typed_history_refuses_foreign_or_ambiguous_entries_and_preserves_conflicts() {
    let repo = Repo::new();
    let (dir, source) = journal_artifact(&repo, "finding", "incident", "# Finding\n");
    let (_, target) = journal_artifact(&repo, "target", "discussion", "# Discuss\n");
    stdout(
        repo.arc(&repo.root)
            .args(["journal", "evidence", &target, "--body-file", "-"])
            .write_stdin("Hypothesis"),
    );
    let shown = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "show", &target, "--json"]),
    );
    let id = shown["evidence"][0]["id"].as_str().unwrap();
    let addr = format!("{target}#{id}");
    let view = report(&repo, &[&target]);
    let basis = row(&view, &target)["body_digest"].as_str().unwrap();
    let submit = |reference: &str, kind: &str| {
        let mut cmd = repo.arc(&repo.root);
        cmd.args([
            "journal",
            "evidence",
            &source,
            "--relation",
            kind,
            "--ref",
            reference,
            "--basis",
            basis,
            "--reason",
            "Claim",
            "--body-file",
            "-",
        ])
        .write_stdin("Evidence");
        cmd
    };
    for invalid in [
        format!("other::{addr}"),
        format!("../{addr}"),
        format!("{target}#evd-{}", "0".repeat(26)),
    ] {
        submit(&invalid, "supports").assert().failure();
    }
    submit(&addr, "partial").assert().failure();
    for kind in ["supports", "contradicts"] {
        stdout(&mut submit(&addr, kind));
    }
    for subject in [id, &addr, &target] {
        let shown = json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "show", subject, "--json"]),
        );
        assert_eq!(shown["cited_by"].as_array().unwrap().len(), 2);
        let history = report(&repo, &[subject, "--history"]);
        assert_eq!(
            history["history"]["relations"][0]["relation"]["kind"],
            "contradicts"
        );
        assert_eq!(
            history["history"]["relations"][1]["relation"]["kind"],
            "supports"
        );
    }
    let summary =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &target, "--json"]),
        );
    assert_eq!(summary["cited_by"].as_array().unwrap().len(), 2);
    assert_eq!(summary["positions"], 0);
    stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "retract",
                &target,
                "--target",
                id,
                "--body-file",
                "-",
            ])
            .write_stdin("Wrong premise"),
    );
    submit(&addr, "revisit")
        .assert()
        .failure()
        .stderr(predicates::str::contains("stale evidence basis"));
    let history = report(&repo, &[id, "--history"]);
    assert_eq!(history["history"]["relations"][0]["comparison"], "amended");
    assert_eq!(history["history"]["relations"][0]["target_retracted"], true);
    fs::remove_file(dir.join(&target)).unwrap();
    repo.arc(&repo.root)
        .args(["journal", "doctor"])
        .assert()
        .failure();
    let missing = report(&repo, &[&source, "--history"]);
    assert_eq!(missing["history"]["relations"][0]["standing"], "unknown");
    assert_eq!(missing["partial"], true);
}

#[test]
fn distinct_judgment_excludes_only_the_unchanged_pair() {
    let repo = Repo::new();
    let (_, source) = journal_artifact(&repo, "one", "todo", "# Same\n");
    let (_, target) = journal_artifact(&repo, "two", "todo", "# Same\n");
    let (_, other) = journal_artifact(&repo, "three", "todo", "# Same\n");
    let observed = report(&repo, &[&target]);
    let basis = row(&observed, &target)["body_digest"].as_str().unwrap();
    stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "append",
                &source,
                "--relation",
                "distinct",
                "--ref",
                &target,
                "--basis",
                basis,
                "--reason",
                "Different users",
                "--body-file",
                "-",
            ])
            .write_stdin("Compare scopes"),
    );
    let view = report(&repo, &[&source]);
    assert_eq!(view["distinct_pairs"][0]["target"], target);
    assert!(view["hints"][0]["files"].to_string().contains(&other));
    assert!(!view["hints"][0]["files"].to_string().contains(&target));
    assert_eq!(
        report(&repo, &[])["hints"][0]["excluded_pairs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    stdout(
        repo.arc(&repo.root)
            .args(["journal", "append", &source, "--body-file", "-"])
            .write_stdin("Scope changed"),
    );
    let after = report(&repo, &[&source]);
    assert!(after["distinct_pairs"].as_array().unwrap().is_empty());
    assert!(after["hints"][0]["files"].to_string().contains(&target));
}

#[test]
fn history_preserves_each_answer_and_the_standing_settlement() {
    let repo = Repo::new();
    let (dir, file) = journal_artifact(&repo, "choice", "discussion", "# Choose\n");
    stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "question",
                &file,
                "--placement",
                "opening",
                "--option",
                "a",
                "--option",
                "b",
                "--body-file",
                "-",
            ])
            .write_stdin("Which?"),
    );
    let events = journal_event_log(&dir);
    let question = events.last().unwrap()["question_id"].as_str().unwrap();
    for choice in ["a", "b"] {
        stdout(
            repo.arc(&repo.root)
                .args([
                    "journal",
                    "answer",
                    &file,
                    "--question",
                    question,
                    "--option",
                    choice,
                    "--body-file",
                    "-",
                ])
                .write_stdin("Reason"),
        );
        if choice == "a" {
            stdout(
                repo.arc(&repo.root)
                    .args([
                        "journal",
                        "retract",
                        &file,
                        "--target",
                        &format!("answer:{question}"),
                        "--body-file",
                        "-",
                    ])
                    .write_stdin("New evidence"),
            );
        }
    }
    let before = fs::read(dir.join("events.jsonl")).unwrap();
    let view = report(&repo, &[question, "--history"]);
    let rows = &view["history"]["artifacts"][&file]["records"];
    assert_eq!(rows[0]["standing_answer"][0], "b");
    assert_eq!(rows[1]["standing"], false);
    assert_eq!(rows[2]["settlement"], rows[1]["settlement"]);
    assert_eq!(rows[3]["standing"], true);
    assert_ne!(rows[3]["settlement"], rows[1]["settlement"]);
    assert_eq!(view["coverage"]["bodies_read"], 1);
    assert_eq!(before, fs::read(dir.join("events.jsonl")).unwrap());
}

#[test]
fn bounded_history_names_omissions_and_never_follows_a_second_link() {
    let repo = Repo::new();
    let (_, a) = journal_artifact(
        &repo,
        "one",
        "todo",
        &format!("# One\n{}", "λ".repeat(1100)),
    );
    let (_, b) = journal_artifact(&repo, "two", "todo", "# Two\n");
    let (_, c) = journal_artifact(&repo, "three", "todo", "# Three\n");
    for (source, target, count) in [(&b, &c, 1), (&a, &b, 21)] {
        let view = report(&repo, &[target]);
        let basis = row(&view, target)["body_digest"].as_str().unwrap();
        for _ in 0..count {
            stdout(
                repo.arc(&repo.root)
                    .args([
                        "journal",
                        "evidence",
                        source,
                        "--relation",
                        "revisit",
                        "--ref",
                        target,
                        "--basis",
                        basis,
                        "--reason",
                        "Check later",
                        "--body-file",
                        "-",
                    ])
                    .write_stdin("Evidence"),
            );
        }
    }
    let view = report(&repo, &[&a, "--history"]);
    assert_eq!(view["coverage"]["bodies_read"], 2);
    assert_eq!(
        view["history"]["artifacts"][&a]["excerpt"]["truncated"],
        true
    );
    assert!(view["history"]["artifacts"].get(&c).is_none());
    assert_eq!(view["history"]["relations"].as_array().unwrap().len(), 20);
    assert!(view["coverage"]["gaps"]
        .to_string()
        .contains("1 links omitted"));
    assert_eq!(view["partial"], true);
}

/// Claim: `journal reconcile --history` expands `decision_basis.resolves` in
/// one hop and exposes `decision_basis` on both the artifact summary and the
/// underlying event records.
#[test]
fn reconcile_history_expands_and_surfaces_decision_basis() {
    let repo = Repo::new();
    let disc = Path::new(
        stdout(
            repo.arc(&repo.root)
                .args([
                    "journal",
                    "note",
                    "reconcile-basis",
                    "--kind",
                    "discussion",
                    "--body-file",
                    "-",
                ])
                .write_stdin("# Reconcile basis\n\nOpen question.\n"),
        )
        .lines()
        .last()
        .unwrap()
        .trim(),
    )
    .file_name()
    .unwrap()
    .to_string_lossy()
    .to_string();

    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &disc,
            "--stance",
            "for",
            "--body-file",
            "-",
        ])
        .env("ARC_HARNESS", "claude")
        .env("ARC_SESSION", "s-opus")
        .env("ARC_MODEL", "claude-opus-4-6")
        .write_stdin("Option one.\n")
        .assert()
        .success();

    let dir = PathBuf::from(stdout(repo.arc(&repo.root).args(["journal", "dir"])).trim());
    let pos1 = fs::read_to_string(dir.join("events.jsonl"))
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .rev()
        .find(|e| e["event"] == "position")
        .unwrap()["position_id"]
        .as_str()
        .unwrap()
        .to_string();

    repo.arc(&repo.root)
        .args(["journal", "position", &disc, "--accepts", &pos1])
        .env("ARC_HARNESS", "codex")
        .env("ARC_SESSION", "s-sol")
        .env("ARC_MODEL", "gpt-6.2-sol")
        .assert()
        .success();

    let decision = Path::new(
        stdout(
            repo.arc(&repo.root)
                .args([
                    "journal",
                    "decision",
                    "reconcile-verdict",
                    "--resolves",
                    &disc,
                    "--basis",
                    "agreed",
                    "--rounds",
                    "2",
                    "--scope",
                    "plan-only",
                    "--body-file",
                    "-",
                ])
                .write_stdin("# Reconcile verdict\n\nAgreed in round 2.\n"),
        )
        .lines()
        .last()
        .unwrap()
        .trim(),
    )
    .file_name()
    .unwrap()
    .to_string_lossy()
    .to_string();

    let view = report(&repo, &[&decision, "--history"]);
    assert!(
        view["history"]["artifacts"].get(&disc).is_some(),
        "expected resolved discussion in history expansion: {view}"
    );
    assert_eq!(
        view["history"]["artifacts"][&decision]["decision_basis"]["basis"],
        "agreed"
    );
    assert_eq!(
        view["history"]["artifacts"][&decision]["decision_basis"]["scope"],
        "plan-only"
    );
    assert_eq!(
        view["history"]["artifacts"][&decision]["decision_basis"]["accepted_position"]["id"],
        pos1
    );
    assert!(view["history"]["artifacts"][&decision]["records"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["event"] == "note" && r["decision_basis"]["basis"] == "agreed"));
}
