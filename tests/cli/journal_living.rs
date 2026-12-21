use super::common::*;

fn append(repo: &Repo, verb: &str, file: &str, body: &str, title: Option<&str>) -> String {
    let mut cmd = repo.arc(&repo.root);
    cmd.args(["journal", verb, file, "--body-file", "-"]);
    if let Some(title) = title {
        cmd.args(["--title", title]);
    }
    stdout(cmd.write_stdin(body));
    let dir = PathBuf::from(stdout(repo.arc(&repo.root).args(["journal", "dir"])).trim());
    journal_event_log(&dir)
        .iter()
        .rev()
        .find(|event| event["event"] == "evidence")
        .and_then(|event| event["evidence_id"].as_str())
        .unwrap()
        .to_string()
}

/// Claim: `append --title` writes the title after the heading's writer and
/// time, records it on the event, and leaves the block addressable by its
/// ID, so `show <id>`, `show --json` and `doctor` all keep working. Rejects a
/// title that breaks the heading grammar readers key on.
#[test]
fn a_titled_block_keeps_its_id_addressable() {
    let repo = Repo::new();
    let (dir, file) = journal_artifact(&repo, "rendering-levels", "note", "# Rendering levels\n");
    let id = append(
        &repo,
        "append",
        &file,
        "Wayland compositors differ in damage tracking.\n",
        Some("Compositor findings"),
    );

    let body = fs::read_to_string(dir.join(&file)).unwrap();
    let heading = body
        .lines()
        .find(|line| line.starts_with(&format!("### Evidence {id} (")))
        .unwrap();
    assert!(heading.ends_with("): Compositor findings"), "{heading}");
    let event = journal_event_log(&dir)
        .into_iter()
        .find(|event| event["evidence_id"] == id.as_str())
        .unwrap();
    assert_eq!(event["title"], "Compositor findings");

    let entry = stdout(repo.arc(&repo.root).args(["journal", "show", &id]));
    assert!(entry.contains("damage tracking"), "{entry}");
    let shown = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "show", &file, "--json"]),
    );
    assert_eq!(shown["evidence"][0]["id"], id.as_str());
    assert_eq!(shown["evidence"][0]["title"], "Compositor findings");
    repo.arc(&repo.root)
        .args(["journal", "doctor"])
        .assert()
        .success();
}

/// Claim: `append` is the `evidence` command under another name; an
/// untitled block is unchanged. Rejects an alias that writes a different
/// record from the command it names.
#[test]
fn append_and_evidence_write_the_same_record() {
    let repo = Repo::new();
    let (dir, file) = journal_artifact(&repo, "alias", "note", "# Alias\n");
    let first = append(&repo, "evidence", &file, "One.\n", None);
    let second = append(&repo, "append", &file, "Two.\n", None);
    let body = fs::read_to_string(dir.join(&file)).unwrap();
    for id in [&first, &second] {
        let heading = body
            .lines()
            .find(|line| line.starts_with(&format!("### Evidence {id} (")))
            .unwrap();
        assert!(heading.ends_with(')'), "{heading}");
    }
    let events: Vec<_> = journal_event_log(&dir)
        .into_iter()
        .filter(|event| event["event"] == "evidence")
        .collect();
    assert_eq!(events.len(), 2);
    assert!(events.iter().all(|event| event.get("title").is_none()));
}

/// Claim: a block title is corrected through `journal correct`, and every
/// view reads the corrected title. Rejects a title that is permanent once
/// mistyped.
#[test]
fn a_block_title_is_corrected_in_place_of_rewriting() {
    let repo = Repo::new();
    let (_, file) = journal_artifact(&repo, "typo", "note", "# Typo\n");
    let id = append(&repo, "append", &file, "Body.\n", Some("Compsitor"));
    stdout(repo.arc(&repo.root).args([
        "journal",
        "correct",
        &file,
        "--target",
        &id,
        "--field",
        "title",
        "--value",
        "Compositor",
        "--note",
        "spelling",
    ]));
    let shown = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "show", &file, "--json"]),
    );
    assert_eq!(shown["evidence"][0]["title"], "Compositor");
    stdout(repo.arc(&repo.root).args(["journal", "pin", &file]));
    let pins = json_stdout(repo.arc(&repo.root).args(["journal", "pins", "--json"]));
    assert_eq!(pins["pins"][0]["last_block"]["title"], "Compositor");
}

/// Claim: a title shares the heading line, so it must be one nonempty line.
/// Rejects a title that would split the heading and orphan the block.
#[test]
fn a_block_title_is_one_line() {
    let repo = Repo::new();
    let (dir, file) = journal_artifact(&repo, "lines", "note", "# Lines\n");
    for title in ["two\nlines", "   "] {
        repo.arc(&repo.root)
            .args([
                "journal",
                "append",
                &file,
                "--body-file",
                "-",
                "--title",
                title,
            ])
            .write_stdin("Body.\n")
            .assert()
            .failure();
    }
    assert!(!fs::read_to_string(dir.join(&file))
        .unwrap()
        .contains("### Evidence"));
}

const ORIGIN: &str = "harness=miner session=recording ts=2026-01-02T03:04:05Z turn=3";

fn evidence_request(repo: &Repo, file: &str, key: &str, body: &str) -> AssertCommand {
    let mut cmd = repo.arc(&repo.root);
    cmd.args([
        "journal",
        "evidence",
        file,
        "--source",
        ORIGIN,
        "--item-key",
        key,
        "--body-file",
        "-",
    ])
    .write_stdin(body.to_string());
    cmd
}

fn inventory(dir: &Path, files: &[&str]) -> Vec<Vec<u8>> {
    std::iter::once("events.jsonl")
        .chain(files.iter().copied())
        .map(|name| fs::read(dir.join(name)).unwrap())
        .collect()
}

#[test]
fn keyed_evidence_retries_return_the_original_receipt_across_targets_and_writers() {
    let repo = Repo::new();
    let (dir, first) = journal_artifact(&repo, "original", "todo", "# Original\n");
    let (_, other) = journal_artifact(&repo, "different", "todo", "# Different\n");
    let body = "  Observation λ\n";
    let output = stdout(
        evidence_request(&repo, &first, "finding", body)
            .env("ARC_SESSION", "finder")
            .args(["--title", "  Signal  "]),
    );
    let events = journal_event_log(&dir);
    let event = events.last().unwrap();
    let id = event["evidence_id"].as_str().unwrap();
    assert_eq!(output, format!("recorded: {first} [open] {id}\n"));
    assert_eq!(event["session"], "finder");
    assert_eq!(event["source"]["turn"], 3);
    assert_eq!(event["source"]["session"], "recording");
    assert_eq!(event["item_key"], "finding");
    assert!(event["evidence_payload_digest"]
        .as_str()
        .unwrap()
        .starts_with("sha256:"));
    let before = inventory(&dir, &[&first, &other]);
    for file in [&first, &other] {
        let repeated = stdout(
            repo.arc(&repo.root)
                .args([
                    "journal",
                    "append",
                    file,
                    "--source",
                    "harness=miner session=recording ts=2026-02-03T00:00:00Z",
                    "--item-key",
                    "finding",
                    "--body-file",
                    "-",
                    "--title",
                    "Signal",
                ])
                .write_stdin(format!("{body}\n")),
        );
        assert_eq!(repeated, format!("existing: {first} [open] {id}\n"));
    }
    for (title, text) in [("Signal", "Observation λ"), ("Changed", body)] {
        evidence_request(&repo, &other, "finding", text)
            .args(["--title", title])
            .assert()
            .failure()
            .stderr(
                predicates::str::contains("conflicting evidence payload")
                    .and(predicates::str::contains(id)),
            );
    }
    let source = json_stdout(repo.arc(&repo.root).args([
        "journal",
        "source",
        "--harness",
        "miner",
        "--session",
        "recording",
        "--item-key",
        "finding",
        "--json",
    ]));
    assert_eq!(source["items"].as_array().unwrap().len(), 1);
    let item = &source["items"][0];
    assert_eq!(item["file"], first);
    assert_eq!(item["disposition"], "open");
    assert_eq!(item["events"].as_array().unwrap().len(), 1);
    assert_eq!(item["events"][0]["evidence_id"], id);
    assert_eq!(item["events"][0]["recorded_by"]["session"], "finder");
    let filed = json_stdout(repo.arc(&repo.root).args([
        "journal",
        "list",
        "--filed",
        "--session",
        "recording",
        "--json",
    ]));
    let group = &filed["sessions"][0];
    assert_eq!(group["session"], "session-a");
    assert_eq!(group["items"][0]["file"], first);
    assert_eq!(group["items"][0]["sources"][0]["item_key"], "finding");
    assert_eq!(group["items"][0]["evidence"], 1);
    let shown = json_stdout(repo.arc(&repo.root).args(["journal", "show", id, "--json"]));
    assert_eq!(shown["recorded_by"]["session"], "finder");
    assert_eq!(shown["entry"]["source"], event["source"]);
    assert_eq!(shown["entry"]["item_key"], "finding");
    assert_eq!(inventory(&dir, &[&first, &other]), before);
}

#[test]
fn keyed_evidence_parallel_targets_share_one_block_and_event() {
    use std::io::Write;
    let repo = Repo::new();
    let (dir, one) = journal_artifact(&repo, "one", "todo", "# One\n");
    let (_, two) = journal_artifact(&repo, "two", "todo", "# Two\n");
    let mut children: Vec<_> = [&one, &two, &one, &two]
        .into_iter()
        .map(|file| {
            repo.spawn_arc_piped(
                &repo.root,
                &[
                    "journal",
                    "evidence",
                    file,
                    "--source",
                    ORIGIN,
                    "--item-key",
                    "race",
                    "--body-file",
                    "-",
                ],
            )
        })
        .collect();
    for child in &mut children {
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"Shared observation.\n")
            .unwrap();
    }
    let responses: Vec<_> = children
        .into_iter()
        .map(|child| {
            let output = child.wait_with_output().unwrap();
            assert!(output.status.success(), "{output:?}");
            String::from_utf8(output.stdout).unwrap()
        })
        .collect();
    assert_eq!(
        responses
            .iter()
            .filter(|line| line.starts_with("recorded:"))
            .count(),
        1
    );
    let events = journal_event_log(&dir);
    assert_eq!(
        events
            .iter()
            .filter(|event| event["event"] == "evidence")
            .count(),
        1
    );
    let event = events.last().unwrap();
    let id = event["evidence_id"].as_str().unwrap();
    let file = event["file"].as_str().unwrap();
    for response in responses {
        assert!(
            response.ends_with(&format!("{file} [open] {id}\n")),
            "{response}"
        );
    }
    for name in [&one, &two] {
        let body = fs::read_to_string(dir.join(name)).unwrap();
        assert_eq!(
            body.matches("### Evidence").count(),
            usize::from(name == file)
        );
    }
}

#[test]
fn keyed_evidence_recovers_the_prepared_receipt_before_checking_a_different_target() {
    let repo = Repo::new();
    let (dir, one) = journal_artifact(&repo, "one", "todo", "# One\n");
    let (_, two) = journal_artifact(&repo, "two", "todo", "# Two\n");
    let log = dir.join("events.jsonl");
    let before = fs::read_to_string(&log).unwrap();
    let original = fs::read_to_string(dir.join(&one)).unwrap();
    let first = stdout(&mut evidence_request(&repo, &one, "retry", "Observation."));
    let after = fs::read_to_string(&log).unwrap();
    let published = fs::read_to_string(dir.join(&one)).unwrap();
    let digest = |s: &str| format!("sha256:{}", hex::encode(Sha256::digest(s.as_bytes())));
    let pending = dir.join("exchange/pending.json");
    let transaction = serde_json::json!({
        "bodies": [{"file":one, "storage":"hot", "body":published, "digest":digest(&published), "events":[]}],
        "body_bases":[digest(&original)], "events": after, "events_basis":before
    });
    let expected = inventory(&dir, &[&one, &two]);
    // Replay each durable cut with the writer's actual block, log and identity.
    for (body, events) in [
        (&original, &before),
        (&published, &before),
        (&published, &after),
    ] {
        fs::write(dir.join(&one), body).unwrap();
        fs::write(&log, events).unwrap();
        fs::write(&pending, serde_json::to_vec(&transaction).unwrap()).unwrap();
        let retry = stdout(
            evidence_request(&repo, &two, "retry", "Observation.").env("ARC_SESSION", "later"),
        );
        assert_eq!(retry, first.replace("recorded:", "existing:"));
        assert_eq!(inventory(&dir, &[&one, &two]), expected);
        assert!(!pending.exists());
    }
    fs::write(&log, &before).unwrap();
    fs::write(dir.join(&one), format!("{published}unexpected")).unwrap();
    fs::write(&pending, serde_json::to_vec(&transaction).unwrap()).unwrap();
    let changed = inventory(&dir, &[&one, &two]);
    evidence_request(&repo, &two, "retry", "Observation.")
        .assert()
        .failure()
        .stderr(predicates::str::contains("recovery refuses"));
    assert_eq!(inventory(&dir, &[&one, &two]), changed);
    assert!(pending.exists());
}

#[test]
fn keyed_evidence_honors_filings_and_refuses_bad_input_or_a_detached_receipt() {
    let repo = Repo::new();
    let (dir, file) = journal_artifact(&repo, "target", "todo", "# Target\n");
    let filed = stdout(repo.arc(&repo.root).args([
        "journal",
        "todo",
        "owner",
        "--title",
        "Owner",
        "--source",
        ORIGIN,
        "--item-key",
        "filed",
    ]));
    let owner = Path::new(filed.trim())
        .file_name()
        .unwrap()
        .to_str()
        .unwrap();
    let before = inventory(&dir, &[&file, owner]);
    assert_eq!(
        stdout(&mut evidence_request(&repo, &file, "filed", "Ignore.")),
        format!("existing: {owner} [open]\n")
    );
    for key in ["", " two", "two words", "two\n"] {
        evidence_request(&repo, &file, key, "Invalid")
            .assert()
            .failure();
    }
    for args in [
        vec!["--item-key", "missing"],
        vec![
            "--source",
            "harness=miner session=recording",
            "--item-key",
            "missing",
        ],
        vec![
            "--source",
            "harness=miner session=recording ts=disabled",
            "--item-key",
            "invalid",
        ],
    ] {
        repo.arc(&repo.root)
            .args(["journal", "evidence", &file, "--body-file", "-"])
            .args(args)
            .write_stdin("Invalid")
            .assert()
            .failure();
    }
    for text in ["### Position\nfor", "### Evidence evd-broken\nForged."] {
        evidence_request(&repo, &file, "bad-block", text)
            .assert()
            .failure();
    }
    assert_eq!(inventory(&dir, &[&file, owner]), before);
    let receipt = stdout(&mut evidence_request(&repo, &file, "item", "Observation."));
    let duplicate = stdout(repo.arc(&repo.root).args([
        "journal",
        "todo",
        "later",
        "--title",
        "Later",
        "--source",
        ORIGIN,
        "--item-key",
        "item",
    ]));
    assert_eq!(duplicate, receipt.replace("recorded:", "existing:"));
    let body = fs::read_to_string(dir.join(&file)).unwrap();
    for broken in [
        body.replace("Observation.", "Changed."),
        "# Detached\n".to_string(),
        format!("{body}{body}"),
    ] {
        fs::write(dir.join(&file), broken).unwrap();
        let damaged = inventory(&dir, &[&file, owner]);
        evidence_request(&repo, owner, "item", "Observation.")
            .assert()
            .failure()
            .stderr(predicates::str::contains("cannot verify evidence"));
        assert_eq!(inventory(&dir, &[&file, owner]), damaged);
        repo.arc(&repo.root)
            .args(["journal", "doctor"])
            .assert()
            .failure();
    }
}

#[test]
fn keyed_evidence_history_survives_consumption_retraction_and_archival() {
    let repo = Repo::new();
    let (dir, file) = journal_artifact(&repo, "history", "todo", "# History\n");
    let first = stdout(&mut evidence_request(&repo, &file, "key", "Observation."));
    let id = first.split_whitespace().last().unwrap();
    stdout(
        repo.arc(&repo.root)
            .args(["journal", "consume", &file, "--outcome", "done"]),
    );
    evidence_request(&repo, &file, "new", "No.")
        .assert()
        .failure()
        .stderr(predicates::str::contains("consumed"));
    stdout(repo.arc(&repo.root).args(["journal", "archive", &file]));
    stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "retract",
                &file,
                "--target",
                id,
                "--body-file",
                "-",
            ])
            .write_stdin("Withdrawn."),
    );
    let before = fs::read(dir.join("events.jsonl")).unwrap();
    let retry = stdout(&mut evidence_request(&repo, &file, "key", "Observation."));
    assert_eq!(retry, format!("existing: {file} [consumed:done] {id}\n"));
    let shown = json_stdout(repo.arc(&repo.root).args(["journal", "show", id, "--json"]));
    assert_eq!(shown["storage"], "cold");
    assert_eq!(shown["retracted"], true);
    assert_eq!(fs::read(dir.join("events.jsonl")).unwrap(), before);
    repo.arc(&repo.root)
        .args(["journal", "doctor"])
        .assert()
        .success();
}

/// A filing already past its optimistic lookup must observe an evidence
/// receipt published before it obtains the transition lock.
#[cfg(debug_assertions)]
#[test]
fn keyed_evidence_wins_against_a_filing_waiting_for_publication() {
    let repo = Repo::new();
    let (dir, file) = journal_artifact(&repo, "existing", "todo", "# Existing\n");
    let held = fs::File::open(dir.join(".locks/transition.lock")).unwrap();
    held.lock().unwrap();
    let mut filing = spawn_arc_paused_on_lock(
        &repo,
        &repo.root,
        &[
            "journal",
            "todo",
            "competing",
            "--title",
            "Competing",
            "--source",
            ORIGIN,
            "--item-key",
            "race",
        ],
        "transition",
        &[],
    );
    held.unlock().unwrap();
    let receipt = stdout(&mut evidence_request(&repo, &file, "race", "Observed."));
    let before = inventory(&dir, &[&file]);
    release_lock_wait(&mut filing);
    let output = filing.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        receipt.replace("recorded:", "existing:")
    );
    assert_eq!(inventory(&dir, &[&file]), before);
    assert!(!fs::read_dir(dir).unwrap().any(|entry| entry
        .unwrap()
        .file_name()
        .to_string_lossy()
        .contains("competing")));
}

#[test]
fn keyed_evidence_refuses_orphans_but_recovers_open_fences_and_recorded_redactions() {
    let repo = Repo::new();
    let (dir, file) = journal_artifact(&repo, "open-fence", "todo", "# Open\n\n```\n");
    let (_, orphan) = journal_artifact(
        &repo,
        "orphan",
        "todo",
        "# Orphan\n\n### Evidence evd-broken\n\nSecret.",
    );
    let before = inventory(&dir, &[&orphan]);
    evidence_request(&repo, &orphan, "original", "Secret.")
        .assert()
        .failure()
        .stderr(predicates::str::contains("unrecorded evidence block"));
    assert_eq!(inventory(&dir, &[&orphan]), before);
    let receipt = stdout(&mut evidence_request(
        &repo,
        &file,
        "original",
        "Secret.\n```",
    ));
    append(&repo, "append", &file, "Another observation.", None);
    stdout(repo.arc(&repo.root).args([
        "journal",
        "redact",
        &file,
        "--replace",
        "Secret.",
        "--with",
        "Removed.",
        "--reason",
        "Private",
    ]));
    let before = inventory(&dir, &[&file]);
    assert_eq!(
        stdout(&mut evidence_request(
            &repo,
            &file,
            "original",
            "Secret.\n```"
        )),
        receipt.replace("recorded:", "existing:")
    );
    assert_eq!(inventory(&dir, &[&file]), before);
    assert!(!fs::read_to_string(dir.join(&file))
        .unwrap()
        .contains("Secret."));
}

#[test]
fn keyed_evidence_preserves_legacy_associations_and_keyless_append_semantics() {
    let repo = Repo::new();
    let (dir, file) = journal_artifact(&repo, "legacy", "todo", "# Legacy\n");
    for _ in 0..2 {
        stdout(
            repo.arc(&repo.root)
                .args([
                    "journal",
                    "evidence",
                    &file,
                    "--source",
                    ORIGIN,
                    "--body-file",
                    "-",
                ])
                .write_stdin("Another observation."),
        );
    }
    let mut events = journal_event_log(&dir);
    assert_eq!(events.len(), 3);
    assert_ne!(events[1]["evidence_id"], events[2]["evidence_id"]);
    assert!(events[1].get("evidence_payload_digest").is_none());
    // Pre-digest events retain their original association. No payload can be inferred.
    events[1]["item_key"] = "legacy".into();
    let log: String = events.iter().map(|e| format!("{e}\n")).collect();
    fs::write(dir.join("events.jsonl"), &log).unwrap();
    let before = inventory(&dir, &[&file]);
    let receipt = stdout(&mut evidence_request(
        &repo,
        &file,
        "legacy",
        "A later reading.",
    ));
    assert!(receipt.contains(events[1]["evidence_id"].as_str().unwrap()));
    assert_eq!(inventory(&dir, &[&file]), before);
    repo.arc(&repo.root)
        .args(["journal", "doctor"])
        .assert()
        .success();
}

#[test]
fn typed_evidence_serializes_competing_retries_and_keeps_the_exact_payload() {
    use std::io::Write;
    let repo = Repo::new();
    let (dir, one) = journal_artifact(&repo, "one", "todo", "# One\n");
    let (_, two) = journal_artifact(&repo, "two", "todo", "# Two\n");
    let (_, target) = journal_artifact(&repo, "basis", "decision", "# Why\n");
    let observed =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "reconcile", &target, "--json"]),
        );
    let digest = observed["items"][0]["body_digest"].as_str().unwrap();
    let args = [
        "--relation",
        "supports",
        "--ref",
        &target,
        "--basis",
        digest,
        "--reason",
        "repeatable",
        "--condition",
        "test stable",
    ];
    let children: Vec<_> = [&one, &two, &one, &two]
        .iter()
        .map(|file| {
            let mut request = vec![
                "journal",
                "evidence",
                file.as_str(),
                "--source",
                ORIGIN,
                "--item-key",
                "typed",
                "--body-file",
                "-",
            ];
            request.extend(args);
            repo.spawn_arc_piped(&repo.root, &request)
        })
        .collect();
    let mut children = children;
    for child in &mut children {
        child.stdin.take().unwrap().write_all(b"observed").unwrap();
    }
    let responses: Vec<_> = children
        .into_iter()
        .map(|child| {
            let output = child.wait_with_output().unwrap();
            assert!(output.status.success(), "{output:?}");
            String::from_utf8(output.stdout).unwrap()
        })
        .collect();
    assert_eq!(
        responses
            .iter()
            .filter(|line| line.starts_with("recorded:"))
            .count(),
        1
    );
    let events = journal_event_log(&dir);
    let receipt = events.last().unwrap();
    assert_eq!(events.len(), 4);
    let id = receipt["evidence_id"].as_str().unwrap();
    assert!(responses.iter().all(|line| line.contains(id)));
    let source = receipt["file"].as_str().unwrap();
    let baseline = inventory(&dir, &[&one, &two, &target]);
    let new_digest = format!("sha256:{}", "0".repeat(64));
    for (index, replacement) in [
        (1, "contradicts"),
        (3, &one[..]),
        (5, &new_digest),
        (7, "another"),
        (9, "new"),
    ] {
        let mut changed = args;
        changed[index] = replacement;
        evidence_request(&repo, &one, "typed", "observed")
            .args(changed)
            .assert()
            .failure()
            .stderr(predicates::str::contains("conflicting evidence payload"));
    }
    evidence_request(&repo, &one, "typed", "observed")
        .assert()
        .failure();
    assert_eq!(baseline, inventory(&dir, &[&one, &two, &target]));
    stdout(repo.arc(&repo.root).args([
        "journal", "correct", source, "--target", id, "--field", "title", "--value", "Amended",
    ]));
    stdout(repo.arc(&repo.root).args([
        "journal",
        "correct",
        &target,
        "--target",
        "artifact",
        "--field",
        "title",
        "--value",
        "New basis",
    ]));
    let retry = stdout(
        evidence_request(&repo, &two, "typed", "observed")
            .env("ARC_SESSION", "next")
            .args(args),
    );
    assert_eq!(retry, format!("existing: {source} [open] {id}\n"));
    evidence_request(&repo, &one, "different", "observed")
        .args(args)
        .assert()
        .failure()
        .stderr(predicates::str::contains("stale evidence basis"));
    let source_report = json_stdout(repo.arc(&repo.root).args([
        "journal",
        "source",
        "--harness",
        "miner",
        "--session",
        "recording",
        "--json",
    ]));
    let link = &source_report["items"][0]["events"][0]["link"];
    assert_eq!(link["corrected"][0][1], "Amended");
    assert_eq!(link["source"]["session"], "recording");
    assert_ne!(link["writer"]["session"], "next");
    let filed = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "list", "--filed", "--json"]),
    );
    assert!(filed.to_string().contains(id));
    let shown = json_stdout(repo.arc(&repo.root).args(["journal", "show", id, "--json"]));
    assert_eq!(shown["entry"]["link"]["relation"]["basis"], digest);
    assert_eq!(shown["entry"]["title"], "Amended");
}

#[test]
fn redacted_typed_evidence_still_verifies_the_submitted_relation() {
    let repo = Repo::new();
    let (dir, file) = journal_artifact(&repo, "finding", "todo", "# Findings\n");
    let (_, target) = journal_artifact(&repo, "claim", "decision", "# Reason\n");
    let observed =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "reconcile", &target, "--json"]),
        );
    let digest = observed["items"][0]["body_digest"].as_str().unwrap();
    let submit = || {
        let mut cmd = evidence_request(&repo, &file, "binding", "private observation");
        cmd.args([
            "--relation",
            "contradicts",
            "--ref",
            &target,
            "--basis",
            digest,
            "--reason",
            "Counterexample",
        ]);
        cmd
    };
    let first = stdout(&mut submit());
    stdout(repo.arc(&repo.root).args([
        "journal",
        "redact",
        &file,
        "--replace",
        "private observation",
        "--with",
        "removed",
        "--reason",
        "Privacy",
    ]));
    assert_eq!(
        stdout(&mut submit()),
        first.replace("recorded:", "existing:")
    );
    let mut events = journal_event_log(&dir);
    let relation = events
        .iter_mut()
        .find(|e| e["relation"].is_object())
        .unwrap();
    relation["relation"]["reason"] = "substitution".into();
    fs::write(
        dir.join("events.jsonl"),
        events.iter().map(|e| format!("{e}\n")).collect::<String>(),
    )
    .unwrap();
    let before = inventory(&dir, &[&file, &target]);
    submit().assert().failure();
    repo.arc(&repo.root)
        .args(["journal", "doctor"])
        .assert()
        .failure();
    assert_eq!(before, inventory(&dir, &[&file, &target]));
}

/// Retry identity covers the typed target and observed facts. A version,
/// a path, a malformed build or a reference to a different item cannot
/// establish measured identity.
#[test]
fn deployment_binds_submission_without_changing_plain_or_relation_receipts() {
    use serde_json::json;
    let repo = Repo::new();
    let (dir, file) = journal_artifact(&repo, "installation", "note", "# Notes\n");
    let series = stdout(repo.arc(&repo.root).args([
        "progress", "start", "app", "--title", "App", "--item", "One", "--item", "Two",
    ]));
    let series = series.lines().next().unwrap();
    let digest = json!({"digest":format!("sha256:{}","a".repeat(64))});
    let data = json!({"series":series,"item":"i1","deliverable":"app","destination":"client","at":"2026-01-01T00:00:00Z","observer":"observer","basis":"receipt",
        "fact":{"required":{"expected":digest,"restart":false}}});
    let submit = |key: &str, fields: &serde_json::Value| {
        let mut request = evidence_request(&repo, &file, key, "same text");
        request.args(["--deployment", &fields.to_string()]);
        request
    };
    let written = stdout(&mut submit("intent", &data));
    let id = written.split_whitespace().last().unwrap();
    let mut observed = data.clone();
    observed["fact"] = json!({"observed":{"file":file,"requirement":id,"outcome":"measured","resolved":"client","installed":digest}});
    let receipt = stdout(&mut submit("result", &observed));
    let receipt_id = receipt.split_whitespace().last().unwrap();
    let held = inventory(&dir, &[&file, series]);
    assert!(stdout(submit("result", &observed).env("ARC_ACTOR", "Other")).contains(receipt_id));
    let mut other = observed.clone();
    other["fact"]["observed"]["resolved"] = "other".into();
    submit("result", &other)
        .assert()
        .failure()
        .stderr(predicates::str::contains("conflicting evidence payload"));
    let mut changed = data.clone();
    changed["destination"] = "other".into();
    submit("intent", &changed)
        .assert()
        .failure()
        .stderr(predicates::str::contains("conflicting evidence payload"));
    evidence_request(&repo, &file, "result", "same text")
        .assert()
        .failure();
    submit("invalid", &data)
        .args(["--relation", "supports", "--reason", "test"])
        .assert()
        .failure();
    for (field, value) in [
        ("observer", json!("/private/host")),
        ("basis", json!("")),
        ("item", json!("i2")),
        ("at", json!("2999-01-01T00:00:00Z")),
        ("extra", json!("untyped")),
        (
            "fact",
            json!({"required":{"expected":{"version":"1"},"restart":false}}),
        ),
        (
            "fact",
            json!({"required":{"expected":{"git":{"repository":"app","revision":"a".repeat(40),"tree":"b".repeat(40),"clean":false}},"restart":true}}),
        ),
        (
            "fact",
            json!({"observed":{"file":file,"requirement":id,"outcome":"measured"}}),
        ),
    ] {
        let mut invalid = observed.clone();
        invalid[field] = value;
        submit("invalid", &invalid).assert().failure();
    }
    assert_eq!(held, inventory(&dir, &[&file, series]));
    let show = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "show", receipt_id, "--json"]),
    );
    assert_eq!(show["entry"]["deployment_receipt"]["deployment"], observed);
    let events = journal_event_log(&dir);
    let saved = events.last().unwrap();
    assert!(saved["relation"].is_null());
    assert_ne!(
        saved["evidence_payload_digest"],
        saved["deployment"]["content_digest"]
    );
    assert_eq!(saved["deployment"]["submission"], observed);
    assert!(saved["source"].is_object());
}
