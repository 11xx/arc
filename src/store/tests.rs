use super::*;
use crate::process_group::test_support::HANG_BOUND;
use std::sync::mpsc;

/// What a thread waiting on a lock reports, in the order it happened.
#[derive(Debug, PartialEq)]
enum LockStep {
    /// One attempt found the lock held.
    Contended,
    /// The wait's work finished.
    Done,
}

/// Run `work` on a thread that reports each lock attempt finding its lock
/// held, then its own completion, on one ordered channel.
fn observe_lock_wait<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> (mpsc::Receiver<LockStep>, std::thread::JoinHandle<T>) {
    let (steps, observed) = mpsc::channel();
    let handle = std::thread::spawn(move || {
        let contended = steps.clone();
        LOCK_CONTENTION.set(Some(Box::new(move || {
            let _ = contended.send(LockStep::Contended);
        })));
        let value = work();
        let _ = steps.send(LockStep::Done);
        value
    });
    (observed, handle)
}

/// Assert the observed thread is held at its lock: it found the lock
/// held, retried, and found it held again, and finished nothing first.
fn assert_held_at_lock(observed: &mpsc::Receiver<LockStep>) {
    for _ in 0..2 {
        assert_eq!(
            observed.recv_timeout(HANG_BOUND).unwrap(),
            LockStep::Contended,
            "the waiter finished while the lock was held"
        );
    }
}

/// Wait for the observed thread to finish once the lock is free.
fn await_done(observed: &mpsc::Receiver<LockStep>) {
    while observed.recv_timeout(HANG_BOUND).unwrap() != LockStep::Done {}
}

fn test_store(root: &Path) -> Store {
    Store::for_tests(root)
}

fn ordering_event(change: &str, id: ulid::Ulid) -> Event {
    serde_json::from_value(serde_json::json!({
        "schema_version": 1, "event_id": id.to_string(), "repository_id": "repo",
        "change_id": change, "actor": "tester", "created_at": chrono::Utc::now(),
        "event_type": "hold-set", "reason": "ordering"
    }))
    .unwrap()
}

fn ordering_draft(change: &str) -> LocalEvent {
    let mut event = ordering_event(change, ulid::Ulid::default());
    event.event_id.clear();
    LocalEvent::draft(event)
}

/// Claim: of two local writers in one millisecond, the second waits until
/// the first publishes its issued id and then issues a later one. Rejects
/// event ids published out of order.
#[test]
fn local_writers_issue_ids_in_publication_order_in_one_millisecond() {
    let dir = tempfile::tempdir().unwrap();
    let floor = ulid::Ulid::from_parts(ulid::Ulid::new().timestamp_ms() + 60_000, 0);
    test_store(dir.path())
        .append_event(&ordering_event("seed", floor))
        .unwrap();
    let (issued, wait) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let root = dir.path().to_path_buf();
    let first = std::thread::spawn(move || {
        let store = test_store(&root);
        let mut event = ordering_draft("first");
        EVENT_ID_CANDIDATE.set(Some(floor.increment().unwrap().increment().unwrap()));
        LOCAL_PUBLICATION_PAUSE.set(Some((issued, released)));
        store.append_local_event(&mut event).unwrap();
        event.event_id.clone()
    });
    let root = dir.path().to_path_buf();
    // The second writer starts once the first holds an issued ID, and
    // must wait for the first to publish it.
    let (observed, second) = observe_lock_wait(move || {
        wait.recv().unwrap();
        let store = test_store(&root);
        let mut event = ordering_draft("second");
        EVENT_ID_CANDIDATE.set(Some(floor.increment().unwrap()));
        store.append_local_event(&mut event).unwrap();
        event.event_id.clone()
    });
    assert_held_at_lock(&observed);
    release.send(()).unwrap();
    let first = first.join().unwrap();
    await_done(&observed);
    let second_id = second.join().unwrap();
    assert!(first < second_id);
    assert_eq!(
        second_id.parse::<ulid::Ulid>().unwrap().timestamp_ms(),
        floor.timestamp_ms()
    );
}

#[test]
fn local_id_marker_recovers_after_deletion_and_when_behind() {
    let dir = tempfile::tempdir().unwrap();
    let store = test_store(dir.path());
    let floor = ulid::Ulid::from_parts(ulid::Ulid::new().timestamp_ms() + 60_000, 0);
    let event = ordering_event("first", floor);
    store.append_event(&event).unwrap();
    let marker = dir.path().join("event-id");
    assert_eq!(fs::read_to_string(&marker).unwrap().trim(), event.event_id);
    fs::remove_file(&marker).unwrap();
    fs::remove_file(dir.path().join("event-id-floor")).unwrap();
    let mut next = ordering_draft("second");
    EVENT_ID_CANDIDATE.set(Some(floor));
    store.append_local_event(&mut next).unwrap();
    assert_eq!(fs::read_to_string(&marker).unwrap().trim(), next.event_id);
    fs::write(&marker, floor.to_string()).unwrap();
    let mut last = ordering_draft("third");
    EVENT_ID_CANDIDATE.set(Some(floor));
    store.append_local_event(&mut last).unwrap();
    assert!(last.event_id > next.event_id);
    assert_eq!(fs::read_to_string(&marker).unwrap().trim(), last.event_id);
}

#[test]
fn an_initialized_local_append_does_not_read_other_changes() {
    let dir = tempfile::tempdir().unwrap();
    let store = test_store(dir.path());
    store
        .append_event(&ordering_event("seed", ulid::Ulid::new()))
        .unwrap();
    create_private_dir_all(&dir.path().join("changes/unreadable")).unwrap();
    fs::write(
        dir.path().join("changes/unreadable/events"),
        b"not a directory",
    )
    .unwrap();
    let mut event = ordering_draft("local");
    store.append_local_event(&mut event).unwrap();
    assert!(store.event_is_published(&event).unwrap());
    fs::remove_file(dir.path().join("event-id")).unwrap();
    assert!(store
        .append_local_event(&mut ordering_draft("recovery"))
        .is_err());
}

/// Claim: a provisional event carries the invocation stamped when its
/// intent was saved: read back from the saved intent, it publishes,
/// confirms and republishes against its ledger file, which holds that same
/// stamp. Rejects restamping at publication, which would make the
/// published event differ from the attempted one.
#[test]
fn a_saved_intent_publishes_the_invocation_it_was_stamped_with() {
    let dir = tempfile::tempdir().unwrap();
    let store = test_store(dir.path());
    let mut intent = crate::commands::provisional::Intent {
        event: ordering_draft("stamped").into_event(),
        old_staging: None,
    };
    store.write_provisional_intent(&mut intent).unwrap();
    assert_eq!(
        intent.event.invocation_id.as_deref(),
        Some(crate::ids::invocation_id())
    );
    let saved = store.provisional_intent("stamped").unwrap().unwrap();
    // Publication runs later in the process than the reservation.
    std::thread::sleep(std::time::Duration::from_millis(5));
    store.publish_provisional_event(&saved.event).unwrap();
    store.publish_provisional_event(&saved.event).unwrap();
    let path = store
        .events_dir("stamped")
        .join(format!("{}.json", saved.event.event_id));
    let published: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(published, serde_json::to_value(&intent.event).unwrap());
    assert!(published["invocation_elapsed_ms"].is_u64(), "{published}");
}

#[test]
fn provisional_reservation_allows_later_local_publication_before_exact_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let store = test_store(dir.path());
    let mut intent = crate::commands::provisional::Intent {
        event: ordering_draft("reserved").into_event(),
        old_staging: None,
    };
    store.write_provisional_intent(&mut intent).unwrap();
    let reserved = intent.event.event_id.clone();
    // No ledger lock spans the work that binds refs to this identity.
    drop(store.lock_event_ids().unwrap());
    let other = test_store(dir.path());
    let mut later = ordering_draft("later");
    other.append_local_event(&mut later).unwrap();
    assert!(later.event_id > reserved);
    assert_eq!(
        other.oldest_event_reservation().unwrap().as_deref(),
        Some(reserved.as_str())
    );
    fs::remove_file(dir.path().join("event-id")).unwrap();
    store.publish_provisional_event(&intent.event).unwrap();
    assert_eq!(intent.event.event_id, reserved);
    assert!(later.event_id > reserved);
    assert_eq!(other.oldest_event_reservation().unwrap(), None);
    store.clear_provisional_intent("reserved").unwrap();
}

#[test]
fn event_cursor_readers_share_the_lock_and_exclude_a_writer() {
    let dir = tempfile::tempdir().unwrap();
    let store = test_store(dir.path());
    let mut event = ordering_draft("seed");
    store.append_local_event(&mut event).unwrap();
    let nested = store
        .read_event_cursor(|| store.read_event_cursor(|| Ok(7)))
        .unwrap();
    assert_eq!(nested, 7);
    let held = store.lock_event_ids().unwrap();
    let reader = test_store(dir.path());
    let (observed, waiting) =
        observe_lock_wait(move || reader.read_event_cursor(|| Ok(())).unwrap());
    assert_held_at_lock(&observed);
    drop(held);
    await_done(&observed);
    waiting.join().unwrap();
}

#[test]
fn an_event_cursor_read_never_creates_the_lock() {
    let dir = tempfile::tempdir().unwrap();
    let store = test_store(dir.path());
    store.read_event_cursor(|| Ok(())).unwrap();
    assert!(!dir.path().join("locks").exists());
}

#[test]
fn reservation_cursor_waits_for_the_oldest_and_abandonment_is_durable() {
    let dir = tempfile::tempdir().unwrap();
    let store = test_store(dir.path());
    let mut first = crate::commands::provisional::Intent {
        event: ordering_draft("first").into_event(),
        old_staging: None,
    };
    let mut second = crate::commands::provisional::Intent {
        event: ordering_draft("second").into_event(),
        old_staging: None,
    };
    store.write_provisional_intent(&mut first).unwrap();
    store.write_provisional_intent(&mut second).unwrap();
    store.publish_provisional_event(&second.event).unwrap();
    assert_eq!(
        store.oldest_event_reservation().unwrap(),
        Some(first.event.event_id.clone())
    );
    store.abandon_provisional_reservation(&first.event).unwrap();
    assert_eq!(
        test_store(dir.path()).oldest_event_reservation().unwrap(),
        None
    );
    assert!(store.publish_provisional_event(&first.event).is_err());
    assert!(store.provisional_intent("first").unwrap().is_some());
    store.clear_provisional_intent("first").unwrap();
    store.clear_provisional_intent("second").unwrap();
    fs::remove_file(dir.path().join("event-id")).unwrap();
    fs::remove_file(dir.path().join("event-id-floor")).unwrap();
    let mut later = ordering_draft("later");
    store.append_local_event(&mut later).unwrap();
    assert!(later.event_id > second.event.event_id);
}

#[test]
fn a_failure_issuing_the_second_identity_publishes_no_part_of_a_batch() {
    let dir = tempfile::tempdir().unwrap();
    let store = test_store(dir.path());
    let mut seed = ordering_draft("local");
    store.append_local_event(&mut seed).unwrap();
    let mut events = [ordering_draft("local"), ordering_draft("local")];
    EVENT_ID_CANDIDATE.set(Some(ulid::Ulid::from(u128::MAX)));
    assert!(store.append_local_events(&mut events).is_err());
    assert!(!events[0].event_id.is_empty());
    assert!(events[1].event_id.is_empty());
    assert_eq!(
        store.event_file_ids("local").unwrap(),
        BTreeSet::from([seed.event_id.clone()])
    );
}

#[test]
fn local_publication_refuses_exhausted_and_noncanonical_floors() {
    for floor in ["7ZZZZZZZZZZZZZZZZZZZZZZZZZ", "01arz3ndektsv4rrffq69g5fav"] {
        let dir = tempfile::tempdir().unwrap();
        let store = test_store(dir.path());
        let mut held = ordering_event("held", ulid::Ulid::default());
        held.event_id = floor.into();
        store.append_event(&held).unwrap();
        let mut local = ordering_draft("local");
        assert!(store.append_local_event(&mut local).is_err());
        assert!(local.event_id.is_empty());
        assert!(!store.events_dir("local").exists());
        assert_eq!(
            fs::read_to_string(dir.path().join("event-id")).unwrap(),
            floor
        );
    }
}

/// Claim: an event whose file was written but whose directory sync failed
/// reads as visible but unconfirmed until synced, and a different event
/// under its id reads as unknown. Rejects reporting it absent, which a
/// retry would publish twice, or durable before it is.
#[test]
fn an_event_whose_directory_sync_failed_is_visible_but_unconfirmed() {
    let dir = tempfile::tempdir().unwrap();
    let config = StoreConfig {
        schema_version: 1,
        repository_id: "repo".into(),
        created_at: chrono::Utc::now(),
    };
    fs::write(
        dir.path().join("config.json"),
        serde_json::to_vec(&config).unwrap(),
    )
    .unwrap();
    let store = test_store(dir.path());
    let event: Event = serde_json::from_value(serde_json::json!({
        "schema_version": 1,
        "event_id": "01ARZ3NDEKTSV4RRFFQ69G5FAV",
        "repository_id": "repo",
        "change_id": "change",
        "actor": "tester",
        "created_at": chrono::Utc::now(),
        "event_type": "candidate-retired",
        "candidate_id": "candidate",
    }))
    .unwrap();
    assert_eq!(store.publication_after_failed_append(&event), "absent");
    FAIL_DIRECTORY_SYNC.set(true);
    let failed = store.append_event(&event);
    FAIL_DIRECTORY_SYNC.set(false);
    assert!(failed.is_err());
    assert_eq!(
        store.publication_after_failed_append(&event),
        "visible-unconfirmed"
    );
    store
        .sync_published_event(&serde_json::to_value(&event).unwrap())
        .unwrap();
    let mut different = event.clone();
    different.actor = "other".into();
    assert_eq!(store.publication_after_failed_append(&different), "unknown");
}

/// An append error names its cause: a failed directory sync never reads
/// as a colliding event, and a collision says so.
#[test]
fn an_append_error_names_its_cause() {
    let dir = tempfile::tempdir().unwrap();
    let config = StoreConfig {
        schema_version: 1,
        repository_id: "repo".into(),
        created_at: chrono::Utc::now(),
    };
    fs::write(
        dir.path().join("config.json"),
        serde_json::to_vec(&config).unwrap(),
    )
    .unwrap();
    let store = test_store(dir.path());
    let event: Event = serde_json::from_value(serde_json::json!({
        "schema_version": 1,
        "event_id": "01ARZ3NDEKTSV4RRFFQ69G5FAV",
        "repository_id": "repo",
        "change_id": "change",
        "actor": "tester",
        "created_at": chrono::Utc::now(),
        "event_type": "candidate-retired",
        "candidate_id": "candidate",
    }))
    .unwrap();
    FAIL_DIRECTORY_SYNC.set(true);
    let unsynced = format!("{:#}", store.append_event(&event).unwrap_err());
    FAIL_DIRECTORY_SYNC.set(false);
    assert!(
        !unsynced.contains("already exists"),
        "a sync failure read as a collision: {unsynced}"
    );
    assert!(unsynced.contains("syncing"), "{unsynced}");

    let collided = format!("{:#}", store.append_event(&event).unwrap_err());
    assert!(collided.contains("already exists"), "{collided}");
}

#[test]
fn imported_publications_are_visible_and_confirmable_in_both_scopes() {
    for repository in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let store = test_store(dir.path());
        let event: Event = serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "event_id": "01ARZ3NDEKTSV4RRFFQ69G5FAV",
            "repository_id": "repo", "change_id": "change",
            "actor": "tester", "created_at": chrono::Utc::now(),
            "event_type": "candidate-retired", "candidate_id": "candidate",
        }))
        .unwrap();
        let value = serde_json::to_value(&event).unwrap();
        let batch = ImportBatch {
            schema: "arc-import-batch/1".into(),
            change_id: "change".into(),
            events: if repository {
                Vec::new()
            } else {
                vec![value.clone()]
            },
            repository_events: if repository { vec![value] } else { Vec::new() },
            authorization: None,
        };
        let imports = dir.path().join("imports");
        fs::create_dir(&imports).unwrap();
        fs::write(
            imports.join("batch.json"),
            serde_json::to_vec(&batch).unwrap(),
        )
        .unwrap();
        let visible = |event: &Event| {
            if repository {
                store.repository_event_is_published(event)
            } else {
                store.event_is_published(event)
            }
        };
        assert!(visible(&event).unwrap());
        if !repository {
            store
                .sync_published_event(&serde_json::to_value(&event).unwrap())
                .unwrap();
            store.publish_provisional_event(&event).unwrap();
            assert!(!store.events_dir(&event.change_id).exists());
        }
        let mut different = event.clone();
        different.actor = "other".into();
        assert!(visible(&different).is_err());
        let conflicting = ImportBatch {
            schema: "arc-import-batch/1".into(),
            change_id: "change".into(),
            events: if repository {
                Vec::new()
            } else {
                vec![serde_json::to_value(&different).unwrap()]
            },
            repository_events: if repository {
                vec![serde_json::to_value(&different).unwrap()]
            } else {
                Vec::new()
            },
            authorization: None,
        };
        let conflict = imports.join("conflict.json");
        fs::write(&conflict, serde_json::to_vec(&conflicting).unwrap()).unwrap();
        assert!(
            visible(&event).is_err(),
            "conflicting backing publications were accepted"
        );
        fs::remove_file(conflict).unwrap();
        let mut absent = event.clone();
        absent.event_id = "01ARZ3NDEKTSV4RRFFQ69G5FAW".into();
        assert!(!visible(&absent).unwrap());
        fs::write(imports.join("batch.json"), b"broken").unwrap();
        assert!(visible(&event).is_err());
    }
}

#[test]
fn a_read_only_handle_records_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store {
        read_only: true,
        ..test_store(dir.path())
    };
    let event_id = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
    let bytes = br#"{"event_type":"note-added"}"#;
    assert!(store.append_raw_event("change", event_id, bytes).is_err());
    assert!(store.append_raw_repository_event(event_id, bytes).is_err());
    assert!(!dir.path().join("changes").exists());
    assert!(!dir.path().join("repository").exists());
}

/// Claim: an older reader cannot open a ledger holding a receipt, since it
/// would report the integrated change with nothing observed after it.
#[test]
fn a_post_integration_receipt_stamps_seven_through_typed_and_both_raw_paths() {
    let value = serde_json::json!({"event_type": "post-integration-verification-recorded", "command": "true", "revision": "head", "tree": "tree", "integrated_commit": "head", "result": "pass", "hostname": "host", "runner": "job"});
    let payload: Payload = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(serde_json::to_value(&payload).unwrap(), value);
    for path in ["typed", "raw-change", "raw-repository"] {
        let dir = tempfile::tempdir().unwrap();
        let config = StoreConfig {
            schema_version: 1,
            repository_id: "repo".into(),
            created_at: chrono::Utc::now(),
        };
        fs::write(
            dir.path().join("config.json"),
            serde_json::to_vec(&config).unwrap(),
        )
        .unwrap();
        let store = test_store(dir.path());
        let bytes = serde_json::to_vec(&value).unwrap();
        match path {
            "typed" => store.stamp_format_for(&payload).unwrap(),
            "raw-change" => {
                store.append_raw_event("change", "event", &bytes).unwrap();
            }
            _ => {
                store.append_raw_repository_event("event", &bytes).unwrap();
            }
        }
        let stored: StoreConfig =
            serde_json::from_slice(&fs::read(dir.path().join("config.json")).unwrap()).unwrap();
        assert_eq!(stored.schema_version, 7, "{path}");
    }
}

#[test]
fn candidate_payloads_stamp_seven_through_typed_and_both_raw_paths() {
    let fixtures = [
        serde_json::json!({"event_type": "candidate-registered", "candidate_id": "candidate", "tree": "tree", "brief": {"change_id": "change", "brief_event_id": "version", "digest": "digest"}, "producers": ["producer"]}),
        serde_json::json!({"event_type": "candidate-judged", "candidate_id": "candidate", "judgement": {"kind": "rejected"}, "reason": "reason"}),
        serde_json::json!({"event_type": "candidate-retired", "candidate_id": "candidate"}),
        serde_json::json!({"event_type": "candidate-evidence-received", "candidate_id": "candidate", "evidence": {
            "schema": "arc-received-evidence/1", "run_handle": "run", "packet": "packet",
            "heads": {
                "source": {"commit": "1".repeat(40), "tree": "2".repeat(40)},
                "tested": {"commit": "1".repeat(40), "tree": "2".repeat(40)},
                "report": {"commit": "3".repeat(40), "tree": "2".repeat(40)},
            },
            "applicability": {"applies_to": "tested"},
            "omissions": [],
        }}),
        serde_json::json!({"event_type": "candidate-verified", "candidate_id": "candidate", "tree": "tree", "gate": "test", "command": "true", "result": "pass", "hostname": "host"}),
        serde_json::json!({"event_type": "candidate-selected", "candidate_id": "candidate", "destination": "change", "head": "head", "target_branch": "main", "target": "target", "tree": "tree", "reuse": "never", "contributors": ["producer"], "selector": "selector", "rationale": "reason"}),
        serde_json::json!({"event_type": "candidate-promoted", "selection": "selection", "candidate_id": "candidate", "destination": "change", "patchset_id": "patchset", "revision": "revision"}),
    ];
    let mut mismatches = Vec::new();
    for value in fixtures {
        let payload: Payload = serde_json::from_value(value.clone()).unwrap();
        let serialized = serde_json::to_value(&payload).unwrap();
        assert_eq!(serialized["event_type"], value["event_type"]);
        for path in ["typed", "raw-change", "raw-repository"] {
            let dir = tempfile::tempdir().unwrap();
            let config = StoreConfig {
                schema_version: 1,
                repository_id: "repo".into(),
                created_at: chrono::Utc::now(),
            };
            fs::write(
                dir.path().join("config.json"),
                serde_json::to_vec(&config).unwrap(),
            )
            .unwrap();
            let store = test_store(dir.path());
            let bytes = serde_json::to_vec(&value).unwrap();
            match path {
                "typed" => store.stamp_format_for(&payload).unwrap(),
                "raw-change" => {
                    store.append_raw_event("change", "event", &bytes).unwrap();
                }
                _ => {
                    store.append_raw_repository_event("event", &bytes).unwrap();
                }
            }
            let stored: StoreConfig =
                serde_json::from_slice(&fs::read(dir.path().join("config.json")).unwrap()).unwrap();
            if stored.schema_version != 7 {
                mismatches.push(format!(
                    "{} {path}: {}",
                    value["event_type"], stored.schema_version
                ));
            }
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("; "));
}

/// An older build skipping a relation would integrate one member alone,
/// and skipping a landing would read its members as open; every landing
/// payload therefore raises the store to a format such a build refuses.
#[test]
fn landing_payloads_stamp_seven_through_typed_and_both_raw_paths() {
    let fixtures = [
        serde_json::json!({"event_type": "lands-with-declared", "changes": ["a", "b"]}),
        serde_json::json!({"event_type": "lands-with-withdrawn", "changes": ["a", "b"], "reason": "r"}),
        serde_json::json!({"event_type": "landing-prepared", "attempt": "x", "target_branch": "main", "target_before": "o", "members": []}),
        serde_json::json!({"event_type": "landing-completed", "attempt": "x", "target_branch": "main", "target_before": "o", "target_after": "n", "tree": "t", "gate_evidence": {}, "members": []}),
        serde_json::json!({"event_type": "landing-abandoned", "attempt": "x", "reason": "r"}),
    ];
    for value in fixtures {
        let payload: Payload = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(
            serde_json::to_value(&payload).unwrap()["event_type"],
            value["event_type"]
        );
        for path in ["typed", "raw-change", "raw-repository"] {
            let dir = tempfile::tempdir().unwrap();
            let config = StoreConfig {
                schema_version: 6,
                repository_id: "repo".into(),
                created_at: chrono::Utc::now(),
            };
            fs::write(
                dir.path().join("config.json"),
                serde_json::to_vec(&config).unwrap(),
            )
            .unwrap();
            let store = test_store(dir.path());
            let bytes = serde_json::to_vec(&value).unwrap();
            match path {
                "typed" => store.stamp_format_for(&payload).unwrap(),
                "raw-change" => store.append_raw_event("change", "event", &bytes).unwrap(),
                _ => {
                    store.append_raw_repository_event("event", &bytes).unwrap();
                }
            }
            let stored: StoreConfig =
                serde_json::from_slice(&fs::read(dir.path().join("config.json")).unwrap()).unwrap();
            assert_eq!(stored.schema_version, 7, "{} {path}", value["event_type"]);
        }
    }
}

/// Claim: a checkpoint stamps format 7 typed and imported, so a build
/// that would skip it, and report no checkpoint recorded, refuses the
/// store. Rejects a checkpoint written under an older format.
#[test]
fn a_checkpoint_stamps_seven_typed_and_imported() {
    let value = serde_json::json!({"event_type": "checkpoint-recorded", "name": "n", "revision": "r", "tree": "t", "changes": [], "todos": []});
    let payload: Payload = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(
        serde_json::to_value(&payload).unwrap()["event_type"],
        value["event_type"]
    );
    for typed in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let config = StoreConfig {
            schema_version: 6,
            repository_id: "repo".into(),
            created_at: chrono::Utc::now(),
        };
        fs::write(
            dir.path().join("config.json"),
            serde_json::to_vec(&config).unwrap(),
        )
        .unwrap();
        let store = test_store(dir.path());
        if typed {
            store.stamp_format_for(&payload).unwrap();
        } else {
            store
                .append_raw_repository_event("event", &serde_json::to_vec(&value).unwrap())
                .unwrap();
        }
        let stored: StoreConfig =
            serde_json::from_slice(&fs::read(dir.path().join("config.json")).unwrap()).unwrap();
        assert_eq!(stored.schema_version, 7, "typed {typed}");
    }
}

/// A binding, a journal-subject dispatch, and retained cost facts stamp
/// format 7 on every append path; a dispatch against an older subject
/// stamps nothing.
#[test]
fn run_bindings_and_journal_subjects_stamp_seven_on_every_path() {
    let fixtures = [
        (
            serde_json::json!({"event_type": "run-bound", "dispatch_event_id": "dispatch", "executor_harness": "codex", "executor_session": "session", "handle": "handle"}),
            7,
        ),
        (
            serde_json::json!({"event_type": "run-dispatched", "route": "r", "worktree": "w", "journal": {"file": "20260101T000000Z-topic-todo.md", "digest": "sha256:00"}}),
            7,
        ),
        (
            serde_json::json!({"event_type": "cost-facts-retained", "executor_harness": "pi", "executor_session": "session", "facts": {
                "reader": "reader", "calculation": "calculation", "frontier": 10, "counters": {"input": 1}}}),
            7,
        ),
        (
            serde_json::json!({"event_type": "run-dispatched", "route": "r", "worktree": "w", "change": "c"}),
            1,
        ),
    ];
    let mut mismatches = Vec::new();
    for (value, expected) in fixtures {
        let payload: Payload = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(&payload).unwrap(), value);
        for path in ["typed", "raw-change", "raw-repository"] {
            let dir = tempfile::tempdir().unwrap();
            let config = StoreConfig {
                schema_version: 1,
                repository_id: "repo".into(),
                created_at: chrono::Utc::now(),
            };
            fs::write(
                dir.path().join("config.json"),
                serde_json::to_vec(&config).unwrap(),
            )
            .unwrap();
            let store = test_store(dir.path());
            let bytes = serde_json::to_vec(&value).unwrap();
            match path {
                "typed" => store.stamp_format_for(&payload).unwrap(),
                "raw-change" => {
                    store.append_raw_event("change", "event", &bytes).unwrap();
                }
                _ => {
                    store.append_raw_repository_event("event", &bytes).unwrap();
                }
            }
            let stored: StoreConfig =
                serde_json::from_slice(&fs::read(dir.path().join("config.json")).unwrap()).unwrap();
            if stored.schema_version != expected {
                mismatches.push(format!(
                    "{value} {path}: {} (expected {expected})",
                    stored.schema_version
                ));
            }
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("; "));
}

/// Claim: a verdict or audit carrying inline dispositions stamps format 7
/// on every append path, so a reader at format 6, which would ignore the
/// field and keep a reopened finding resolved, refuses the store. The
/// same events without dispositions stamp nothing.
#[test]
fn inline_dispositions_stamp_seven_on_every_path() {
    let still_open =
        serde_json::json!([{"finding_id": "f-1", "status": "still-open", "supersedes": ["d-1"]}]);
    let receipt =
        serde_json::json!({"key": "rk-1", "item_digest": "sha256:aa", "receipt_digest": "bb"});
    let fixtures = [
        (
            serde_json::json!({"event_type": "verdict-recorded", "patchset_id": "ps", "verdict": "changes-requested", "causes": ["executor"], "dispositions": still_open, "receipt": receipt}),
            7,
        ),
        (
            serde_json::json!({"event_type": "audit-verdict-recorded", "revision": "r", "verdict": "approved", "dispositions": still_open}),
            7,
        ),
        (
            serde_json::json!({"event_type": "verdict-recorded", "patchset_id": "ps", "verdict": "approved", "receipt": receipt}),
            1,
        ),
        (
            serde_json::json!({"event_type": "audit-verdict-recorded", "revision": "r", "verdict": "approved"}),
            1,
        ),
    ];
    let mut mismatches = Vec::new();
    for (value, expected) in fixtures {
        let payload: Payload = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(&payload).unwrap(), value);
        for path in ["typed", "raw-change", "raw-repository"] {
            let dir = tempfile::tempdir().unwrap();
            let config = StoreConfig {
                schema_version: 1,
                repository_id: "repo".into(),
                created_at: chrono::Utc::now(),
            };
            fs::write(
                dir.path().join("config.json"),
                serde_json::to_vec(&config).unwrap(),
            )
            .unwrap();
            let store = test_store(dir.path());
            let bytes = serde_json::to_vec(&value).unwrap();
            match path {
                "typed" => store.stamp_format_for(&payload).unwrap(),
                "raw-change" => {
                    store.append_raw_event("change", "event", &bytes).unwrap();
                }
                _ => {
                    store.append_raw_repository_event("event", &bytes).unwrap();
                }
            }
            let stored: StoreConfig =
                serde_json::from_slice(&fs::read(dir.path().join("config.json")).unwrap()).unwrap();
            if stored.schema_version != expected {
                mismatches.push(format!(
                    "{value} {path}: {} (expected {expected})",
                    stored.schema_version
                ));
            }
            if expected > 6 {
                let refused = ensure_readable_format_at(stored.schema_version, 6);
                if refused.is_ok() {
                    mismatches.push(format!("{value} {path}: a format-6 reader opens it"));
                }
            }
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("; "));
}

/// Claim: a debt or audit carrying an extent stamps format 7 on every
/// append path, so a reader at format 6, which would ignore the extent
/// and read the obligation as discharged by a read that does not cover
/// it, refuses the store. The same events without an extent stamp
/// nothing.
#[test]
fn extents_stamp_seven_on_every_path() {
    let extent = serde_json::json!({"domain": "diff", "base": "b0", "revision": "r1"});
    let fixtures = [
        (
            serde_json::json!({"event_type": "debt-declared", "reason": "owed", "missing": "independent-review", "coverage": [], "extent": extent}),
            7,
        ),
        (
            serde_json::json!({"event_type": "audit-verdict-recorded", "revision": "r", "verdict": "approved", "extent": extent}),
            7,
        ),
        (
            serde_json::json!({"event_type": "debt-declared", "reason": "owed", "missing": "independent-review", "coverage": []}),
            1,
        ),
    ];
    let mut mismatches = Vec::new();
    for (value, expected) in fixtures {
        let payload: Payload = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(&payload).unwrap(), value);
        for path in ["typed", "raw-change", "raw-repository"] {
            let dir = tempfile::tempdir().unwrap();
            let config = StoreConfig {
                schema_version: 1,
                repository_id: "repo".into(),
                created_at: chrono::Utc::now(),
            };
            fs::write(
                dir.path().join("config.json"),
                serde_json::to_vec(&config).unwrap(),
            )
            .unwrap();
            let store = test_store(dir.path());
            let bytes = serde_json::to_vec(&value).unwrap();
            match path {
                "typed" => store.stamp_format_for(&payload).unwrap(),
                "raw-change" => {
                    store.append_raw_event("change", "event", &bytes).unwrap();
                }
                _ => {
                    store.append_raw_repository_event("event", &bytes).unwrap();
                }
            }
            let stored: StoreConfig =
                serde_json::from_slice(&fs::read(dir.path().join("config.json")).unwrap()).unwrap();
            if stored.schema_version != expected {
                mismatches.push(format!(
                    "{value} {path}: {} (expected {expected})",
                    stored.schema_version
                ));
            }
            if expected > 6 {
                let refused = ensure_readable_format_at(stored.schema_version, 6);
                if refused.is_ok() {
                    mismatches.push(format!("{value} {path}: a format-6 reader opens it"));
                }
            }
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("; "));
}

/// Claim: stamping the store format waits on the one store-wide format
/// lock, and a lower stamp never replaces a higher one. Rejects stamps
/// racing each other and a downgrade that lets an older reader open the
/// store.
#[test]
fn format_stamp_waits_on_one_store_wide_lock_and_never_downgrades() {
    let dir = tempfile::tempdir().unwrap();
    let config = StoreConfig {
        schema_version: 1,
        repository_id: "repo".into(),
        created_at: chrono::Utc::now(),
    };
    fs::write(
        dir.path().join("config.json"),
        serde_json::to_vec_pretty(&config).unwrap(),
    )
    .unwrap();
    let held = test_store(dir.path()).lock_format().unwrap();
    let root = dir.path().to_path_buf();
    let (observed, writer) =
        observe_lock_wait(move || test_store(&root).stamp_format(Some(3)).unwrap());

    assert_held_at_lock(&observed);
    drop(held);
    await_done(&observed);
    writer.join().unwrap();
    test_store(dir.path()).stamp_format(Some(2)).unwrap();

    let stored: StoreConfig =
        serde_json::from_slice(&fs::read(dir.path().join("config.json")).unwrap()).unwrap();
    assert_eq!(stored.schema_version, 3);
}

/// Claim: a publication that reports it published nothing leaves the
/// store format as it was, and one that published, or cannot say, keeps
/// the raised format. Rejects an import refused at its last step that
/// locks older binaries out of a store it did not change, and a rollback
/// beneath a published record.
#[test]
fn an_unpublished_record_returns_the_format_it_raised() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let config = StoreConfig {
        schema_version: 1,
        repository_id: "repo".into(),
        created_at: chrono::Utc::now(),
    };
    let before = serde_json::to_vec_pretty(&config).unwrap();
    fs::write(&path, &before).unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let private = fs::metadata(&path).unwrap().permissions();
    let store = test_store(dir.path());
    let format = || {
        serde_json::from_slice::<StoreConfig>(&fs::read(&path).unwrap())
            .unwrap()
            .schema_version
    };
    let failure = |published| {
        anyhow::Error::from(crate::model::OperationFailure {
            published,
            message: "no space left on device".into(),
        })
    };
    let refused = store.publish_at_format_locked(7, || {
        assert_eq!(format(), 7, "the format rises before the record appears");
        Err(failure(false))
    });
    assert!(refused.is_err());
    assert_eq!(fs::read(&path).unwrap(), before);
    assert_eq!(fs::metadata(&path).unwrap().permissions(), private);

    assert!(store
        .publish_at_format_locked(7, || Err(failure(true)))
        .is_err());
    assert_eq!(format(), 7);
    assert!(store
        .publish_at_format_locked(9, || Err(anyhow::anyhow!("unclear")))
        .is_err());
    assert_eq!(format(), 9);
    store.publish_at_format_locked(11, || Ok(())).unwrap();
    assert_eq!(format(), 11);
    let left: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .filter(|name| name.to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

fn open_change(store: &Store, change: &str) {
    let opening: Event = serde_json::from_value(serde_json::json!({
        "schema_version": crate::model::SCHEMA_VERSION, "event_id": ids::new_event_id().unwrap(), "repository_id":"repo", "change_id": change, "actor":"writer", "created_at":"2026-10-04T00:00:00Z",
        "event_type":"change-opened", "slug": change, "title":"Change", "profile":"local", "target_branch":"master", "branch": format!("arc/{change}"), "base":"base"
    })).unwrap();
    store.append_event(&opening).unwrap();
}

/// Direct and cached readers bind permission to the batches they read.
/// Even a locally named origin needs a receipt for an imported map.
#[test]
fn rewrite_resolution_uses_the_readers_import_snapshot() {
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let store = test_store(dir.path());
    let event = json!({
        "schema_version": crate::model::SCHEMA_VERSION, "event_id": "map",
        "repository_id": store.repository_id, "change_id": Store::REPOSITORY_SCOPE,
        "actor": "writer", "created_at": "2026-10-04T00:00:00Z",
        "event_type": "history-rewritten", "reason": "sign",
        "mapping": {"aaaaaaaaaa": "bbbbbbbbbb"}, "signature_only": ["aaaaaaaaaa"]
    });
    let mut batch = json!({
        "schema": "arc-import-batch/1", "change_id": "one",
        "events": [], "repository_events": [event],
    });
    let imports = dir.path().join("imports");
    fs::create_dir_all(&imports).unwrap();
    let path = imports.join("batch.json");
    fs::write(&path, batch.to_string()).unwrap();
    let before = store.read().unwrap();
    assert_eq!(
        store.rewrites().unwrap().current("aaaaaaaaaa").unwrap(),
        "aaaaaaaaaa"
    );
    batch["authorization"] = json!({
        "principal": "channel", "authentication": "transport-asserted",
        "received_sha256": "0".repeat(64), "source_replica_id": "peer",
        "policy_sha256": "0".repeat(64), "events": [{
            "event_id": "map", "scope": "repository", "origin_replica_id": store.repository_id,
            "event_sha256": crate::import_authorization::canonical_event_digest(&event).unwrap(),
            "authorized_roles": ["rewrite"]
        }]
    });
    fs::write(&path, batch.to_string()).unwrap();
    let prior = before.rewrites().unwrap();
    assert_eq!(prior.current("aaaaaaaaaa").unwrap(), "aaaaaaaaaa");
    assert!(!prior.rewrites_to("aaaaaaaaaa", "bbbbbbbbbb").unwrap());
    assert_eq!(
        prior.approved_successor("aaaaaaaaaa").unwrap(),
        "aaaaaaaaaa"
    );
    let after = store.read().unwrap();
    for map in [after.rewrites().unwrap(), &store.rewrites().unwrap()] {
        assert_eq!(map.current("aaaaaaaaaa").unwrap(), "bbbbbbbbbb");
        assert!(map.rewrites_to("aaaaaaaaaa", "bbbbbbbbbb").unwrap());
        assert_eq!(map.signature_successor("aaaaaaaaaa").unwrap(), "bbbbbbbbbb");
    }
}

#[test]
fn an_aggregate_read_derives_the_privilege_scope_once() {
    let dir = tempfile::tempdir().unwrap();
    let store = test_store(dir.path());
    let changes = ["one", "two", "three", "four", "five"];
    for change in changes {
        open_change(&store, change);
    }
    let derivations = crate::import_authorization::scope_derivations;
    let before = derivations();
    assert_eq!(store.readable_states().unwrap().len(), changes.len());
    assert_eq!(derivations() - before, 1);

    let before = derivations();
    let read = store.read().unwrap();
    for change in changes {
        read.state(change).unwrap();
    }
    assert_eq!(
        derivations() - before,
        1,
        "reading changes through one read derives the scope once"
    );
    let before = derivations();
    store.state("one").unwrap();
    assert_eq!(
        derivations() - before,
        1,
        "reading one change derives its scope once"
    );
}

#[test]
fn a_read_that_finds_no_change_derives_no_scope() {
    let dir = tempfile::tempdir().unwrap();
    let store = test_store(dir.path());
    let before = crate::import_authorization::scope_derivations();
    assert!(store.readable_states().unwrap().is_empty());
    assert_eq!(crate::import_authorization::scope_derivations(), before);
}

/// Claim: one read reuses the repository events it loaded, while a fresh
/// read reports damage written since. Rejects a fresh read served from an
/// earlier load that hides the damage.
#[test]
fn one_read_reuses_repository_events_and_a_fresh_read_reports_damage() {
    let dir = tempfile::tempdir().unwrap();
    let store = test_store(dir.path());
    open_change(&store, "one");
    open_change(&store, "two");
    let read = store.read().unwrap();
    read.state("one").unwrap();

    fs::create_dir_all(store.repository_events_dir()).unwrap();
    fs::write(store.repository_events_dir().join("broken.json"), b"{").unwrap();
    read.state("two").unwrap();
    assert!(store.read().unwrap().state("two").is_err());
    assert!(store.readable_states().is_err());
}

/// Claim: a read after a write derives its authorization scope afresh.
/// Rejects a scope kept across a write that changed what it is derived
/// from.
#[test]
fn a_scope_is_derived_after_a_write_not_kept_across_it() {
    let dir = tempfile::tempdir().unwrap();
    let store = test_store(dir.path());
    open_change(&store, "one");
    assert_eq!(store.readable_states().unwrap().len(), 1);
    open_change(&store, "two");
    let before = crate::import_authorization::scope_derivations();
    assert_eq!(store.readable_states().unwrap().len(), 2);
    assert_eq!(
        crate::import_authorization::scope_derivations() - before,
        1,
        "a read after a write derives afresh"
    );
}

/// Claim: appending an event ordered before its change's opening refuses
/// and writes nothing. Rejects history placed before the change existed.
#[test]
fn append_refuses_an_event_before_the_change_opening_without_writes() {
    let dir = tempfile::tempdir().unwrap();
    let store = test_store(dir.path());
    let opening: Event = serde_json::from_value(serde_json::json!({
        "schema_version": crate::model::SCHEMA_VERSION, "event_id":"01ARZ3NDEKTSV4RRFFQ69G5FAV", "repository_id":"repo", "change_id":"change", "actor":"writer", "created_at":"2026-10-04T00:00:00Z",
        "event_type":"change-opened", "slug":"change", "title":"Change", "profile":"local", "target_branch":"master", "branch":"arc/change", "base":"base"
    })).unwrap();
    store.append_event(&opening).unwrap();
    let mut earlier = opening.clone();
    earlier.event_id = "01ARZ3NDEKTSV4RRFFQ69G5FA0".into();
    earlier.payload = Payload::HoldSet {
        reason: "hold".into(),
    };
    let before = fs::read(dir.path().join("config.json")).unwrap_or_default();
    let error = store.append_event(&earlier).unwrap_err();
    assert!(format!("{error:#}").contains("opening"));
    assert_eq!(store.raw_events("change").unwrap().len(), 1);
    assert_eq!(
        fs::read(dir.path().join("config.json")).unwrap_or_default(),
        before
    );
}

#[test]
fn closed_change_cache_matches_uncached_replay_and_invalidates_on_post_integration_events() {
    let dir = tempfile::tempdir().unwrap();
    let store = test_store(dir.path());
    let open_id = "open-change-aaaaaa";
    let closed_id = "closed-change-bbbbbb";
    let next_ulid = std::cell::Cell::new(ulid::Ulid::from_parts(1_700_000_000_000, 1));
    let next_id = || {
        let id = next_ulid.get();
        next_ulid.set(ids::after_floor(id, id).unwrap());
        id.to_string()
    };
    let append_change = |change_id: &str, mut body: serde_json::Value| {
        let id = next_id();
        body["schema_version"] = serde_json::json!(1);
        body["event_id"] = serde_json::json!(id);
        body["repository_id"] = serde_json::json!(store.repository_id);
        body["change_id"] = serde_json::json!(change_id);
        body["actor"] = serde_json::json!("tester");
        body["harness"] = serde_json::json!("codex");
        body["session"] = serde_json::json!("sess-1");
        body["created_at"] = serde_json::json!(chrono::Utc::now());
        let event: Event = serde_json::from_value(body).unwrap();
        store.append_event(&event).unwrap();
        id
    };

    append_change(
        open_id,
        serde_json::json!({
            "event_type": "change-opened",
            "slug": "open-change",
            "title": "Open",
            "profile": "default",
            "target_branch": "master",
            "branch": "arc/open-change",
            "base": "1111111111111111111111111111111111111111"
        }),
    );

    let open_ev = append_change(
        closed_id,
        serde_json::json!({
            "event_type": "change-opened",
            "slug": "closed-change",
            "title": "Closed",
            "profile": "default",
            "target_branch": "master",
            "branch": "arc/closed-change",
            "base": "1111111111111111111111111111111111111111"
        }),
    );
    append_change(
        closed_id,
        serde_json::json!({
            "event_type": "brief-recorded",
            "title": "Closed brief",
            "body": "Body text",
            "caused_by": [],
            "acceptance_probes": []
        }),
    );
    append_change(
        closed_id,
        serde_json::json!({
            "event_type": "patchset-added",
            "patchset_id": "ps1",
            "base": "1111111111111111111111111111111111111111",
            "head": "2222222222222222222222222222222222222222"
        }),
    );
    append_change(
        closed_id,
        serde_json::json!({
            "event_type": "verification-recorded",
            "gate": "unit",
            "command": "cargo test",
            "revision": "2222222222222222222222222222222222222222",
            "result": "pass",
            "attested": false,
            "timed_out": false,
            "hostname": "host",
            "exit_code": 0,
            "tested_tree": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "worktree_dirty": false
        }),
    );
    append_change(
        closed_id,
        serde_json::json!({
            "event_type": "context-kept",
            "kind": "constraint",
            "body": "remember this choice"
        }),
    );
    append_change(
        closed_id,
        serde_json::json!({
            "event_type": "finding-added",
            "finding_id": "f1",
            "blocking": false,
            "severity": "minor",
            "summary": "minor note"
        }),
    );
    let debt_id = append_change(
        closed_id,
        serde_json::json!({
            "event_type": "debt-declared",
            "reason": "defer independent audit",
            "patchset_id": "ps1",
            "missing": "nothing-read",
            "coverage": []
        }),
    );
    append_change(
        closed_id,
        serde_json::json!({
            "event_type": "change-integrated",
            "integrated_commit": "3333333333333333333333333333333333333333",
            "source_patchset_id": "ps1",
            "source_head": "2222222222222222222222222222222222222222",
            "target_branch": "master",
            "target_before": "1111111111111111111111111111111111111111"
        }),
    );

    let cache_dir = dir.path().join("cache/closed-states");
    let closed_cache_file = cache_dir.join(format!("{closed_id}.json"));
    let open_cache_file = cache_dir.join(format!("{open_id}.json"));

    // First read populates cache for closed change only.
    let (first_states, warnings) = store.read_states().unwrap();
    assert!(warnings.is_empty());
    assert!(
        closed_cache_file.is_file(),
        "closed change should be cached"
    );
    assert!(
        !open_cache_file.exists(),
        "open change must never be cached"
    );

    // Second read serves the closed change from the on-disk cache.
    let cached = store.state(closed_id).unwrap();
    let uncached = &first_states[closed_id];
    assert_eq!(
        serde_json::to_value(&cached).unwrap(),
        serde_json::to_value(uncached).unwrap()
    );
    // Verify internal #[serde(skip)] fields round-trip identically.
    assert_eq!(
        cached.review_round_origin,
        (open_ev, store.repository_id.clone())
    );
    assert_eq!(
        cached.patchsets[0].approved_head,
        uncached.patchsets[0].approved_head
    );
    assert_eq!(cached.briefs[0].origin, uncached.briefs[0].origin);
    assert_eq!(
        cached.verifications[0].recorded_revision,
        uncached.verifications[0].recorded_revision
    );
    assert_eq!(
        cached.verifications[0].approved_revision,
        uncached.verifications[0].approved_revision
    );
    assert_eq!(cached.direct_executions, uncached.direct_executions);
    assert_eq!(
        cached.closure.as_ref().unwrap().created_at,
        uncached.closure.as_ref().unwrap().created_at
    );
    assert_eq!(cached.debt, uncached.debt);

    // Post-integration debt-importance-declared invalidates immediately.
    append_change(
        closed_id,
        serde_json::json!({
            "event_type": "debt-importance-declared",
            "rank": "critical",
            "debt_event_id": debt_id,
            "note": "security boundary"
        }),
    );
    let after_imp = store.state(closed_id).unwrap();
    assert_eq!(
        after_imp.debt.as_ref().unwrap().importance.rank,
        crate::model::DebtImportance::Critical
    );

    // Post-integration changelog invalidates immediately.
    append_change(
        closed_id,
        serde_json::json!({
            "event_type": "changelog-recorded",
            "category": "Performance",
            "body": "Cache closed change states"
        }),
    );
    let after_cl = store.state(closed_id).unwrap();
    assert_eq!(
        after_cl.changelog.as_ref().unwrap().body,
        "Cache closed change states"
    );

    // Post-integration audit verdict invalidates immediately.
    append_change(
        closed_id,
        serde_json::json!({
            "event_type": "audit-verdict-recorded",
            "revision": "3333333333333333333333333333333333333333",
            "verdict": "approved",
            "body": "looks good",
            "actor": "reviewer"
        }),
    );
    let after_audit = store.state(closed_id).unwrap();
    assert_eq!(after_audit.audit_verdicts.len(), 1);

    // Repository history rewrite invalidates immediately.
    let rw_id = next_id();
    let rewrite_event: Event = serde_json::from_value(serde_json::json!({
        "schema_version": 1,
        "event_id": rw_id,
        "repository_id": store.repository_id,
        "change_id": "",
        "actor": "tester",
        "created_at": chrono::Utc::now(),
        "event_type": "history-rewritten",
        "reason": "sign commits",
        "mapping": {
            "3333333333333333333333333333333333333333": "4444444444444444444444444444444444444444"
        },
        "signature_only": ["3333333333333333333333333333333333333333"]
    }))
    .unwrap();
    let rw_bytes = serde_json::to_vec(&rewrite_event).unwrap();
    store
        .append_raw_repository_event(&rw_id, &rw_bytes)
        .unwrap();
    let after_rw = store.state(closed_id).unwrap();
    assert_eq!(
        after_rw
            .closure
            .as_ref()
            .unwrap()
            .integrated_commit
            .as_deref(),
        Some("4444444444444444444444444444444444444444")
    );

    // Same-tick in-place edit of an event file with identical byte length
    // invalidates via the racy-timestamp SHA-256 fallback.
    let mut open_files: Vec<_> = fs::read_dir(store.events_dir(closed_id))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    open_files.sort();
    let first_event_path = open_files.remove(0);
    let original_bytes = fs::read(&first_event_path).unwrap();
    let mutated = String::from_utf8(original_bytes)
        .unwrap()
        .replace("\"Closed\"", "\"Edited\"");
    fs::write(&first_event_path, mutated.as_bytes()).unwrap();
    let after_edit = store.state(closed_id).unwrap();
    assert_eq!(after_edit.title, "Edited");

    // Post-integration forge event invalidates and drops stale cache file.
    append_change(
        closed_id,
        serde_json::json!({
            "event_type": "forge-link",
            "pr_number": 42,
            "url": "https://github.com/owner/repo/pull/42",
            "base_repo": "owner/repo",
            "base_ref": "master",
            "head_repo": "owner/repo",
            "head_ref": "arc/closed-change",
            "head_sha": "4444444444444444444444444444444444444444"
        }),
    );
    let after_forge = store.state(closed_id).unwrap();
    assert_eq!(after_forge.forge.links.len(), 1);
    assert!(
        !closed_cache_file.exists(),
        "stale cache entry should be removed when change gains uncached forge state"
    );
}

#[test]
fn closed_change_cache_falls_back_cleanly_on_corrupt_unwritable_and_symlinked_cache() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let store = test_store(dir.path());
    let closed_id = "fallback-change-cccccc";
    let mut next_ulid = ulid::Ulid::from_parts(1_700_000_000_000, 1);
    let mut append = |mut body: serde_json::Value| {
        let id = next_ulid;
        next_ulid = ids::after_floor(next_ulid, next_ulid).unwrap();
        body["schema_version"] = serde_json::json!(1);
        body["event_id"] = serde_json::json!(id.to_string());
        body["repository_id"] = serde_json::json!(store.repository_id);
        body["change_id"] = serde_json::json!(closed_id);
        body["actor"] = serde_json::json!("tester");
        body["created_at"] = serde_json::json!(chrono::Utc::now());
        let event: Event = serde_json::from_value(body).unwrap();
        store.append_event(&event).unwrap();
    };
    append(serde_json::json!({
        "event_type": "change-opened",
        "slug": "fallback-change",
        "title": "Fallback",
        "profile": "default",
        "target_branch": "master",
        "branch": "arc/fallback-change",
        "base": "1111111111111111111111111111111111111111"
    }));
    append(serde_json::json!({
        "event_type": "change-closed",
        "outcome": "abandoned"
    }));

    let expected = serde_json::to_value(store.state(closed_id).unwrap()).unwrap();
    let cache_dir = dir.path().join("cache/closed-states");
    let cache_file = cache_dir.join(format!("{closed_id}.json"));
    assert!(cache_file.is_file());

    // 1. Corrupt cache JSON falls back silently and self-heals.
    fs::write(&cache_file, b"{corrupt json").unwrap();
    assert_eq!(
        serde_json::to_value(store.state(closed_id).unwrap()).unwrap(),
        expected
    );
    assert!(serde_json::from_slice::<serde_json::Value>(&fs::read(&cache_file).unwrap()).is_ok());

    // 2. Wrong cache version falls back silently and self-heals.
    let mut wrong: serde_json::Value =
        serde_json::from_slice(&fs::read(&cache_file).unwrap()).unwrap();
    wrong["version"] = serde_json::json!(999);
    fs::write(&cache_file, serde_json::to_vec(&wrong).unwrap()).unwrap();
    assert_eq!(
        serde_json::to_value(store.state(closed_id).unwrap()).unwrap(),
        expected
    );

    // 3. Symlinked cache file is never followed and never overwrites target.
    let decoy = dir.path().join("decoy.txt");
    fs::write(&decoy, b"untouched").unwrap();
    fs::remove_file(&cache_file).unwrap();
    std::os::unix::fs::symlink(&decoy, &cache_file).unwrap();
    assert_eq!(
        serde_json::to_value(store.state(closed_id).unwrap()).unwrap(),
        expected
    );
    assert_eq!(fs::read(&decoy).unwrap(), b"untouched");

    // 4. Read-only cache directory (simulating Landlock confinement) falls back silently.
    fs::remove_file(&cache_file).unwrap();
    fs::set_permissions(&cache_dir, fs::Permissions::from_mode(0o500)).unwrap();
    let ro_result = store.state(closed_id);
    fs::set_permissions(&cache_dir, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(serde_json::to_value(ro_result.unwrap()).unwrap(), expected);
    assert!(
        !cache_file.exists(),
        "read-only cache dir should skip write without failing"
    );
}

/// Claim: orientation summary and repo-inputs caches return identical
/// orientation states, invalidate on new events, reject symlinked cache
/// files without touching their targets, degrade cleanly on corruption or
/// read-only directories, stay disk-read-only under `read_orientation_states_readonly`,
/// and compact session writers losslessly.
#[test]
fn orientation_summary_and_repo_inputs_caches_validate_invalidate_and_reject_symlinks() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("config.json"),
        serde_json::to_vec(&StoreConfig {
            schema_version: 1,
            repository_id: "repo".into(),
            created_at: chrono::Utc::now(),
        })
        .unwrap(),
    )
    .unwrap();
    let store = Store::open_at(dir.path()).unwrap().unwrap();
    let change_id = "closed-orient-a1b2c3";
    let events_dir = store.root.join("changes").join(change_id).join("events");
    fs::create_dir_all(&events_dir).unwrap();
    let mut seq = 1u64;
    let mut write_ev = |body: serde_json::Value| {
        let id = ulid::Ulid::from_parts(1_700_000_000_000 + seq * 1000, seq as u128);
        seq += 1;
        let mut obj = body.as_object().unwrap().clone();
        obj.insert("schema_version".into(), serde_json::json!(1));
        obj.insert("event_id".into(), serde_json::json!(id.to_string()));
        obj.insert("repository_id".into(), serde_json::json!("repo"));
        obj.insert("change_id".into(), serde_json::json!(change_id));
        obj.insert("actor".into(), serde_json::json!("tester"));
        obj.insert(
            "created_at".into(),
            serde_json::json!(chrono::Utc::now().to_rfc3339()),
        );
        fs::write(
            events_dir.join(format!("{id}.json")),
            serde_json::to_vec(&obj).unwrap(),
        )
        .unwrap();
    };
    write_ev(serde_json::json!({
        "event_type": "change-opened",
        "slug": "closed-orient",
        "title": "Closed Orient",
        "profile": "local",
        "target_branch": "master",
        "branch": "arc/closed-orient",
        "base": "a".repeat(40),
        "blocked_by": [],
        "tags": []
    }));
    write_ev(serde_json::json!({
        "event_type": "change-closed",
        "outcome": "abandoned"
    }));

    // Cold read-only orientation read creates no cache files on disk.
    let cache_dir = store.root.join("cache");
    let (cold_ro, skipped) = store.read_orientation_states_readonly().unwrap();
    assert!(skipped.is_empty());
    assert_eq!(cold_ro.len(), 1);
    assert!(cold_ro[change_id].is_closed());
    assert!(
        !cache_dir.exists(),
        "read_orientation_states_readonly must not create cache files"
    );

    let (cold, skipped) = store.read_orientation_states().unwrap();
    assert!(skipped.is_empty());
    assert_eq!(cold.len(), 1);
    assert!(cold[change_id].is_closed());
    let summary_path = cache_dir.join("closed-summary-v1.json");
    let repo_inputs_path = cache_dir.join("repo-inputs-v1.json");
    assert!(summary_path.is_file());
    assert!(repo_inputs_path.is_file());

    // Warm hit returns equivalent orientation state.
    let (warm, skipped) = store.read_orientation_states().unwrap();
    assert!(skipped.is_empty());
    assert_eq!(warm[change_id].title, cold[change_id].title);
    assert_eq!(warm[change_id].branch, cold[change_id].branch);
    assert_eq!(warm[change_id].is_closed(), cold[change_id].is_closed());

    // Appending a new event invalidates the summary cache immediately.
    write_ev(serde_json::json!({
        "event_type": "hold-set",
        "reason": "after-close"
    }));
    let (updated, skipped) = store.read_orientation_states().unwrap();
    assert!(skipped.is_empty());
    assert_eq!(updated[change_id].holds.len(), 1);

    // Symlinked cache files are ignored and their targets are never overwritten.
    let decoy_summary = dir.path().join("decoy-summary");
    let decoy_repo = dir.path().join("decoy-repo");
    fs::write(&decoy_summary, b"keep-summary").unwrap();
    fs::write(&decoy_repo, b"keep-repo").unwrap();
    fs::remove_file(&summary_path).unwrap();
    fs::remove_file(&repo_inputs_path).unwrap();
    symlink(&decoy_summary, &summary_path).unwrap();
    symlink(&decoy_repo, &repo_inputs_path).unwrap();

    let (after_symlink, skipped) = store.read_orientation_states().unwrap();
    assert!(skipped.is_empty());
    assert_eq!(after_symlink[change_id].holds.len(), 1);
    assert_eq!(fs::read(&decoy_summary).unwrap(), b"keep-summary");
    assert_eq!(fs::read(&decoy_repo).unwrap(), b"keep-repo");

    // Corrupt + read-only cache dir degrades cleanly.
    fs::remove_file(&summary_path).unwrap();
    fs::remove_file(&repo_inputs_path).unwrap();
    fs::write(&summary_path, b"corrupt").unwrap();
    fs::write(&repo_inputs_path, b"corrupt").unwrap();
    fs::set_permissions(&cache_dir, fs::Permissions::from_mode(0o500)).unwrap();
    let (ro, skipped) = store.read_orientation_states().unwrap();
    fs::set_permissions(&cache_dir, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(skipped.is_empty());
    assert_eq!(ro[change_id].holds.len(), 1);

    // compact_writers preserves newest timestamp, latest known model, and
    // distinct earlier recorded models.
    let t1 = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:01Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    let t2 = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:02Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    let t3 = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:03Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    let writers = vec![
        SessionWriter {
            harness: "claude".into(),
            session: "s1".into(),
            created_at: t1,
            model: Some("claude-opus-4-6#high".into()),
        },
        SessionWriter {
            harness: "claude".into(),
            session: "s1".into(),
            created_at: t2,
            model: Some("claude-sonnet-4-6#medium".into()),
        },
        SessionWriter {
            harness: "claude".into(),
            session: "s1".into(),
            created_at: t3,
            model: None,
        },
    ];
    let compacted = closed_cache::compact_writers(&writers);
    assert_eq!(compacted.len(), 3);
    assert!(compacted
        .iter()
        .any(|w| w.created_at == t1 && w.model.as_deref() == Some("claude-opus-4-6#high")));
    assert!(compacted
        .iter()
        .any(|w| w.created_at == t2 && w.model.as_deref() == Some("claude-sonnet-4-6#medium")));
    assert!(compacted
        .iter()
        .any(|w| w.created_at == t3 && w.model.is_none()));
}
