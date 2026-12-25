use super::{
    apply_events_delta, apply_events_delta_to_path, archive_dir, body_digest, events_digest,
    exchange_pending_path, forget_projection, lock_journal_events, parse_artifact_name,
    prepare_events_delta, publish_body_and_events_locked, publish_exchange_file, read_events,
    recover_journal_writes, writable_event_log, EventsDelta, ExchangeTransaction, JournalEvent,
    SpooledEntry, JOURNAL_SCHEMA, OUTBOX_DIR, PROJECTED, STRICT_PROJECTED,
};
use std::io::{Error, ErrorKind, Write as _};
use std::path::Path;
use std::sync::Arc;

fn sample_event(kind: &str, file: &str) -> JournalEvent {
    let mut value = serde_json::json!({
        "schema": JOURNAL_SCHEMA,
        "topic": "durability",
        "event": kind,
        "ts": "2026-01-01T00:00:00Z",
        "file": file,
    });
    match kind {
        "consumed" => {
            value["outcome"] = serde_json::json!("done");
        }
        "source-attach" => {
            value["source"] = serde_json::json!({
                "intake": "tracker",
                "item": "issue-1",
            });
        }
        "correction" => {
            value["target"] = serde_json::json!("artifact");
            value["field"] = serde_json::json!("title");
            value["value"] = serde_json::json!("Updated title");
        }
        "retraction" => {
            value["target"] = serde_json::json!("pos-01abc");
            value["note"] = serde_json::json!("Withdrawn");
        }
        "transition" => {
            value["supersedes"] = serde_json::json!("20260101T000000Z-old-todo.md");
        }
        _ => {}
    }
    serde_json::from_value(value).unwrap()
}

#[test]
fn events_delta_rolls_back_partial_write_and_recovers_torn_utf8_tail() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let log_path = dir.join("events.jsonl");

    let first = sample_event("note", "20260101T000000Z-durability-todo.md");
    let basis_line = format!("{}\n", serde_json::to_string(&first).unwrap());
    std::fs::write(&log_path, &basis_line).unwrap();

    let mut second = sample_event("log", "20260101T000000Z-durability-todo.md");
    second.file = None;
    second.message = Some("prepared \u{1F30D} delta".to_string());
    let delta = prepare_events_delta(dir, &[second]).unwrap();
    assert_eq!(delta.basis_len, basis_line.len() as u64);
    assert_eq!(delta.basis_sha256, events_digest(basis_line.as_bytes()));

    // A simulated mid-write failure writes a partial prefix then errors;
    // rollback truncates events.jsonl back to basis_len byte-identically.
    let err = apply_events_delta_to_path(&log_path, &delta, |file, remaining| {
        let cut = remaining.len() / 2;
        file.write_all(&remaining[..cut])?;
        Err(Error::new(ErrorKind::WriteZero, "simulated short write"))
    })
    .unwrap_err();
    assert!(err.to_string().contains("cannot append to"), "{err:#}");
    assert_eq!(std::fs::read(&log_path).unwrap(), basis_line.as_bytes());

    // A torn crash tail split inside a multi-byte UTF-8 sequence recovers
    // cleanly without duplicating bytes or failing UTF-8 validation.
    let earth_pos = delta.appended.find('\u{1F30D}').unwrap();
    let mut torn = basis_line.as_bytes().to_vec();
    torn.extend_from_slice(&delta.appended.as_bytes()[..earth_pos + 1]);
    std::fs::write(&log_path, &torn).unwrap();
    apply_events_delta(dir, &delta).unwrap();

    let expected = format!("{basis_line}{}", delta.appended);
    assert_eq!(std::fs::read_to_string(&log_path).unwrap(), expected);

    // Re-applying the already-committed delta is idempotent.
    apply_events_delta(dir, &delta).unwrap();
    assert_eq!(std::fs::read_to_string(&log_path).unwrap(), expected);

    // An unexpected external edit to the basis is refused without writing.
    let tampered = EventsDelta {
        basis_len: delta.basis_len,
        basis_sha256: events_digest(b"different\n"),
        appended: delta.appended,
    };
    assert!(apply_events_delta(dir, &tampered).is_err());
    assert_eq!(std::fs::read_to_string(&log_path).unwrap(), expected);
}

#[test]
fn artifact_name_and_event_known_reject_traversal_and_separator_tokens() {
    let valid = "20260101T000000Z-durability-todo.md";
    assert!(parse_artifact_name(valid).is_some());

    let unsafe_names = [
        "../20260101T000000Z-durability-todo.md",
        "sub/20260101T000000Z-durability-todo.md",
        "sub\\20260101T000000Z-durability-todo.md",
        "20260101T000000Z-a..b-todo.md",
        "other::20260101T000000Z-durability-todo.md",
        ".20260101T000000Z-durability-todo.md",
        "20260101T000000Z-durability\0-todo.md",
    ];
    for bad in unsafe_names {
        assert!(
            parse_artifact_name(bad).is_none(),
            "parse_artifact_name should reject {bad:?}"
        );
        for kind in [
            "note",
            "consumed",
            "archived",
            "position",
            "correction",
            "retraction",
            "verified",
            "source-attach",
            "transition",
        ] {
            let event = sample_event(kind, bad);
            assert!(
                !event.artifact_file(),
                "artifact_file should reject {bad:?} on {kind}"
            );
            assert!(
                !event.known(),
                "JournalEvent::known should reject {bad:?} on {kind}"
            );
        }
    }
    for kind in [
        "note",
        "consumed",
        "archived",
        "position",
        "correction",
        "retraction",
        "verified",
        "source-attach",
        "transition",
    ] {
        let event = sample_event(kind, valid);
        assert!(event.artifact_file(), "valid {kind} should pass");
        assert!(event.known(), "valid {kind} should be known");
    }
}

#[test]
fn unified_body_and_event_commit_publishes_atomically_and_cleans_failed_intents() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let file = "20260101T000000Z-durability-todo.md";
    let note = sample_event("note", file);

    // Initial creation via EventsDelta.
    {
        let events_lock = lock_journal_events(dir).unwrap();
        publish_body_and_events_locked(
            dir,
            file,
            None,
            "# Initial\n".to_string(),
            std::slice::from_ref(&note),
            Vec::new(),
            false,
            None,
            &events_lock,
        )
        .unwrap();
    }
    assert!(!exchange_pending_path(dir).exists());
    assert_eq!(
        std::fs::read_to_string(dir.join(file)).unwrap(),
        "# Initial\n"
    );
    assert_eq!(read_events(dir).unwrap().len(), 1);

    // Hot update via EventsDelta with body baseline check.
    let basis = body_digest(&dir.join(file)).unwrap();
    let pos = sample_event("position", file);
    {
        let events_lock = lock_journal_events(dir).unwrap();
        publish_body_and_events_locked(
            dir,
            file,
            Some(basis),
            "# Initial\n\n### Position pos-1\n\nBody.\n".to_string(),
            std::slice::from_ref(&pos),
            Vec::new(),
            false,
            None,
            &events_lock,
        )
        .unwrap();
    }
    assert!(!exchange_pending_path(dir).exists());
    assert_eq!(read_events(dir).unwrap().len(), 2);

    // Cold archived update writes into archive_dir while appending to hot events.jsonl.
    let cold_dir = archive_dir(dir);
    std::fs::create_dir_all(&cold_dir).unwrap();
    let cold_file = "20260102T000000Z-durability-discussion.md";
    std::fs::write(cold_dir.join(cold_file), "# Archived\n").unwrap();
    let cold_basis = body_digest(&cold_dir.join(cold_file)).unwrap();
    let correction = sample_event("correction", cold_file);
    {
        let events_lock = lock_journal_events(dir).unwrap();
        publish_body_and_events_locked(
            dir,
            cold_file,
            Some(cold_basis),
            "# Archived\n\n### Correction cor-1\n".to_string(),
            std::slice::from_ref(&correction),
            Vec::new(),
            true,
            None,
            &events_lock,
        )
        .unwrap();
    }
    assert_eq!(
        std::fs::read_to_string(cold_dir.join(cold_file)).unwrap(),
        "# Archived\n\n### Correction cor-1\n"
    );
    assert!(!dir.join(cold_file).exists());
    assert_eq!(read_events(dir).unwrap().len(), 3);

    // A failing write against an unwritable event log leaves no orphan body
    // and no stranded pending transaction.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let orphan = "20260103T000000Z-durability-todo.md";
        let orphan_event = sample_event("note", orphan);
        let log_path = dir.join("events.jsonl");
        let perms = std::fs::metadata(&log_path).unwrap().permissions();
        std::fs::set_permissions(&log_path, std::fs::Permissions::from_mode(0o400)).unwrap();
        let err = {
            let events_lock = lock_journal_events(dir).unwrap();
            publish_body_and_events_locked(
                dir,
                orphan,
                None,
                "# Should not land\n".to_string(),
                std::slice::from_ref(&orphan_event),
                Vec::new(),
                false,
                None,
                &events_lock,
            )
        };
        std::fs::set_permissions(&log_path, perms).unwrap();
        assert!(err.is_err());
        assert!(!dir.join(orphan).exists());
        assert!(!exchange_pending_path(dir).exists());
        assert_eq!(read_events(dir).unwrap().len(), 3);
    }

    // Verify ExchangeTransaction::staged_events covers both delta and legacy forms.
    let delta_tx = ExchangeTransaction {
        bodies: Vec::new(),
        body_bases: Some(Vec::new()),
        attachments: Vec::new(),
        events: String::new(),
        events_basis: None,
        events_delta: Some(EventsDelta {
            basis_len: 0,
            basis_sha256: events_digest(b""),
            appended: "{\"event\":\"log\"}\n".to_string(),
        }),
        receipt: None,
        promotion: None,
        spooled: None,
    };
    assert_eq!(delta_tx.staged_events(), "{\"event\":\"log\"}\n");
}

#[test]
fn forget_projection_clears_both_projected_and_strict_projected_caches() {
    let root = tempfile::tempdir().unwrap();
    let key = root
        .path()
        .canonicalize()
        .unwrap_or_else(|_| root.path().to_path_buf());
    PROJECTED
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(key.clone(), Arc::new(Vec::new()));
    STRICT_PROJECTED
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(key.clone(), Some(Arc::new(Vec::new())));

    forget_projection(root.path());

    assert!(!PROJECTED
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .contains_key(&key));
    assert!(!STRICT_PROJECTED
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .contains_key(&key));
}

#[test]
fn an_intent_without_an_event_payload_never_replaces_the_recorded_log() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let log = "{\"schema\":\"x\"}\n";
    std::fs::write(dir.join("events.jsonl"), log).unwrap();
    std::fs::create_dir(dir.join("exchange")).unwrap();
    std::fs::write(
        exchange_pending_path(dir),
        serde_json::json!({"bodies": [], "events_basis": log}).to_string(),
    )
    .unwrap();
    let refused = || {
        let error = super::commit_exchange_transaction(dir).unwrap_err();
        assert!(
            format!("{error:#}").contains("omits recorded events"),
            "{error:#}"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("events.jsonl")).unwrap(),
            log
        );
    };
    refused();
    // A nonempty payload that lost the recorded lines is refused too.
    std::fs::write(
        exchange_pending_path(dir),
        serde_json::json!({
            "bodies": [],
            "events": "{\"schema\":\"y\"}\n",
            "events_basis": log
        })
        .to_string(),
    )
    .unwrap();
    refused();
}

/// An interrupted promotion leaves its intent and its outbox entry.
/// Recovery files the write once and retires exactly that entry.
#[test]
fn recovery_retires_the_outbox_entry_it_files() {
    let root = tempfile::tempdir().unwrap();
    let journal = root.path().join("journal");
    let outbox = root.path().join(".arc").join(OUTBOX_DIR);
    std::fs::create_dir_all(&journal).unwrap();
    std::fs::create_dir_all(&outbox).unwrap();
    let entry = outbox.join("entry.json");
    let twin = outbox.join("twin.json");
    let foreign = root.path().join("entry.json");
    for path in [&entry, &twin, &foreign] {
        std::fs::write(path, "one write\n").unwrap();
    }
    let interrupt = |path: &Path| {
        let event = sample_event("note", "20260101T000000Z-spooled-todo.md");
        let pending = ExchangeTransaction {
            bodies: Vec::new(),
            body_bases: Some(Vec::new()),
            attachments: Vec::new(),
            events: String::new(),
            events_basis: None,
            events_delta: Some(prepare_events_delta(&journal, &[event]).unwrap()),
            receipt: None,
            promotion: None,
            spooled: Some(SpooledEntry::new(path, b"one write\n").unwrap()),
        };
        publish_exchange_file(
            &exchange_pending_path(&journal),
            &serde_json::to_vec(&pending).unwrap(),
        )
        .unwrap();
    };

    interrupt(&entry);
    recover_journal_writes(&journal).unwrap();
    assert_eq!(read_events(&journal).unwrap().len(), 1);
    assert!(!entry.exists());
    assert!(twin.exists(), "an identical entry is another write");

    // Without its event an entry is the only copy of its write.
    interrupt(&twin);
    let pending = exchange_pending_path(&journal);
    let mut damaged: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&pending).unwrap()).unwrap();
    damaged.as_object_mut().unwrap().remove("events_delta");
    std::fs::write(&pending, damaged.to_string()).unwrap();
    assert!(recover_journal_writes(&journal).is_err());
    assert!(twin.exists());
    std::fs::remove_file(&pending).unwrap();

    // An entry rewritten since, or a path outside an outbox, stays.
    interrupt(&twin);
    std::fs::write(&twin, "another write\n").unwrap();
    recover_journal_writes(&journal).unwrap();
    assert!(twin.exists());
    interrupt(&foreign);
    recover_journal_writes(&journal).unwrap();
    assert!(foreign.exists());
    assert!(!exchange_pending_path(&journal).exists());
}

#[cfg(unix)]
#[test]
fn the_delta_writer_refuses_a_symlinked_log() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let elsewhere = dir.join("elsewhere");
    std::fs::write(&elsewhere, "").unwrap();
    std::os::unix::fs::symlink(&elsewhere, dir.join("events.jsonl")).unwrap();
    let delta = EventsDelta {
        basis_len: 0,
        basis_sha256: events_digest(b""),
        appended: "{}\n".to_string(),
    };
    assert!(apply_events_delta(dir, &delta).is_err());
    assert_eq!(std::fs::read_to_string(&elsewhere).unwrap(), "");
}

#[test]
fn writable_event_log_does_not_precreate_empty_events_jsonl() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    writable_event_log(dir).unwrap();
    assert!(!dir.join("events.jsonl").exists());
    let leftover_probes: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(leftover_probes.is_empty(), "{leftover_probes:?}");
}
