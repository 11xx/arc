use super::*;
use crate::store::{fail_directory_sync, LocalEvent};

/// A visible event survives a directory sync error with both objects
/// pinned. Unwritten siblings in the batch relinquish only their own refs.
#[test]
fn uncertain_publication_keeps_its_pins_without_leaking_the_rest_of_the_batch() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    gitio::git(cwd, &["init", "-q", "-b", "master"]).unwrap();
    gitio::git(
        cwd,
        &[
            "-c",
            "user.name=Tester",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--no-gpg-sign",
            "--allow-empty",
            "-m",
            "test: fixture",
        ],
    )
    .unwrap();
    let head = gitio::head(cwd).unwrap();
    let tree = gitio::commit_tree(cwd, &head).unwrap();
    let store = Store::for_tests(&cwd.join("store"));
    let mut batch = ["first", "second"].map(|command| {
        let value = serde_json::json!({
            "schema_version": 1, "event_id": "", "repository_id": "repo",
            "change_id": "change", "actor": "tester", "created_at": chrono::Utc::now(),
            "event_type": "verification-recorded", "revision": head, "command": command,
            "result": "pass", "hostname": "fixture", "tested_tree": tree, "target_revision": head
        });
        let mut record = VerificationRecord {
            event: LocalEvent::draft(serde_json::from_value(value).unwrap()),
            pins: Vec::new(),
            budget_marker: String::new(),
            publication: VerificationPublication::Pending,
        };
        record.prepare(cwd);
        assert_eq!(record.pins.len(), 2);
        record
    });
    fail_directory_sync(true);
    let appended = batch[0].append(&store);
    fail_directory_sync(false);
    let error = format!("{:#}", appended.unwrap_err());
    assert!(error.contains("visible-unconfirmed"), "{error}");
    assert!(store.event_is_published(&batch[0].event).unwrap());
    finish_verification_pins(cwd, &store, "change", &batch);
    let refs = gitio::list_refs(cwd, &gitio::tree_retention_prefix("change")).unwrap();
    assert_eq!(refs.len(), 2);
    for pin in &batch[0].pins {
        assert!(refs.contains(&(pin.name.clone(), pin.oid.clone())));
    }
}
