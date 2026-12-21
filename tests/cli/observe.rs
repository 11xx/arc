use super::common::*;

fn recovery_wait_bound() -> Duration {
    Duration::from_secs(if selected_debug_assertions() { 5 } else { 45 })
}

/// Claim: an idle ledger watch reads history once, then sleeps until its
/// timeout. Rejects periodic ledger re-reads even when output stays quiet.
#[test]
fn watch_feed_keeps_idle_ledger_reads_constant() {
    let repo = Repo::new();
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "idle", "--no-worktree"]),
    );
    let counts = repo.home.join("reads.json");
    repo.arc(&repo.root)
        .env("ARC_TEST_LEDGER_READS", &counts)
        .args(["watch", "idle", "--until", "snapshot", "--timeout", "4"])
        .assert()
        .code(2)
        .stdout("timeout: snapshot\n");
    let reads: serde_json::Value = serde_json::from_slice(&fs::read(counts).unwrap()).unwrap();
    assert_eq!(
        reads["most_reads_per_file"]["change"], 1,
        "idle ledger re-reads: {reads}"
    );
}

/// Claim: a running watch promptly answers a selected change's write, and
/// notices for other changes, ledgers and journals do not re-read its ledger.
/// Rejects an ignored feed, unfiltered feed wakes, and restored polling.
#[test]
fn watch_feed_filters_notices_and_answers_a_write_promptly() {
    use std::io::Write;
    let repo = Repo::new();
    let change = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "feed-watched",
        "--no-worktree",
    ])));
    let counts = repo.home.join("reads.json");
    let evaluated = repo.home.join("evaluated");
    let mut child = Killed(spawn_arc_with_env(
        &repo,
        &repo.root,
        &[
            "watch",
            &change,
            "--until",
            "brief-recorded",
            "--timeout",
            "10",
        ],
        &[
            ("ARC_TEST_LEDGER_READS", &counts),
            ("ARC_WATCH_EVALUATED", &evaluated),
        ],
    ));
    await_watch_evaluation(&mut child.0, &evaluated);
    thread::sleep(Duration::from_secs(2));
    let mut feed = fs::OpenOptions::new()
        .append(true)
        .open(repo.home.join(".local/ai/arc/feed/events.jsonl"))
        .unwrap();
    for notice in [
        serde_json::json!({"source": "ledger", "path": repo.home.join("other-ledger/events/E.json"), "change": change}),
        serde_json::json!({"source": "ledger", "path": repo.root.join(".git/arc/changes/other/events/E.json"), "change": "other"}),
        serde_json::json!({"source": "journal", "dir": repo.home.join("journal")}),
    ] {
        let mut notice = notice;
        notice["schema"] = "arc-workspace-feed/1".into();
        writeln!(feed, "{notice}").unwrap();
        thread::sleep(Duration::from_millis(100));
    }
    let started = Instant::now();
    repo.arc(&repo.root)
        .args(["brief", &change, "--body-file", "-"])
        .write_stdin("# Brief\n")
        .assert()
        .success();
    assert!(
        wait_for_exit(&mut child.0).success(),
        "watch ignored its change's feed notice"
    );
    let latency = started.elapsed();
    assert!(
        latency < Duration::from_secs(3),
        "feed reaction took {latency:?}"
    );
    assert_eq!(child_stdout(&mut child.0).trim(), "reached: brief-recorded");
    let reads: serde_json::Value = serde_json::from_slice(&fs::read(counts).unwrap()).unwrap();
    assert_eq!(
        reads["most_reads_per_file"]["change"], 2,
        "unrelated notices re-read the ledger: {reads}"
    );
    eprintln!("feed write-to-exit latency: {latency:?}; reads: {reads}");
}

/// Claim: repository notices through canonical ledger aliases, unreadable
/// lines and lost partial lines wake a selected watch; history with no notice
/// is discovered within the slow fallback bound; an unavailable feed retains
/// polling. Rejects missing recovery wakes, an absent fallback, and dependence
/// on a usable feed for correctness.
/// Debug fixtures select a short recovery period; the default period has a
/// separate policy check.
#[test]
fn watch_feed_recovers_missing_or_unreadable_notices() {
    use std::io::Write;
    for stimulus in [
        "repository",
        "unreadable",
        "lost",
        "unavailable",
        "fallback",
    ] {
        let repo = Repo::new();
        let change = opened_change_id(&stdout(repo.arc(&repo.root).args([
            "begin",
            "recovery",
            "--no-worktree",
        ])));
        let feed_dir = repo.home.join(".local/ai/arc/feed");
        let feed_path = feed_dir.join("events.jsonl");
        if stimulus == "unavailable" {
            fs::rename(&feed_dir, repo.home.join("disabled-feed")).unwrap();
            fs::write(&feed_dir, b"not a directory").unwrap();
        }
        let evaluated = repo.home.join("watch-evaluated");
        let child = spawn_arc_keeping_stderr_with_env(
            &repo,
            &repo.root,
            &[
                "watch",
                &change,
                "--until",
                "brief-recorded",
                "--timeout",
                if stimulus == "fallback" && !selected_debug_assertions() {
                    "40"
                } else {
                    "10"
                },
            ],
            &[
                ("ARC_WATCH_EVALUATED", evaluated.to_str().unwrap()),
                ("ARC_TEST_FEED_RECHECK_MS", "200"),
            ],
        );
        let mut child = Killed(child);
        await_watch_evaluation(&mut child.0, &evaluated);
        // A different AI home publishes the same ledger write without notifying
        // this follower, as a file copy or an older writer would.
        repo.arc(&repo.root)
            .env("ARC_AI_HOME", repo.home.join("silent-ai"))
            .args(["brief", &change, "--body-file", "-"])
            .write_stdin("# Brief\n")
            .assert()
            .success();
        let started = Instant::now();
        match stimulus {
            "repository" => {
                let alias = repo.home.join("ledger-alias");
                std::os::unix::fs::symlink(repo.root.join(".git/arc"), &alias).unwrap();
                let notice = serde_json::json!({
                    "schema": "arc-workspace-feed/1", "source": "ledger", "path": alias.join("repository"),
                });
                writeln!(
                    fs::OpenOptions::new()
                        .append(true)
                        .open(&feed_path)
                        .unwrap(),
                    "{notice}"
                )
                .unwrap();
            }
            "unreadable" => {
                writeln!(
                    fs::OpenOptions::new()
                        .append(true)
                        .open(&feed_path)
                        .unwrap(),
                    "unreadable"
                )
                .unwrap();
            }
            "lost" => {
                write!(
                    fs::OpenOptions::new()
                        .append(true)
                        .open(&feed_path)
                        .unwrap(),
                    "partial"
                )
                .unwrap();
                fs::rename(&feed_path, feed_dir.join("events.jsonl.1")).unwrap();
                fs::write(&feed_path, b"").unwrap();
            }
            _ => {}
        }
        assert!(
            wait_for_exit(&mut child.0).success(),
            "{stimulus}: watch missed the write"
        );
        assert_eq!(
            child_stdout(&mut child.0).trim(),
            "reached: brief-recorded",
            "{stimulus}"
        );
        let bound = if stimulus == "fallback" && !selected_debug_assertions() {
            35
        } else {
            3
        };
        assert!(
            started.elapsed() < Duration::from_secs(bound),
            "{stimulus}: slow recovery"
        );
    }
}

/// Claim: file-published reserved history is eventually emitted in ID order
/// without crossing an unresolved cursor reservation. Rejects a follower
/// dependent on notices for copied history or one that crosses the reservation.
/// Debug fixtures select a short recovery period without publishing a notice.
#[test]
fn events_cursor_waits_for_a_reservation_published_after_a_later_event() {
    let repo = Repo::new();
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "reserved-cursor", "--no-worktree"]),
    );
    let history = stdout(repo.arc(&repo.root).args(["events"]));
    let opening: serde_json::Value = serde_json::from_str(history.lines().next().unwrap()).unwrap();
    let cursor = serde_json::from_str::<serde_json::Value>(history.lines().last().unwrap())
        .unwrap()["event_id"]
        .as_str()
        .unwrap()
        .to_string();
    let reserved = cursor.parse::<ulid::Ulid>().unwrap().increment().unwrap();
    let event = serde_json::json!({
        "schema_version": opening["schema_version"], "event_id": reserved.to_string(),
        "repository_id": opening["repository_id"], "change_id": opening["change_id"],
        "actor": opening["actor"], "created_at": opening["created_at"],
        "event_type": "hold-set", "reason": "reserved"
    });
    let ledger = repo.root.join(".git/arc");
    let intents = ledger.join("provisional");
    fs::create_dir_all(&intents).unwrap();
    fs::write(
        intents.join(format!("{}.json", opening["change_id"].as_str().unwrap())),
        serde_json::to_vec(&serde_json::json!({"event": event, "old_staging": null})).unwrap(),
    )
    .unwrap();
    let events = ledger
        .join("changes")
        .join(opening["change_id"].as_str().unwrap())
        .join("events");
    let mut later = event.clone();
    later["event_id"] = reserved.increment().unwrap().to_string().into();
    later["reason"] = "later".into();
    fs::write(
        events.join(format!("{}.json", later["event_id"].as_str().unwrap())),
        serde_json::to_vec(&later).unwrap(),
    )
    .unwrap();
    let replay = stdout(repo.arc(&repo.root).args(["events", "--since", &cursor]));
    assert!(replay.is_empty(), "cursor crossed a reservation: {replay}");
    repo.arc(&repo.root)
        .args(["events", "--since", later["event_id"].as_str().unwrap()])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "unresolved provisional reservation",
        ));
    let prefix = repo.home.join("reserved-prefix.json");
    stdout(repo.arc(&repo.root).args([
        "replica",
        "bundle",
        "export",
        "reserved-cursor",
        "--output",
        prefix.to_str().unwrap(),
    ]));
    let prefix: serde_json::Value = serde_json::from_slice(&fs::read(prefix).unwrap()).unwrap();
    assert!(prefix["events"]
        .as_array()
        .unwrap()
        .iter()
        .all(|event| event["event_id"].as_str().unwrap() < reserved.to_string().as_str()));
    let mut follower = Killed(spawn_arc_keeping_stderr_with_env(
        &repo,
        &repo.root,
        &["events", "--follow", "--since", &cursor],
        &[("ARC_TEST_FEED_RECHECK_MS", "200")],
    ));
    let lines = follower.0.stdout.take().unwrap();
    let (sender, receiver) = std::sync::mpsc::channel();
    let reader = thread::spawn(move || {
        for line in BufReader::new(lines).lines() {
            if sender.send(line.unwrap()).is_err() {
                break;
            }
        }
    });
    assert!(matches!(
        receiver.recv_timeout(Duration::from_millis(200)),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout)
    ));
    fs::write(
        events.join(format!("{reserved}.json")),
        serde_json::to_vec(&event).unwrap(),
    )
    .unwrap();
    let replay = stdout(repo.arc(&repo.root).args(["events", "--since", &cursor]));
    let emitted = replay
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap()["event_id"].clone())
        .collect::<Vec<_>>();
    assert_eq!(
        emitted,
        vec![event["event_id"].clone(), later["event_id"].clone()]
    );
    for expected in [&event, &later] {
        let line = receiver
            .recv_timeout(recovery_wait_bound())
            .expect("follower did not recover reserved history");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&line).unwrap()["event_id"],
            expected["event_id"]
        );
    }
    drop(follower);
    reader.join().unwrap();
    let delta = repo.home.join("reserved-delta.json");
    stdout(repo.arc(&repo.root).args([
        "replica",
        "bundle",
        "export",
        "reserved-cursor",
        "--since",
        prefix["events_sha256"].as_str().unwrap(),
        "--output",
        delta.to_str().unwrap(),
    ]));
    let delta: serde_json::Value = serde_json::from_slice(&fs::read(delta).unwrap()).unwrap();
    assert_eq!(delta["events"].as_array().unwrap().len(), 2);
}

#[test]
fn events_cursor_includes_a_fresh_process_append_on_another_change() {
    let repo = Repo::new();
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "cursor-a", "--no-worktree"]),
    );
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "cursor-b", "--no-worktree", "--target", "master"]),
    );
    let events = stdout(
        repo.arc(&repo.root)
            .args(["events", "--change", "cursor-a"]),
    );
    let mut event: serde_json::Value =
        serde_json::from_str(events.lines().last().unwrap()).unwrap();
    let cursor = ulid::Ulid::from_parts(ulid::Ulid::new().timestamp_ms() + 60_000, 0).to_string();
    event["event_id"] = cursor.clone().into();
    event["event_type"] = "hold-set".into();
    event["reason"] = "cursor floor".into();
    let ledger = repo.root.join(".git/arc");
    let path = ledger
        .join("changes")
        .join(event["change_id"].as_str().unwrap())
        .join("events")
        .join(format!("{cursor}.json"));
    fs::write(path, serde_json::to_vec(&event).unwrap()).unwrap();
    let _ = fs::remove_file(ledger.join("event-id"));
    stdout(
        repo.arc(&repo.root)
            .args(["rounds", "comment", "cursor-b", "--body", "after cursor"]),
    );
    let suffix = stdout(repo.arc(&repo.root).args([
        "events",
        "--since",
        &cursor,
        "--type",
        "comment-added",
    ]));
    let records = suffix
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(records.len(), 1, "{suffix}");
    assert!(records[0]["event_id"].as_str().unwrap() > cursor.as_str());
}

#[test]
fn events_replays_parseable_ndjson_and_filters_change_and_type() {
    let repo = Repo::new();
    let first = stdout(repo.arc(&repo.root).args(["begin", "events-a"]));
    let first_id = first
        .lines()
        .find_map(|line| line.strip_prefix("change: "))
        .unwrap()
        .to_string();
    stdout(repo.arc(&repo.root).args(["begin", "events-b"]));
    stdout(
        repo.arc(&repo.root)
            .args(["rounds", "comment", "events-a", "--body", "watch this"]),
    );

    let output = stdout(repo.arc(&repo.root).args([
        "events",
        "--change",
        "events-a",
        "--type",
        "comment-added",
    ]));
    let lines = output.lines().collect::<Vec<_>>();
    assert_eq!(lines.len(), 1);
    let event: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(event["change_id"], first_id);
    assert_eq!(event["event_type"], "comment-added");

    let all = stdout(repo.arc(&repo.root).args(["events"]));
    let ids = all
        .lines()
        .map(|line| {
            serde_json::from_str::<serde_json::Value>(line).unwrap()["event_id"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect::<Vec<_>>();
    let mut sorted = ids.clone();
    sorted.sort();
    assert_eq!(ids, sorted);
}

#[test]
fn events_since_replays_only_the_suffix() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "events-since"]));
    stdout(
        repo.arc(&repo.root)
            .args(["rounds", "comment", "events-since", "--body", "first"]),
    );
    let replay = stdout(
        repo.arc(&repo.root)
            .args(["events", "--change", "events-since"]),
    );
    let cursor = replay
        .lines()
        .next()
        .map(|line| {
            serde_json::from_str::<serde_json::Value>(line).unwrap()["event_id"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .unwrap();

    let suffix = stdout(repo.arc(&repo.root).args([
        "events",
        "--change",
        "events-since",
        "--since",
        &cursor,
    ]));
    let ids = suffix
        .lines()
        .map(|line| {
            serde_json::from_str::<serde_json::Value>(line).unwrap()["event_id"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect::<Vec<_>>();
    assert!(!ids.is_empty());
    assert!(ids.iter().all(|id| id > &cursor));
}

/// A child killed and reaped when dropped, so a failing assertion leaves no
/// follower running.
struct Killed(Child);

impl Drop for Killed {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Claim: follow discovers file-copied imports below its initial cursor within
/// the slow fallback bound. Rejects a feed-only stream and cursor filtering
/// that hides imports arriving below already emitted IDs.
/// Debug fixtures select a short recovery period without publishing a notice.
#[test]
fn events_follow_discovers_an_import_below_its_initial_cursor() {
    let repo = Repo::new();
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "import-cursor", "--no-worktree"]),
    );
    let history = stdout(repo.arc(&repo.root).args(["events"]));
    let opening: serde_json::Value = serde_json::from_str(history.lines().next().unwrap()).unwrap();
    let cursor = opening["event_id"].as_str().unwrap();
    let mut follower = Killed(spawn_arc_keeping_stderr_with_env(
        &repo,
        &repo.root,
        &["events", "--follow", "--since", cursor],
        &[("ARC_TEST_FEED_RECHECK_MS", "200")],
    ));
    let lines = follower.0.stdout.take().unwrap();
    let (sender, receiver) = std::sync::mpsc::channel();
    let reader = thread::spawn(move || {
        for line in BufReader::new(lines).lines() {
            if sender.send(line.unwrap()).is_err() {
                break;
            }
        }
    });
    stdout(repo.arc(&repo.root).args([
        "rounds",
        "comment",
        "import-cursor",
        "--body",
        "replay fence",
    ]));
    let line = receiver.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&line).unwrap()["event_type"],
        "comment-added"
    );
    let id = ulid::Ulid::from_parts(1, 0).to_string();
    let imported = serde_json::json!({
        "schema_version": 1, "event_id": id, "repository_id": "origin",
        "change_id": "repository", "actor": "importer", "created_at": "2026-01-01T00:00:00Z",
        "event_type": "opaque-import"
    });
    let imports = repo.root.join(".git/arc/imports");
    fs::create_dir_all(&imports).unwrap();
    let batch = serde_json::json!({"schema": "arc-import-batch/1", "change_id": opening["change_id"], "events": [], "repository_events": [imported], "authorization": null});
    let temporary = imports.join("late.tmp");
    fs::write(&temporary, serde_json::to_vec(&batch).unwrap()).unwrap();
    fs::rename(temporary, imports.join("late.json")).unwrap();
    let line = receiver
        .recv_timeout(recovery_wait_bound())
        .expect("follower did not discover imported history without a feed notice");
    let event: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(event["event_id"], id);
    assert_eq!(event["repository_id"], "origin");
    drop(follower);
    reader.join().unwrap();
}

#[test]
fn events_follow_emits_a_later_snapshot_once() {
    let repo = Repo::new();
    let (_, worktree, _) = change_with_patchset(&repo, "events-follow");
    repo.commit(&worktree, "later.txt", "later\n", "test: later snapshot");
    let mut follower = Killed(spawn_arc(
        &repo,
        &repo.root,
        &[
            "events",
            "--follow",
            "--change",
            "events-follow",
            "--type",
            "patchset-added",
        ],
    ));
    let lines = follower.0.stdout.take().unwrap();
    let (sender, receiver) = std::sync::mpsc::channel();
    let reader = thread::spawn(move || {
        for line in BufReader::new(lines).lines() {
            if sender.send(line.unwrap()).is_err() {
                break;
            }
        }
    });
    let next_patchset = || -> serde_json::Value {
        let line = receiver
            .recv_timeout(HANG_BOUND)
            .expect("events --follow emits each patchset before the hang bound");
        let event: serde_json::Value = serde_json::from_str(&line).unwrap();
        event["patchset_id"].clone()
    };

    // Each snapshot is taken only after the line before it was read, so a
    // delayed follower cannot make the order pass by accident, and the line
    // after ps-02 is the later ps-03 only when ps-02 was emitted once.
    assert_eq!(next_patchset(), "ps-01", "replay");
    stdout(repo.arc(&worktree).args(["snapshot", "events-follow"]));
    assert_eq!(next_patchset(), "ps-02", "the later snapshot");
    repo.commit(&worktree, "fence.txt", "fence\n", "test: fence snapshot");
    stdout(repo.arc(&worktree).args(["snapshot", "events-follow"]));
    assert_eq!(next_patchset(), "ps-03", "the snapshot after it");
    drop(follower);
    reader.join().unwrap();
}

#[test]
fn events_follow_exec_observes_each_emitted_event() {
    let repo = Repo::new();
    let (_, worktree, _) = change_with_patchset(&repo, "events-exec");
    let observed = repo.root.join("observed-events");
    let command = format!("cat >> {}", observed.display());
    let mut child = spawn_arc(
        &repo,
        &repo.root,
        &[
            "events",
            "--follow",
            "--change",
            "events-exec",
            "--type",
            "patchset-added",
            "--exec",
            &command,
        ],
    );
    for expected in 1..=2 {
        let deadline = Instant::now() + HANG_BOUND;
        while fs::read_to_string(&observed)
            .map(|contents| contents.lines().count())
            .unwrap_or(0)
            < expected
        {
            assert!(
                Instant::now() < deadline,
                "hook did not observe event {expected}"
            );
            thread::sleep(Duration::from_millis(25));
        }
        if expected == 1 {
            repo.commit(&worktree, "next.txt", "next\n", "test: next patchset");
            stdout(repo.arc(&worktree).args(["snapshot", "events-exec"]));
        }
    }
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(fs::read_to_string(observed).unwrap().lines().count(), 2);
}

#[test]
fn watch_snapshot_observes_a_later_snapshot() {
    let repo = Repo::new();
    let opened = stdout(repo.arc(&repo.root).args(["begin", "watch-snapshot"]));
    let worktree = repo.home.join(".worktrees").join("repo-watch-snapshot");
    assert!(opened.contains("change: watch-snapshot-"));
    repo.commit(
        &worktree,
        "snapshot.txt",
        "snapshot\n",
        "test: add snapshot",
    );

    let (mut child, evaluated) = spawn_watch(
        &repo,
        &repo.root,
        &["watch", "watch-snapshot", "--until", "snapshot"],
    );
    await_watch_evaluation(&mut child, &evaluated);
    stdout(repo.arc(&worktree).args(["snapshot", "watch-snapshot"]));
    assert!(wait_for_exit(&mut child).success());
    assert_eq!(child_stdout(&mut child).trim(), "reached: snapshot");
}

#[test]
fn watch_exec_fires_exactly_once_on_snapshot() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "watch-exec"]));
    let worktree = repo.home.join(".worktrees").join("repo-watch-exec");
    repo.commit(&worktree, "snapshot.txt", "snapshot\n", "test: snapshot");
    let observed = repo.root.join("watch-hook");
    let command = format!("cat >> {}", observed.display());
    let (mut child, evaluated) = spawn_watch(
        &repo,
        &repo.root,
        &[
            "watch",
            "watch-exec",
            "--until",
            "snapshot",
            "--exec",
            &command,
        ],
    );
    await_watch_evaluation(&mut child, &evaluated);
    stdout(repo.arc(&worktree).args(["snapshot", "watch-exec"]));
    assert!(wait_for_exit(&mut child).success());
    let diagnostic: serde_json::Value =
        serde_json::from_str(fs::read_to_string(observed).unwrap().trim()).unwrap();
    assert_eq!(diagnostic["condition"], "snapshot");
    assert_eq!(diagnostic["event_type"], "watch-reached");
}

#[test]
fn watch_multiple_conditions_reports_the_winner() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "watch-many"]));
    repo.arc(&repo.root)
        .args(["claim", "watch-many", "--stage-budget", "launch=1s"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "watch",
            "watch-many",
            "--until",
            "ready,stalled",
            "--timeout",
            &reaching_watch_timeout(),
        ])
        .assert()
        .success()
        .stdout(predicates::str::starts_with(
            "reached: stalled (stage launch for ",
        ));
}

/// `stalled` is a stage clock, so its answer names the stage, how long the
/// claim has sat in it, and that stage's budget. A renewal keeps the clock
/// running; re-reporting the stage restarts it. Above an hour the rendered
/// age drops its seconds, so an aged stage reads exactly without waiting.
#[test]
fn watch_stalled_names_the_stage_its_age_and_its_budget() {
    let repo = Repo::new();
    let opened = stdout(repo.arc(&repo.root).args(["begin", "stage-clock"]));
    let change_id = opened_change_id(&opened);
    let claim = [
        "claim",
        "stage-clock",
        "--ttl",
        "4h",
        "--stage-budget",
        "implementing=1h",
    ];
    repo.arc(&repo.root).args(claim).assert().success();
    repo.arc(&repo.root)
        .args(["stage", "stage-clock", "implementing"])
        .assert()
        .success();
    age_event(&repo, &change_id, "stage-set", 2 * 3600);
    let expected = "reached: stalled (stage implementing for 2h, budget 1h; reset by arc stage or arc snapshot)\n";
    let watch = [
        "watch",
        "stage-clock",
        "--until",
        "stalled",
        "--timeout",
        &reaching_watch_timeout(),
    ];
    repo.arc(&repo.root)
        .args(watch)
        .assert()
        .success()
        .stdout(expected);

    repo.arc(&repo.root).args(claim).assert().success();
    repo.arc(&repo.root)
        .args(watch)
        .assert()
        .success()
        .stdout(expected);
    let reached: serde_json::Value =
        serde_json::from_str(&stdout(repo.arc(&repo.root).args(watch).arg("--json"))).unwrap();
    assert_eq!(reached["condition"], "stalled");
    assert_eq!(reached["stage"], "implementing");
    assert_eq!(reached["budget_seconds"], 3600);
    let age = reached["age_seconds"].as_u64().unwrap();
    assert!((2 * 3600..2 * 3600 + 60).contains(&age), "{reached}");

    repo.arc(&repo.root)
        .args(["stage", "stage-clock", "implementing"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "watch",
            "stage-clock",
            "--until",
            "stalled",
            "--timeout",
            "1",
        ])
        .assert()
        .code(2)
        .stdout("timeout: stalled\n");
}

/// Every tag reader normalises before matching, so a padded tag that selects a
/// member for one verb must select it for all of them. Timing out proves the
/// member was selected; "no changes match" would prove it was skipped.
#[test]
fn watch_normalises_tags_like_every_other_tag_reader() {
    let repo = Repo::new();
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "padded", "--tag", "series"]),
    );
    repo.arc(&repo.root)
        .args(["list", "--tag", " series"])
        .assert()
        .success()
        .stdout(predicates::str::contains("padded"));
    repo.arc(&repo.root)
        .args([
            "watch",
            "--tag",
            " series",
            "--any",
            "--until",
            "ready",
            "--timeout",
            "1",
        ])
        .assert()
        .code(2)
        .stdout("timeout: ready\n");
}

/// A lead waiting on a dispatched review wants to resume when a verdict lands,
/// whatever it concluded. `ready` cannot express that — a review asking for
/// changes never satisfies it, so the wait runs to timeout and *still
/// working*, *changes requested*, and *reviewer died* all look identical from
/// outside.
#[test]
fn watch_reviewed_returns_on_any_verdict_including_changes_requested() {
    let repo = Repo::new();
    let (_, worktree, _) = change_with_patchset(&repo, "watch-reviewed");

    // Nothing recorded yet: the wait is genuinely waiting.
    assert_watch_keeps_waiting(
        &repo,
        &worktree,
        &["watch", "watch-reviewed", "--until", "reviewed"],
    );

    // A verdict that refuses the change still ends the wait: the caller reads
    // the verdict to learn which way it went.
    repo.arc(&worktree)
        .env("ARC_ACTOR", "reviewer")
        .args([
            "review",
            "watch-reviewed",
            "--verdict",
            "changes-requested",
            "--cause",
            "executor",
            "--body",
            "not yet",
        ])
        .assert()
        .success();
    repo.arc(&worktree)
        .args([
            "watch",
            "watch-reviewed",
            "--until",
            "reviewed",
            "--timeout",
            &reaching_watch_timeout(),
        ])
        .assert()
        .success()
        .stdout(predicates::str::contains("reached: reviewed"));

    // `ready` remains the stricter, different question, and this change does
    // not satisfy it.
    assert_watch_keeps_waiting(
        &repo,
        &worktree,
        &["watch", "watch-reviewed", "--until", "ready"],
    );
}

/// A PATH whose `git` runs `subcommand` as a process that never answers once
/// `trigger` exists, and runs Git itself otherwise. The hang outlives the
/// suite's hang bound, so only a kill ends it in time.
fn path_hanging_git(repo: &Repo, subcommand: &str, trigger: &Path) -> std::ffi::OsString {
    use std::os::unix::fs::PermissionsExt;
    let bin = repo.home.join(format!("bin-hang-{subcommand}"));
    fs::create_dir_all(&bin).unwrap();
    let real_git = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|path| path.join("git"))
        .find(|path| path.is_file())
        .expect("git must be available on PATH");
    let fake_git = bin.join("git");
    fs::write(
        &fake_git,
        format!(
            "#!/bin/sh\nif [ \"$1\" = {subcommand} ] && [ -e \"{}\" ]; then\n  exec sleep {}\nfi\nexec \"{}\" \"$@\"\n",
            trigger.display(),
            HANG_BOUND.as_secs() * 2,
            real_git.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&fake_git, fs::Permissions::from_mode(0o755)).unwrap();
    std::env::join_paths(
        std::iter::once(bin).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap()
}

/// A watch whose deadline passes while a Git read it started never answers
/// still exits 2 with its timeout report. Rejects a read the deadline does
/// not bound, such as one run to completion outside `git()`, which keeps the
/// watch waiting on that child long after its `--timeout`.
#[test]
fn a_watch_times_out_while_its_git_reads_hang() {
    let repo = Repo::new();
    let (_, worktree, _) = change_with_patchset(&repo, "watch-hung-git");
    for subcommand in ["cat-file", "merge-base"] {
        let trigger = repo.home.join(format!("hang-{subcommand}"));
        let path = path_hanging_git(&repo, subcommand, &trigger);
        let evaluated = repo.home.join("watch-evaluated");
        let _ = fs::remove_file(&evaluated);
        let mut child = spawn_arc_with_env(
            &repo,
            &worktree,
            &[
                "watch",
                "watch-hung-git",
                "--until",
                "ready",
                "--timeout",
                "2",
            ],
            &[
                ("PATH", Path::new(&path)),
                ("ARC_WATCH_EVALUATED", &evaluated),
            ],
        );
        // The first pass reads through Git as usual; every later read of
        // this kind hangs.
        await_watch_evaluation(&mut child, &evaluated);
        fs::write(&trigger, b"").unwrap();
        let status = wait_for_exit(&mut child);
        assert_eq!(
            status.code(),
            Some(2),
            "watch with a hung `git {subcommand}` ended with {status}"
        );
        assert_eq!(child_stdout(&mut child), "timeout: ready\n");
    }
}

/// A verdict answered by a commit since is not a review of what is there now.
/// Satisfying the wait with it would report a review of code the reviewer
/// never saw.
#[test]
fn watch_reviewed_ignores_a_verdict_on_an_earlier_patchset() {
    let repo = Repo::new();
    let (_, worktree, _) = change_with_patchset(&repo, "watch-stale-verdict");
    repo.arc(&worktree)
        .env("ARC_ACTOR", "reviewer")
        .args([
            "review",
            "watch-stale-verdict",
            "--verdict",
            "changes-requested",
            "--cause",
            "executor",
            "--body",
            "fix this",
        ])
        .assert()
        .success();

    // The change moves on, and the verdict now describes an older tree.
    repo.commit(&worktree, "next.rs", "more\n", "feat: more");
    repo.arc(&worktree)
        .args(["snapshot", "watch-stale-verdict"])
        .assert()
        .success();

    repo.arc(&worktree)
        .args([
            "watch",
            "watch-stale-verdict",
            "--until",
            "reviewed",
            "--timeout",
            "1",
        ])
        .assert()
        .code(2)
        .stdout("timeout: reviewed\n");
}

#[test]
fn watch_approved_returns_on_approval_but_not_changes_requested() {
    let repo = Repo::new();
    let (_, worktree, _) = change_with_patchset(&repo, "watch-approved");
    repo.arc(&worktree)
        .env("ARC_ACTOR", "reviewer")
        .args([
            "review",
            "watch-approved",
            "--verdict",
            "changes-requested",
            "--cause",
            "executor",
            "--body",
            "fix this first",
        ])
        .assert()
        .success();
    repo.arc(&worktree)
        .args([
            "watch",
            "watch-approved",
            "--until",
            "approved",
            "--timeout",
            "1",
        ])
        .assert()
        .code(2)
        .stdout("timeout: approved\n");

    let approval = repo
        .arc(&worktree)
        .env("ARC_ACTOR", "reviewer")
        .args(["review", "watch-approved", "--verdict", "approved"])
        .output()
        .unwrap();
    assert!(approval.status.success());
    let approval_event = String::from_utf8_lossy(&approval.stdout)
        .lines()
        .find_map(|line| line.strip_prefix("event: "))
        .unwrap()
        .to_string();

    let reached = json_stdout(repo.arc(&worktree).args([
        "watch",
        "watch-approved",
        "--until",
        "approved",
        "--json",
    ]));
    assert_eq!(reached["condition"], "approved", "{reached}");
    assert_eq!(reached["event_id"], approval_event, "{reached}");
}

/// Authority is necessary and not sufficient. A self-approval the repository
/// forbids is the sole tip and is still not something `check` will integrate
/// on, so a wait that returned on it would report ready for a change that
/// cannot merge.
#[test]
fn watch_approved_does_not_return_on_an_approval_policy_refuses() {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/policy.toml"),
        "[policy]\nforbid_self_approval = true\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/policy.toml"]);
    git(&repo.root, &["commit", "-m", "test: forbid self-approval"]);
    let (_, worktree, _) = change_with_patchset(&repo, "watch-selfapproved");
    // The default actor is the one that recorded the patchset, so this is the
    // author approving its own work.
    repo.arc(&worktree)
        .args([
            "review",
            "watch-selfapproved",
            "--verdict",
            "approved",
            "--body",
            "my own work",
        ])
        .assert()
        .success();

    repo.arc(&repo.root)
        .args(["check", "watch-selfapproved"])
        .assert()
        .code(3);
    let out = stdout_any_status(repo.arc(&repo.root).args([
        "watch",
        "watch-selfapproved",
        "--until",
        "approved",
        "--timeout",
        "1",
    ]));
    assert!(out.contains("timeout"), "{out}");

    // Somebody else approving the same patchset satisfies both.
    repo.arc(&worktree)
        .env("ARC_ACTOR", "reviewer")
        .args([
            "review",
            "watch-selfapproved",
            "--verdict",
            "approved",
            "--body",
            "independent",
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["check", "watch-selfapproved"])
        .assert()
        .code(0);
    let out = stdout(repo.arc(&repo.root).args([
        "watch",
        "watch-selfapproved",
        "--until",
        "approved",
        "--timeout",
        &reaching_watch_timeout(),
    ]));
    assert!(out.contains("reached: approved"), "{out}");
}

#[test]
fn watch_approved_ignores_a_corroborating_approval() {
    let repo = Repo::new();
    let (change_id, worktree, _) = change_with_patchset(&repo, "watch-corroborated");
    repo.arc(&worktree)
        .env("ARC_ACTOR", "reviewer")
        .args([
            "review",
            "watch-corroborated",
            "--verdict",
            "changes-requested",
            "--cause",
            "executor",
            "--body",
            "fix this first",
        ])
        .assert()
        .success();
    repo.arc(&worktree)
        .env("ARC_ACTOR", "reviewer")
        .args([
            "review",
            "watch-corroborated",
            "--verdict",
            "approved",
            "--relation",
            "corroborates",
        ])
        .assert()
        .success();

    repo.arc(&worktree)
        .args([
            "watch",
            "watch-corroborated",
            "--until",
            "approved",
            "--timeout",
            "1",
        ])
        .assert()
        .code(2)
        .stdout("timeout: approved\n");
    repo.arc(&worktree)
        .args(["check", &change_id, "--json"])
        .assert()
        .code(3)
        .stdout(predicates::str::contains("no-valid-approval"));
}

#[test]
fn watch_approved_reports_provisional_reason_in_human_and_json() {
    let repo = Repo::new();
    let (_, worktree, _) = change_with_patchset(&repo, "watch-provisional");
    let reason = "reviewer is an unmeasured\nmodel";
    let approval = repo
        .arc(&worktree)
        .env("ARC_ACTOR", "reviewer")
        .args([
            "review",
            "watch-provisional",
            "--verdict",
            "approved",
            "--provisional",
            reason,
        ])
        .output()
        .unwrap();
    assert!(approval.status.success());
    let approval_event = String::from_utf8_lossy(&approval.stdout)
        .lines()
        .find_map(|line| line.strip_prefix("event: "))
        .unwrap()
        .to_string();

    let human =
        stdout(
            repo.arc(&worktree)
                .args(["watch", "watch-provisional", "--until", "approved"]),
        );
    assert_eq!(
        human,
        "reached: approved (provisional: reviewer is an unmeasured model)\n"
    );

    let reached = json_stdout(repo.arc(&worktree).args([
        "watch",
        "watch-provisional",
        "--until",
        "approved",
        "--json",
    ]));
    assert_eq!(reached["event_id"], approval_event, "{reached}");
    assert_eq!(reached["provisional"], reason, "{reached}");
}

#[test]
fn watch_approved_does_not_reach_on_a_contested_verdict_graph() {
    let repo = Repo::new();
    let (change_id, worktree, _) = change_with_patchset(&repo, "watch-contested");
    let first = stdout(repo.arc(&worktree).args([
        "review",
        "watch-contested",
        "--verdict",
        "changes-requested",
        "--cause",
        "executor",
        "--body",
        "fix this first",
    ]));
    let first_event = first
        .lines()
        .find_map(|line| line.strip_prefix("event: "))
        .unwrap()
        .to_string();
    repo.arc(&worktree)
        .args(["review", "watch-contested", "--verdict", "approved"])
        .assert()
        .success();
    let third =
        stdout(
            repo.arc(&worktree)
                .args(["review", "watch-contested", "--verdict", "approved"]),
        );
    let third_event = third
        .lines()
        .find_map(|line| line.strip_prefix("event: "))
        .unwrap()
        .to_string();

    let third_path = event_dir(&repo, &change_id).join(format!("{third_event}.json"));
    let mut event: serde_json::Value =
        serde_json::from_slice(&fs::read(&third_path).unwrap()).unwrap();
    event["relation"] = serde_json::json!({
        "kind": "supersedes",
        "observed": [first_event],
    });
    fs::write(third_path, json_file_bytes(&event)).unwrap();

    repo.arc(&worktree)
        .args(["check", &change_id])
        .assert()
        .code(3)
        .stdout(predicates::str::contains("none is authoritative"));
    repo.arc(&worktree)
        .args([
            "watch",
            "watch-contested",
            "--until",
            "approved",
            "--timeout",
            "1",
        ])
        .assert()
        .code(2)
        .stdout("timeout: approved\n");
}

#[test]
fn watch_tag_all_flattens_multiline_provisional_reasons() {
    let repo = Repo::new();
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "watch-tag-provisional", "--tag", "series"]),
    );
    let worktree = repo.home.join(".worktrees/repo-watch-tag-provisional");
    repo.commit(
        &worktree,
        "watch-tag-provisional.txt",
        "watch-tag-provisional\n",
        "test: add tagged provisional change",
    );
    repo.arc(&worktree)
        .args(["snapshot", "watch-tag-provisional"])
        .assert()
        .success();
    repo.arc(&worktree)
        .env("ARC_ACTOR", "reviewer")
        .args([
            "review",
            "watch-tag-provisional",
            "--verdict",
            "approved",
            "--provisional",
            "first line\nsecond line",
        ])
        .assert()
        .success();

    let human = stdout(
        repo.arc(&repo.root)
            .args(["watch", "--tag", "series", "--all", "--until", "approved"]),
    );
    assert_eq!(
        human,
        "reached: approved (1 changes; provisional: first line second line)\n"
    );
}

#[test]
fn watch_approved_ignores_approval_on_a_superseded_patchset() {
    let repo = Repo::new();
    let (_, worktree, _) = change_with_patchset(&repo, "watch-stale-approval");
    repo.arc(&worktree)
        .env("ARC_ACTOR", "reviewer")
        .args(["review", "watch-stale-approval", "--verdict", "approved"])
        .assert()
        .success();

    repo.commit(&worktree, "later.rs", "more\n", "feat: more");
    repo.arc(&worktree)
        .args(["snapshot", "watch-stale-approval"])
        .assert()
        .success();
    repo.arc(&worktree)
        .args([
            "watch",
            "watch-stale-approval",
            "--until",
            "approved",
            "--timeout",
            "1",
        ])
        .assert()
        .code(2)
        .stdout("timeout: approved\n");
}

#[test]
fn watch_gates_green_waits_for_every_required_gate() {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/gates.toml"),
        "[gates.alpha]\ncommand = \"true\"\n[gates.beta]\ncommand = \"true\"\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/gates.toml"]);
    git(&repo.root, &["commit", "-m", "test: declare watch gates"]);
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "watch-gates", "--no-worktree"]),
    );

    repo.arc(&repo.root)
        .args(["verify", "watch-gates", "--gate", "alpha"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "watch",
            "watch-gates",
            "--until",
            "gates-green",
            "--timeout",
            "1",
        ])
        .assert()
        .code(2)
        .stdout("timeout: gates-green\n");

    repo.arc(&repo.root)
        .args(["verify", "watch-gates", "--gate", "beta"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["watch", "watch-gates", "--until", "gates-green"])
        .assert()
        .success()
        .stdout("reached: gates-green\n");
}

#[test]
fn watch_blocked_names_the_latest_blocked_on_event() {
    let repo = Repo::new();
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "watch-blocked", "--no-worktree"]),
    );
    repo.arc(&repo.root)
        .args(["claim", "watch-blocked"])
        .assert()
        .success();
    let first = stdout(repo.arc(&repo.root).args([
        "stage",
        "watch-blocked",
        "blocked-on",
        "--note",
        "waiting for input",
        "--blocker",
        "external",
    ]));
    assert!(first.contains("event: "), "{first}");
    let latest = stdout(repo.arc(&repo.root).args([
        "stage",
        "watch-blocked",
        "blocked-on",
        "--note",
        "still waiting",
        "--blocker",
        "external",
    ]));
    let latest_event = latest
        .lines()
        .find_map(|line| line.strip_prefix("event: "))
        .unwrap();

    let reached = json_stdout(repo.arc(&repo.root).args([
        "watch",
        "watch-blocked",
        "--until",
        "blocked",
        "--json",
    ]));
    assert_eq!(reached["condition"], "blocked", "{reached}");
    assert_eq!(reached["event_id"], latest_event, "{reached}");
}

#[test]
fn watch_brief_recorded_names_the_brief_event() {
    let repo = Repo::new();
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "watch-brief", "--no-worktree"]),
    );
    let brief = repo
        .arc(&repo.root)
        .args(["brief", "watch-brief", "--body-file", "-"])
        .write_stdin("record the contract\n")
        .output()
        .unwrap();
    assert!(brief.status.success());
    let brief_event = String::from_utf8_lossy(&brief.stdout)
        .lines()
        .find_map(|line| line.strip_prefix("event: "))
        .unwrap()
        .to_string();

    let reached = json_stdout(repo.arc(&repo.root).args([
        "watch",
        "watch-brief",
        "--until",
        "brief-recorded",
        "--json",
    ]));
    assert_eq!(reached["condition"], "brief-recorded", "{reached}");
    assert_eq!(reached["event_id"], brief_event, "{reached}");
}

#[test]
fn watch_ready_times_out_when_check_is_not_green() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "watch-ready"]));
    repo.arc(&repo.root)
        .args(["watch", "watch-ready", "--until", "ready", "--timeout", "1"])
        .assert()
        .code(2)
        .stdout("timeout: ready\n");
}

#[test]
fn watch_ready_observes_a_git_only_head_transition() {
    let repo = Repo::new();
    let (_, worktree, head) = change_with_patchset(&repo, "watch-ready-live");
    repo.arc(&worktree)
        .args(["review", "watch-ready-live", "--verdict", "approved"])
        .assert()
        .success();

    let branch = "refs/heads/arc/watch-ready-live";
    let base = git_out(&repo.root, &["rev-parse", "master"]);
    git(&repo.root, &["update-ref", branch, &base]);
    let (mut child, evaluated) = spawn_watch(
        &repo,
        &repo.root,
        &["watch", "watch-ready-live", "--until", "ready"],
    );
    await_watch_evaluation(&mut child, &evaluated);
    // Ref restoration changes readiness without appending a ledger event.
    git(&repo.root, &["update-ref", branch, &head]);

    assert!(wait_for_exit(&mut child).success());
    assert_eq!(child_stdout(&mut child).trim(), "reached: ready");
}

#[test]
fn watch_integrated_returns_after_real_integration() {
    let repo = Repo::new();
    let (_, worktree, _) = change_with_patchset(&repo, "watch-integrated");
    repo.arc(&worktree)
        .args(["review", "watch-integrated", "--verdict", "approved"])
        .assert()
        .success();
    // No `--timeout`: the watcher waits as long as integration takes, and
    // only a watcher that never sees it reaches the harness's hang bound.
    let (mut child, evaluated) = spawn_watch(
        &repo,
        &repo.root,
        &["watch", "watch-integrated", "--until", "integrated"],
    );
    // Integrate only once the watcher has seen the change unintegrated, so a
    // watcher that returns without waiting cannot pass by starting late.
    await_watch_evaluation(&mut child, &evaluated);
    assert!(
        child.try_wait().unwrap().is_none(),
        "watch returned before the change was integrated"
    );
    repo.arc(&repo.root)
        .args(["integrate", "watch-integrated"])
        .assert()
        .success();
    assert!(wait_for_exit(&mut child).success());
    assert_eq!(child_stdout(&mut child).trim(), "reached: integrated");
}

#[test]
fn watch_closed_accepts_abandoned_and_superseded_but_integrated_does_not() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "watch-abandoned"]));
    stdout(repo.arc(&repo.root).args(["begin", "watch-replacement"]));
    stdout(repo.arc(&repo.root).args(["begin", "watch-superseded"]));
    repo.arc(&repo.root)
        .args(["close", "watch-abandoned", "--abandoned"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "close",
            "watch-superseded",
            "--superseded",
            "watch-replacement",
        ])
        .assert()
        .success();

    for change in ["watch-abandoned", "watch-superseded"] {
        repo.arc(&repo.root)
            .args([
                "watch",
                change,
                "--until",
                "closed",
                "--timeout",
                &reaching_watch_timeout(),
            ])
            .assert()
            .success()
            .stdout("reached: closed\n");
    }
    repo.arc(&repo.root)
        .args([
            "watch",
            "watch-abandoned",
            "--until",
            "integrated",
            "--timeout",
            "1",
        ])
        .assert()
        .code(2)
        .stdout("timeout: integrated\n");
}

#[test]
fn watch_tag_any_names_the_first_member_to_reach_a_condition() {
    let repo = Repo::new();
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "quiet-one", "--tag", "series"]),
    );
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "stalls-fast", "--tag", "series"]),
    );
    // Only the second member gets a claim that can outlive its stage budget, so
    // a passing `--any` must have selected it rather than reported the set.
    repo.arc(&repo.root)
        .args(["claim", "stalls-fast", "--stage-budget", "launch=1s"])
        .assert()
        .success();
    let out = stdout(repo.arc(&repo.root).args([
        "watch",
        "--tag",
        "series",
        "--until",
        "stalled",
        "--any",
        "--timeout",
        &reaching_watch_timeout(),
    ]));
    assert!(
        out.starts_with("reached: stalled (stalls-fast-"),
        "expected the stalled member to be named, got {out:?}"
    );
}

#[test]
fn watch_tag_all_waits_for_every_member() {
    let repo = Repo::new();
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "first", "--tag", "both"]),
    );
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "second", "--tag", "both"]),
    );
    repo.arc(&repo.root)
        .args(["claim", "first", "--stage-budget", "launch=1s"])
        .assert()
        .success();
    // One stalled member must not satisfy `--all`; the watch times out at 2.
    repo.arc(&repo.root)
        .args([
            "watch",
            "--tag",
            "both",
            "--until",
            "stalled",
            "--all",
            "--timeout",
            "3",
        ])
        .assert()
        .code(2)
        .stdout("timeout: stalled\n");
    repo.arc(&repo.root)
        .args(["claim", "second", "--stage-budget", "launch=1s"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "watch",
            "--tag",
            "both",
            "--until",
            "stalled",
            "--all",
            "--timeout",
            &reaching_watch_timeout(),
        ])
        .assert()
        .success()
        .stdout(
            predicates::str::starts_with("reached: stalled (2 changes; first-")
                .and(predicates::str::contains("; second-"))
                .and(predicates::str::ends_with(
                    ", budget 1s; reset by arc stage or arc snapshot)\n",
                )),
        );
}

#[test]
fn watch_scope_and_quorum_misuse_is_refused() {
    let repo = Repo::new();
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "scoped", "--tag", "series"]),
    );
    for (args, expected) in [
        (
            vec!["watch", "--until", "stalled"],
            "requires <CHANGE> or --tag",
        ),
        (
            vec!["watch", "scoped", "--tag", "series", "--until", "stalled"],
            "select different scopes",
        ),
        (
            vec!["watch", "--tag", "series", "--until", "stalled"],
            "--tag requires --any or --all",
        ),
        (
            vec!["watch", "scoped", "--any", "--until", "stalled"],
            "apply to --tag, not a single change",
        ),
        (
            vec!["watch", "--tag", "absent", "--any", "--until", "stalled"],
            "no changes match tags absent",
        ),
    ] {
        repo.arc(&repo.root)
            .args(&args)
            .assert()
            .failure()
            .stderr(predicates::str::contains(expected));
    }
}

/// A watch is something a script waits on, so its outcome has to be readable
/// without parsing prose — including which event satisfied it, when one did.
#[test]
fn watch_json_names_the_change_the_condition_and_the_event() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "watched"]));
    let wt = repo.home.join(".worktrees/repo-watched");
    repo.commit(&wt, "work.rs", "done\n", "feat: work");
    let snapshot = stdout(repo.arc(&wt).args(["snapshot", "watched"]));
    let event_id = snapshot
        .lines()
        .find_map(|line| line.strip_prefix("event: "))
        .unwrap();

    let out = stdout(
        repo.arc(&wt)
            .args(["watch", "watched", "--until", "snapshot", "--json"]),
    );
    let value: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(value["event_type"], "watch-reached");
    assert_eq!(value["condition"], "snapshot");
    assert_eq!(value["event_id"], event_id, "{value}");
    assert!(value["change_id"].as_str().unwrap().starts_with("watched-"));

    // A timeout is an outcome a script branches on, so it is JSON too.
    let out = repo
        .arc(&wt)
        .args([
            "watch",
            "watched",
            "--until",
            "integrated",
            "--timeout",
            "1",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let value: serde_json::Value =
        serde_json::from_str(String::from_utf8_lossy(&out.stdout).trim()).unwrap();
    assert_eq!(value["event_type"], "watch-timeout");
}

/// A condition derived from elapsed time or from policy is satisfied by no
/// event, and a field that otherwise holds an event ID should not sometimes
/// hold a placeholder.
#[test]
fn watch_json_omits_the_event_id_for_a_derived_condition() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "derived"]));
    let wt = repo.home.join(".worktrees/repo-derived");
    repo.commit(&wt, "work.rs", "done\n", "feat: work");
    stdout(repo.arc(&wt).args(["snapshot", "derived"]));
    repo.arc(&wt)
        .args(["review", "derived", "--verdict", "approved"])
        .assert()
        .success();

    let out = stdout(repo.arc(&wt).args([
        "watch",
        "derived",
        "--until",
        "ready",
        "--timeout",
        &reaching_watch_timeout(),
        "--json",
    ]));
    let value: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(value["condition"], "ready", "{value}");
    assert!(value.get("event_id").is_none(), "{value}");
}

/// Every document a watch emits is one a script parses, so each carries the
/// schema it can pin: reached for one change, for any member, and for every
/// member, timed out, and the copy `--exec` reads on stdin. Under `--all` the
/// document carries it once, not each member it lists.
#[test]
fn every_watch_document_carries_its_schema() {
    let repo = Repo::new();
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "schema-watched", "--tag", "schema-series"]),
    );
    let wt = repo.home.join(".worktrees/repo-schema-watched");
    repo.commit(&wt, "work.rs", "done\n", "feat: work");
    stdout(repo.arc(&wt).args(["snapshot", "schema-watched"]));

    let observed = repo.root.join("schema-hook");
    let command = format!("cat > {}", observed.display());
    let single = json_stdout(repo.arc(&wt).args([
        "watch",
        "schema-watched",
        "--until",
        "snapshot",
        "--json",
        "--exec",
        &command,
    ]));
    assert_eq!(single["schema"], "arc-watch/1", "{single}");
    let hooked: serde_json::Value =
        serde_json::from_str(fs::read_to_string(&observed).unwrap().trim()).unwrap();
    assert_eq!(hooked, single);

    let any = json_stdout(repo.arc(&wt).args([
        "watch",
        "--tag",
        "schema-series",
        "--any",
        "--until",
        "snapshot",
        "--json",
    ]));
    assert_eq!(any["schema"], "arc-watch/1", "{any}");

    let all = json_stdout(repo.arc(&wt).args([
        "watch",
        "--tag",
        "schema-series",
        "--all",
        "--until",
        "snapshot",
        "--json",
    ]));
    assert_eq!(all["schema"], "arc-watch/1", "{all}");
    let members = all["changes"].as_array().unwrap();
    assert_eq!(members.len(), 1, "{all}");
    assert!(members[0].get("schema").is_none(), "{all}");

    let out = repo
        .arc(&wt)
        .args([
            "watch",
            "schema-watched",
            "--until",
            "integrated",
            "--timeout",
            "1",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let timeout: serde_json::Value =
        serde_json::from_str(String::from_utf8_lossy(&out.stdout).trim()).unwrap();
    assert_eq!(timeout["schema"], "arc-watch/1", "{timeout}");
}

/// A tagged program is the unit an orchestrator waits on, and following each
/// member separately loses the interleaving that makes the stream worth
/// reading.
#[test]
fn events_can_follow_a_tagged_program() {
    let repo = Repo::new();
    begin_without_checkout(&repo, "member", &["--tag", "program"]);
    begin_without_checkout(&repo, "outsider", &[]);

    let tagged = stdout(repo.arc(&repo.root).args(["events", "--tag", "program"]));
    assert!(tagged.contains("member"), "{tagged}");
    assert!(!tagged.contains("outsider"), "{tagged}");

    // Membership is what it is when the stream is read, not when it started.
    repo.arc(&repo.root)
        .args(["metadata", "outsider", "--tag", "program"])
        .assert()
        .success();
    let tagged = stdout(repo.arc(&repo.root).args(["events", "--tag", "program"]));
    assert!(tagged.contains("outsider"), "{tagged}");

    // A change and a tag are different scopes.
    repo.arc(&repo.root)
        .args(["events", "--change", "member", "--tag", "program"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("different scopes"));
}

/// Integrate a change owing a review, recorded as opened from `harness`.
fn debt_opened_from(repo: &Repo, slug: &str, harness: &str) -> String {
    let opened = stdout(
        repo.arc(&repo.root)
            .env("ARC_HARNESS", harness)
            .args(["begin", slug]),
    );
    let worktree = repo.home.join(".worktrees").join(format!("repo-{slug}"));
    repo.commit(&worktree, &format!("{slug}.txt"), "work\n", "feat: work");
    stdout(repo.arc(&worktree).args(["snapshot", slug]));
    repo.arc(&repo.root)
        .args(["review", slug, "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["integrate", slug, "--debt", "no reviewer reachable"])
        .assert()
        .success();
    opened_change_id(&opened)
}

/// Every session exports its identity, so a read consulting it would answer a
/// different question in each harness — and `--debt`, which enumerates
/// obligations, would hide the ones another harness opened. Filters come only
/// from flags the caller typed.
#[test]
fn query_filters_on_typed_flags_not_the_exported_identity() {
    let repo = Repo::new();
    let mine = debt_opened_from(&repo, "opened-here", "test");
    let theirs = debt_opened_from(&repo, "opened-elsewhere", "codex");

    // The fixture exports ARC_HARNESS=test, matching exactly one of the two.
    let listed = json_stdout(repo.arc(&repo.root).args(["list", "--json"]));
    let ids = |value: &serde_json::Value| {
        value
            .as_array()
            .unwrap()
            .iter()
            .map(|change| change["change_id"].as_str().unwrap().to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&listed).len(), 2, "{listed}");
    assert!(ids(&listed).contains(&theirs), "{listed}");

    let filtered = json_stdout(
        repo.arc(&repo.root)
            .args(["list", "--harness", "codex", "--json"]),
    );
    assert_eq!(ids(&filtered), vec![theirs.clone()], "{filtered}");

    // A typed flag outranks the exported identity in both directions.
    let filtered = json_stdout(repo.arc(&repo.root).env("ARC_HARNESS", "codex").args([
        "list",
        "--harness",
        "test",
        "--json",
    ]));
    assert_eq!(ids(&filtered), vec![mine.clone()], "{filtered}");

    let debts = json_stdout(repo.arc(&repo.root).args(["list", "--debt", "--json"]));
    assert_eq!(debts["schema"], "arc-debt-list/1", "{debts}");
    assert_eq!(ids(&debts["items"]).len(), 2, "{debts}");
    assert!(ids(&debts["items"]).contains(&theirs), "{debts}");

    // Passing --actor before or after `list --debt` stays in arc-debt-list/1 mode
    // instead of switching to a bare `list` array filtered by opener.
    for argv in [
        vec!["--actor", "somebody-else", "list", "--debt", "--json"],
        vec!["list", "--debt", "--json", "--actor", "somebody-else"],
    ] {
        let debts_with_actor = json_stdout(repo.arc(&repo.root).args(argv));
        assert_eq!(
            debts_with_actor["schema"], "arc-debt-list/1",
            "{debts_with_actor}"
        );
        assert_eq!(
            ids(&debts_with_actor["items"]).len(),
            2,
            "{debts_with_actor}"
        );
    }

    // Passing global --actor or --harness before `list` does not filter by opener.
    let unfiltered = json_stdout(repo.arc(&repo.root).args([
        "--actor",
        "somebody-else",
        "--harness",
        "codex",
        "list",
        "--json",
    ]));
    assert_eq!(ids(&unfiltered).len(), 2, "{unfiltered}");

    // The identity still reaches the ledger: it is recorded, not consulted.
    let opened_harnesses = json_stdout(repo.arc(&repo.root).args(["show", &theirs, "--json"]));
    assert_eq!(opened_harnesses["opened_harness"], "codex");
}

#[test]
fn aggregate_views_keep_healthy_changes_when_one_reduction_fails() {
    let repo = Repo::new();
    repo.declare_gates_locally("[gates.unit]\ncommand = 'true'\n");
    let (bad, bad_wt, _) = change_with_patchset(&repo, "unreducible");
    let (good, good_wt, _) = change_with_patchset(&repo, "readable");
    repo.arc(&good_wt)
        .args(["metadata", &good, "--blocked-by", &bad])
        .assert()
        .success();
    repo.arc(&good_wt)
        .args(["verify", "--all"])
        .assert()
        .success();
    repo.arc(&good_wt)
        .args(["review", "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&bad_wt)
        .args(["verify", "--all"])
        .assert()
        .success();
    repo.arc(&bad_wt)
        .args(["verify", "--all", "--skip-green"])
        .assert()
        .success();
    rewrite_event(&repo, &bad, "verification-reused", |event| {
        event["evidence_event_id"] = "absent-evidence".into();
    });
    for args in [
        vec!["list"],
        vec!["list", "--json"],
        vec!["stats", "--json"],
        vec!["catchup", "--json"],
        vec!["workspace", "list", "--json"],
        vec!["workspace", "inbox", "--json"],
        vec!["workspace", "backlog", "--items", "--json"],
        vec!["workspace", "report", "--json"],
    ] {
        let code = if args.first() == Some(&"workspace") && args.get(1) == Some(&"report") {
            16
        } else {
            0
        };
        repo.arc(&repo.root)
            .args(args)
            .assert()
            .code(code)
            .stdout(predicates::str::contains(&good))
            .stderr(predicates::str::contains(format!(
                "unreadable change {bad}"
            )))
            .stderr(predicates::str::contains(
                "unknown or later evidence absent-evidence",
            ));
    }
    let query = json_stdout(repo.arc(&repo.root).args(["list", "--json"]));
    assert_eq!(query.as_array().unwrap().len(), 1);
    assert_eq!(query[0]["change_id"], good);
    let output = repo
        .arc(&good_wt)
        .args(["status"])
        .assert()
        .success()
        .stderr(predicates::str::contains(format!(
            "unreadable change {bad}"
        )))
        .get_output()
        .stdout
        .clone();
    let status: serde_json::Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(status["change_id"], good);
    repo.arc(&good_wt).args(["is-blocked"]).assert().code(1);
    repo.arc(&good_wt).args(["check"]).assert().code(7);
    for args in [
        vec!["show", &bad, "--json"],
        vec!["status", &bad],
        vec!["check", &bad],
        vec!["message", &bad, "--list", "--json"],
        vec!["stats", "--change", &bad, "--by-model", "--json"],
    ] {
        repo.arc(&repo.root)
            .args(args)
            .assert()
            .failure()
            .stderr(predicates::str::contains(
                "unknown or later evidence absent-evidence",
            ));
    }
    for args in [
        vec!["stats", "--tag", "unselected", "--json"],
        vec!["stats", "--provenance", "--json"],
        vec!["stats", "--by-model", "--json"],
        vec!["changelog", "--json"],
    ] {
        let code = if args.first() == Some(&"workspace") && args.get(1) == Some(&"report") {
            16
        } else {
            0
        };
        repo.arc(&repo.root)
            .args(args)
            .assert()
            .code(code)
            .stderr(predicates::str::contains(format!(
                "unreadable change {bad}"
            )));
    }
    let changelog = "# Changelog\n\n## [Unreleased]\n";
    fs::write(repo.root.join("CHANGELOG.md"), changelog).unwrap();
    repo.arc(&repo.root)
        .args(["changelog", "--write"])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "unknown or later evidence absent-evidence",
        ));
    assert_eq!(
        fs::read_to_string(repo.root.join("CHANGELOG.md")).unwrap(),
        changelog
    );
    // A graph mutation cannot infer the absence of a cycle from partial state.
    repo.arc(&good_wt)
        .args(["metadata", &good, "--blocked-by", &bad])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "unknown or later evidence absent-evidence",
        ));
}

#[test]
fn aggregate_views_report_a_malformed_event_and_keep_other_rows() {
    let repo = Repo::new();
    let bad = begin_change(&repo, "malformed", None);
    let good = begin_change(&repo, "readable", None);
    let event = fs::read_dir(event_dir(&repo, &bad))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    fs::write(event, b"invalid json\n").unwrap();
    repo.arc(&repo.root)
        .args(["list", "--json"])
        .assert()
        .success()
        .stdout(predicates::str::contains(&good))
        .stderr(predicates::str::contains(format!(
            "unreadable change {bad}"
        )));
    repo.arc(&repo.root)
        .args(["show", &bad, "--json"])
        .assert()
        .failure();
}

/// Set every entry under `root` to read-only (directories stay traversable),
/// or back to writable, so a test can hold a ledger the way a read-only
/// mount presents it.
fn set_tree_writable(root: &Path, writable: bool) {
    use std::os::unix::fs::PermissionsExt;
    let metadata = fs::symlink_metadata(root).unwrap();
    if metadata.file_type().is_symlink() {
        return;
    }
    let is_dir = metadata.is_dir();
    let mode = match (is_dir, writable) {
        (true, true) => 0o700,
        (true, false) => 0o500,
        (false, true) => 0o600,
        (false, false) => 0o400,
    };
    if is_dir && writable {
        fs::set_permissions(root, fs::Permissions::from_mode(mode)).unwrap();
    }
    if is_dir {
        for entry in fs::read_dir(root).unwrap() {
            set_tree_writable(&entry.unwrap().path(), writable);
        }
    }
    if !(is_dir && writable) {
        fs::set_permissions(root, fs::Permissions::from_mode(mode)).unwrap();
    }
}

fn assert_a_frozen_ledger_reads(keep_lock: bool) {
    let repo = Repo::new();
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "frozen-ledger", "--no-worktree"]),
    );
    let ledger = repo.root.join(".git/arc");
    let before = stdout(repo.arc(&repo.root).args(["events"]));
    let exported = repo.home.join("frozen-before.json");
    stdout(repo.arc(&repo.root).args([
        "replica",
        "bundle",
        "export",
        "frozen-ledger",
        "--output",
        exported.to_str().unwrap(),
    ]));
    // A ledger last written by an arc that took no event lock has none on
    // disk, and a reader has no right to create one.
    if !keep_lock {
        fs::remove_file(ledger.join("locks/event-ids.lock")).unwrap();
    }
    let locks_before = fs::read_dir(ledger.join("locks")).map(|d| d.count()).ok();
    set_tree_writable(&ledger, false);
    let replay = repo.arc(&repo.root).args(["events"]).assert().try_success();
    let frozen_export = repo.home.join("frozen-after.json");
    let export = repo
        .arc(&repo.root)
        .args([
            "replica",
            "bundle",
            "export",
            "frozen-ledger",
            "--output",
            frozen_export.to_str().unwrap(),
        ])
        .assert()
        .try_success();
    set_tree_writable(&ledger, true);
    let replay = replay.unwrap_or_else(|error| panic!("events on a read-only ledger: {error}"));
    export.unwrap_or_else(|error| panic!("export on a read-only ledger: {error}"));
    assert_eq!(String::from_utf8_lossy(&replay.get_output().stdout), before);
    assert_eq!(
        fs::read(&frozen_export).unwrap(),
        fs::read(&exported).unwrap()
    );
    assert_eq!(
        fs::read_dir(ledger.join("locks")).map(|d| d.count()).ok(),
        locks_before,
        "a reader created lock metadata"
    );
}

#[test]
fn events_and_export_read_a_ledger_whose_event_lock_exists_but_is_unwritable() {
    assert_a_frozen_ledger_reads(true);
}

#[test]
fn events_and_export_read_a_ledger_that_has_no_event_lock() {
    assert_a_frozen_ledger_reads(false);
}

/// Claim: `arc ledger status --json` distinguishes no-repository, absent,
/// empty, present, and unreadable ledgers without creating any ledger files,
/// locks, or Git refs, while `arc list --json` keeps its plain JSON array
/// output and creates no ledger on a fresh repository.
#[test]
fn ledger_status_distinguishes_all_states_without_mutating_fresh_repo() {
    use std::os::unix::fs::PermissionsExt;

    let repo = Repo::new();

    // 1. No repository (isolated from parent repos with GIT_CEILING_DIRECTORIES).
    let outside = repo.home.join("no-git-dir");
    fs::create_dir_all(&outside).unwrap();
    let out = repo
        .arc(&outside)
        .env("GIT_CEILING_DIRECTORIES", &repo.home)
        .args(["ledger", "status", "--json"])
        .assert()
        .success();
    let parsed: serde_json::Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(parsed["schema"], "arc-ledger-status/1");
    assert_eq!(parsed["state"], "no-repository");
    assert_eq!(parsed["ledger_exists"], false);
    assert!(parsed["ledger_root"].is_null());
    assert!(parsed["repository_id"].is_null());
    assert!(parsed["change_count"].is_null());
    assert!(parsed["cause"].is_null());

    let text_out = stdout(
        repo.arc(&outside)
            .env("GIT_CEILING_DIRECTORIES", &repo.home)
            .args(["ledger", "status"]),
    );
    assert!(text_out.contains("state: no-repository"), "{text_out}");

    // 2. Fresh Git repository with no initialized ledger (zero-mutation control).
    let ledger = repo.root.join(".git/arc");
    assert!(!ledger.exists(), "fresh repo starts without .git/arc");
    let refs_before = git_out(&repo.root, &["for-each-ref"]);

    let absent = json_stdout(repo.arc(&repo.root).args(["ledger", "status", "--json"]));
    assert_eq!(absent["schema"], "arc-ledger-status/1");
    assert_eq!(absent["state"], "absent");
    assert_eq!(absent["ledger_exists"], false);
    assert_eq!(
        absent["ledger_root"].as_str().map(PathBuf::from),
        Some(ledger.canonicalize().unwrap_or_else(|_| ledger.clone()))
    );
    assert!(absent["repository_id"].is_null());
    assert!(absent["change_count"].is_null());
    assert!(absent["cause"].is_null());

    let list_absent = json_stdout(repo.arc(&repo.root).args(["list", "--json"]));
    assert_eq!(list_absent, serde_json::json!([]));
    assert!(
        !ledger.exists(),
        "ledger status and list must not create .git/arc on a fresh repo"
    );
    assert_eq!(
        git_out(&repo.root, &["for-each-ref"]),
        refs_before,
        "ledger status and list must not write Git refs"
    );

    // 3. Initialized empty ledger (config.json present, zero changes).
    fs::create_dir_all(&ledger).unwrap();
    let repo_id = "01J00000000000000000000001";
    fs::write(
        ledger.join("config.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "schema_version": 1,
            "repository_id": repo_id,
            "created_at": "2026-10-16T00:00:00Z"
        }))
        .unwrap(),
    )
    .unwrap();
    let empty = json_stdout(repo.arc(&repo.root).args(["ledger", "status", "--json"]));
    assert_eq!(empty["schema"], "arc-ledger-status/1");
    assert_eq!(empty["state"], "empty");
    assert_eq!(empty["ledger_exists"], true);
    assert_eq!(empty["repository_id"], repo_id);
    assert_eq!(empty["change_count"], 0);
    assert!(empty["cause"].is_null());
    assert_eq!(
        json_stdout(repo.arc(&repo.root).args(["list", "--json"])),
        serde_json::json!([])
    );

    // 4. Populated ledger (at least one change).
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "presence-demo", "--no-worktree"]),
    );
    let present = json_stdout(repo.arc(&repo.root).args(["ledger", "status", "--json"]));
    assert_eq!(present["state"], "present");
    assert_eq!(present["ledger_exists"], true);
    assert_eq!(present["repository_id"], repo_id);
    assert_eq!(present["change_count"], 1);
    assert!(present["cause"].is_null());
    assert_eq!(
        json_stdout(repo.arc(&repo.root).args(["list", "--json"]))
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // 5a. Unreadable ledger: unreadable changes directory.
    let changes_dir = ledger.join("changes");
    fs::set_permissions(&changes_dir, fs::Permissions::from_mode(0o000)).unwrap();
    let unreadable_changes = repo
        .arc(&repo.root)
        .args(["ledger", "status", "--json"])
        .assert()
        .code(1);
    fs::set_permissions(&changes_dir, fs::Permissions::from_mode(0o700)).unwrap();
    let parsed: serde_json::Value =
        serde_json::from_slice(&unreadable_changes.get_output().stdout).unwrap();
    assert_eq!(parsed["schema"], "arc-ledger-status/1");
    assert_eq!(parsed["state"], "unreadable");
    assert_eq!(parsed["ledger_exists"], true);
    assert_eq!(parsed["repository_id"], repo_id);
    assert!(parsed["cause"].as_str().is_some_and(|c| !c.is_empty()));

    // 5b. Unreadable ledger: malformed config.json.
    let saved_config = fs::read(ledger.join("config.json")).unwrap();
    fs::write(ledger.join("config.json"), b"not json\n").unwrap();
    let unreadable_cfg = repo
        .arc(&repo.root)
        .args(["ledger", "status", "--json"])
        .assert()
        .code(1);
    fs::write(ledger.join("config.json"), &saved_config).unwrap();
    let parsed: serde_json::Value =
        serde_json::from_slice(&unreadable_cfg.get_output().stdout).unwrap();
    assert_eq!(parsed["state"], "unreadable");
    assert!(parsed["ledger_exists"].is_null());
    assert!(parsed["cause"]
        .as_str()
        .is_some_and(|c| c.contains("config.json")));

    // 5c. Unreadable repository metadata: broken .git gitfile must not report no-repository.
    let broken_gitfile = repo.home.join("broken-gitfile");
    fs::create_dir_all(&broken_gitfile).unwrap();
    fs::write(
        broken_gitfile.join(".git"),
        "gitdir: /nonexistent/arc-ledger-status-target\n",
    )
    .unwrap();
    let broken_out = repo
        .arc(&broken_gitfile)
        .env("GIT_CEILING_DIRECTORIES", &repo.home)
        .args(["ledger", "status", "--json"])
        .assert()
        .code(1);
    let parsed: serde_json::Value =
        serde_json::from_slice(&broken_out.get_output().stdout).unwrap();
    assert_eq!(parsed["state"], "unreadable");
    assert!(parsed["cause"].as_str().is_some_and(|c| !c.is_empty()));

    // 5d. Unreadable .git directory must not masquerade as no-repository.
    let locked_git_repo = repo.home.join("locked-git-repo");
    fs::create_dir_all(locked_git_repo.join(".git")).unwrap();
    fs::set_permissions(
        locked_git_repo.join(".git"),
        fs::Permissions::from_mode(0o000),
    )
    .unwrap();
    let locked_out = repo
        .arc(&locked_git_repo)
        .env("GIT_CEILING_DIRECTORIES", &repo.home)
        .args(["ledger", "status", "--json"])
        .assert()
        .code(1);
    fs::set_permissions(
        locked_git_repo.join(".git"),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    let parsed: serde_json::Value =
        serde_json::from_slice(&locked_out.get_output().stdout).unwrap();
    assert_eq!(parsed["state"], "unreadable");
    assert!(parsed["cause"].as_str().is_some_and(|c| !c.is_empty()));
}

/// Claim: `arc ledger status` reuses the standard discovery path across Git
/// worktrees (`gitdir`), `ARC_DATA_DIR`, and `ARC_DATA_ROOT` without creating
/// directories or config files when the target ledger is absent.
#[test]
fn ledger_status_supports_redirected_storage_without_creating_files() {
    let repo = Repo::new();
    let linked = repo.home.join("linked-wt");
    git(
        &repo.root,
        &[
            "worktree",
            "add",
            "-b",
            "wt-branch",
            linked.to_str().unwrap(),
        ],
    );
    let shared_ledger = repo.root.join(".git/arc");
    assert!(!shared_ledger.exists());

    // Linked worktree before ledger initialization.
    let wt_absent = json_stdout(repo.arc(&linked).args(["ledger", "status", "--json"]));
    assert_eq!(wt_absent["state"], "absent");
    assert_eq!(wt_absent["ledger_exists"], false);
    assert_eq!(
        wt_absent["ledger_root"].as_str().map(PathBuf::from),
        Some(
            shared_ledger
                .canonicalize()
                .unwrap_or_else(|_| shared_ledger.clone())
        )
    );
    assert!(
        !shared_ledger.exists(),
        "worktree ledger status must not create shared .git/arc"
    );

    // ARC_DATA_DIR pointing to an absent path.
    let redirected = repo.home.join("redirected-ledger");
    let dir_absent = json_stdout(
        repo.arc(&repo.root)
            .env("ARC_DATA_DIR", &redirected)
            .args(["ledger", "status", "--json"]),
    );
    assert_eq!(dir_absent["state"], "absent");
    assert_eq!(dir_absent["ledger_root"], redirected.display().to_string());
    assert!(
        !redirected.exists(),
        "ARC_DATA_DIR lookup must not create the directory"
    );

    // ARC_DATA_ROOT pointing to an absent root.
    let data_root = repo.home.join("redirected-data-root");
    let root_absent = json_stdout(
        repo.arc(&repo.root)
            .env("ARC_DATA_ROOT", &data_root)
            .args(["ledger", "status", "--json"]),
    );
    assert_eq!(root_absent["state"], "absent");
    assert!(root_absent["ledger_root"]
        .as_str()
        .is_some_and(|p| p.starts_with(&data_root.display().to_string())));
    assert!(
        !data_root.exists(),
        "ARC_DATA_ROOT lookup must not create the data root"
    );

    // After initializing the shared ledger, the linked worktree sees it as present.
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "shared-wt", "--no-worktree"]),
    );
    let wt_present = json_stdout(repo.arc(&linked).args(["ledger", "status", "--json"]));
    assert_eq!(wt_present["state"], "present");
    assert_eq!(wt_present["ledger_exists"], true);
    assert_eq!(wt_present["change_count"], 1);

    // Initializing under ARC_DATA_DIR makes ARC_DATA_DIR report present while
    // leaving its own change count independent.
    stdout(repo.arc(&repo.root).env("ARC_DATA_DIR", &redirected).args([
        "begin",
        "redirected-only",
        "--no-worktree",
    ]));
    let dir_present = json_stdout(
        repo.arc(&repo.root)
            .env("ARC_DATA_DIR", &redirected)
            .args(["ledger", "status", "--json"]),
    );
    assert_eq!(dir_present["state"], "present");
    assert_eq!(dir_present["change_count"], 1);
    assert_eq!(dir_present["ledger_root"], redirected.display().to_string());
}

/// Claim: `arc events --id <EVENT_ID>` resolves both repository-scoped and
/// change-scoped raw events directly from event files even when change
/// projection/replay fails, emits one `arc-event/1` JSON record, and writes
/// nothing to the ledger or Git refs.
#[test]
fn events_by_id_resolves_repository_and_change_events_even_when_projection_is_broken() {
    let repo = Repo::new();
    let out = stdout(
        repo.arc(&repo.root)
            .args(["begin", "event-lookup", "--no-worktree"]),
    );
    let change_id = opened_change_id(&out);
    let base_rev = git_out(&repo.root, &["rev-parse", "HEAD"]);

    // Produce a change-scoped verification event.
    fs::write(repo.root.join("lookup.txt"), "hello\n").unwrap();
    git(&repo.root, &["add", "lookup.txt"]);
    git(&repo.root, &["commit", "-m", "add lookup fixture"]);
    let head_rev = git_out(&repo.root, &["rev-parse", "HEAD"]);
    stdout(repo.arc(&repo.root).args(["snapshot", &change_id]));
    stdout(
        repo.arc(&repo.root)
            .args(["verify", &change_id, "--command", "true"]),
    );

    // Produce a repository-scoped history-rewritten event.
    let map_file = repo.home.join("rewrite.map");
    fs::write(&map_file, format!("{base_rev} {head_rev}\n")).unwrap();
    stdout(repo.arc(&repo.root).args([
        "history",
        "rewrite",
        "--map",
        map_file.to_str().unwrap(),
        "--reason",
        "lookup test rewrite",
    ]));

    let all_lines = stdout(repo.arc(&repo.root).args(["events"]));
    let all_events: Vec<serde_json::Value> = all_lines
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let verify_event = all_events
        .iter()
        .find(|ev| ev["event_type"] == "verification-recorded")
        .expect("verification-recorded event");
    let verify_id = verify_event["event_id"].as_str().unwrap().to_string();
    let rewrite_event = all_events
        .iter()
        .find(|ev| ev["event_type"] == "history-rewritten")
        .expect("history-rewritten event");
    let rewrite_id = rewrite_event["event_id"].as_str().unwrap().to_string();

    // Passing an event ID to `arc show` hints at `arc events --id`.
    repo.arc(&repo.root)
        .args(["show", &verify_id])
        .assert()
        .failure()
        .stderr(
            predicates::str::contains("no change matches").and(predicates::str::contains(format!(
                "arc events --id {verify_id}"
            ))),
        );

    // Corrupt a sibling event in the change so projection/replay fails.
    fs::write(
        event_dir(&repo, &change_id).join("01ZZZZZZZZZZZZZZZZZZZZZZZZ.json"),
        b"not valid json\n",
    )
    .unwrap();
    repo.arc(&repo.root)
        .args(["show", &change_id])
        .assert()
        .failure();

    // Freeze the ledger read-only and remove the event-ids lock to prove zero writes.
    let ledger = repo.root.join(".git/arc");
    let lock_file = ledger.join("locks/event-ids.lock");
    if lock_file.exists() {
        fs::remove_file(&lock_file).unwrap();
    }
    let refs_before = git_out(&repo.root, &["for-each-ref"]);
    set_tree_writable(&ledger, false);

    let found_change = repo
        .arc(&repo.root)
        .args(["events", "--id", &verify_id])
        .assert()
        .try_success();
    let found_repo = repo
        .arc(&repo.root)
        .args(["events", "--id", &rewrite_id])
        .assert()
        .try_success();

    set_tree_writable(&ledger, true);

    let found_change =
        found_change.expect("change event lookup must succeed on frozen broken change");
    let found_repo = found_repo.expect("repository event lookup must succeed on frozen ledger");

    let change_doc: serde_json::Value =
        serde_json::from_slice(&found_change.get_output().stdout).unwrap();
    assert_eq!(change_doc["schema"], "arc-event/1");
    assert_eq!(change_doc["scope"], "change");
    assert_eq!(change_doc["change_id"], change_id);
    assert_eq!(change_doc["event_id"], verify_id);
    assert_eq!(change_doc["event"], *verify_event);

    let repo_doc: serde_json::Value =
        serde_json::from_slice(&found_repo.get_output().stdout).unwrap();
    assert_eq!(repo_doc["schema"], "arc-event/1");
    assert_eq!(repo_doc["scope"], "repository");
    assert!(repo_doc["change_id"].is_null());
    assert_eq!(repo_doc["event_id"], rewrite_id);
    assert_eq!(repo_doc["event"], *rewrite_event);

    assert!(
        !lock_file.exists(),
        "events --id must not create lock files"
    );
    assert_eq!(
        git_out(&repo.root, &["for-each-ref"]),
        refs_before,
        "events --id must not write Git refs"
    );
}

/// Claim: `arc events --id` reports missing, ambiguous, and unreadable records
/// explicitly (never silently empty or ambiguous), writes nothing on a fresh
/// repository, and preserves existing stream filters.
#[test]
fn events_by_id_reports_missing_ambiguous_and_unreadable_explicitly_without_writes() {
    let repo = Repo::new();
    let ledger = repo.root.join(".git/arc");
    assert!(!ledger.exists());

    // Missing on a fresh repo with no ledger creates nothing.
    let missing_fresh = repo
        .arc(&repo.root)
        .args(["events", "--id", "01J00000000000000000000000"])
        .assert()
        .failure();
    assert!(missing_fresh.get_output().stdout.is_empty());
    let stderr = String::from_utf8_lossy(&missing_fresh.get_output().stderr);
    assert!(stderr.contains("missing"), "{stderr}");
    assert!(!ledger.exists(), "events --id must not initialize .git/arc");

    let out = stdout(
        repo.arc(&repo.root)
            .args(["begin", "event-errors", "--no-worktree"]),
    );
    let change_id = opened_change_id(&out);
    let stream = stdout(
        repo.arc(&repo.root)
            .args(["events", "--change", &change_id]),
    );
    let opening: serde_json::Value = serde_json::from_str(stream.lines().next().unwrap()).unwrap();
    let opening_id = opening["event_id"].as_str().unwrap().to_string();

    // Missing in an initialized ledger.
    let missing = repo
        .arc(&repo.root)
        .args(["events", "--id", "01J00000000000000000000000"])
        .assert()
        .failure();
    assert!(missing.get_output().stdout.is_empty());
    assert!(String::from_utf8_lossy(&missing.get_output().stderr).contains("missing"));

    // Type filter mismatch is explicit missing.
    let wrong_type = repo
        .arc(&repo.root)
        .args([
            "events",
            "--id",
            &opening_id,
            "--type",
            "verification-recorded",
        ])
        .assert()
        .failure();
    assert!(wrong_type.get_output().stdout.is_empty());
    let stderr = String::from_utf8_lossy(&wrong_type.get_output().stderr);
    assert!(
        stderr.contains("missing") && stderr.contains("--type verification-recorded"),
        "{stderr}"
    );

    // Ambiguous event ID present in both repository and change scopes.
    let dup_id = "01J00000000000000000000DUP";
    let mut dup_change = opening.clone();
    dup_change["event_id"] = dup_id.into();
    fs::write(
        event_dir(&repo, &change_id).join(format!("{dup_id}.json")),
        serde_json::to_vec_pretty(&dup_change).unwrap(),
    )
    .unwrap();
    let repo_events_dir = ledger.join("repository/events");
    fs::create_dir_all(&repo_events_dir).unwrap();
    let mut dup_repo = opening.clone();
    dup_repo["event_id"] = dup_id.into();
    dup_repo["change_id"] = "repository".into();
    fs::write(
        repo_events_dir.join(format!("{dup_id}.json")),
        serde_json::to_vec_pretty(&dup_repo).unwrap(),
    )
    .unwrap();

    let ambiguous = repo
        .arc(&repo.root)
        .args(["events", "--id", dup_id])
        .assert()
        .failure();
    assert!(ambiguous.get_output().stdout.is_empty());
    let stderr = String::from_utf8_lossy(&ambiguous.get_output().stderr);
    assert!(
        stderr.contains("ambiguous")
            && stderr.contains("repository")
            && stderr.contains(&change_id),
        "{stderr}"
    );

    // Narrowing with --repository or --change disambiguates cleanly.
    let narrowed_repo =
        json_stdout(
            repo.arc(&repo.root)
                .args(["events", "--id", dup_id, "--repository"]),
        );
    assert_eq!(narrowed_repo["scope"], "repository");
    let narrowed_change = json_stdout(
        repo.arc(&repo.root)
            .args(["events", "--id", dup_id, "--change", &change_id]),
    );
    assert_eq!(narrowed_change["scope"], "change");
    assert_eq!(narrowed_change["change_id"], change_id);

    // Unreadable target event file reports explicit unreadable failure.
    let bad_id = "01J00000000000000000000BAD";
    fs::write(
        event_dir(&repo, &change_id).join(format!("{bad_id}.json")),
        b"{not json\n",
    )
    .unwrap();
    let unreadable = repo
        .arc(&repo.root)
        .args(["events", "--id", bad_id])
        .assert()
        .failure();
    assert!(unreadable.get_output().stdout.is_empty());
    let stderr = String::from_utf8_lossy(&unreadable.get_output().stderr);
    assert!(
        stderr.contains("unreadable") && stderr.contains("malformed"),
        "{stderr}"
    );

    // Remove the synthetic corrupt file and verify existing stream filters still work.
    fs::remove_file(event_dir(&repo, &change_id).join(format!("{bad_id}.json"))).unwrap();
    let filtered = stdout(repo.arc(&repo.root).args([
        "events",
        "--change",
        &change_id,
        "--type",
        "change-opened",
    ]));
    let filtered_events: Vec<serde_json::Value> = filtered
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(
        filtered_events
            .iter()
            .any(|ev| ev["event_id"] == opening_id),
        "{filtered}"
    );
}
