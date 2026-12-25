use super::{exchange_refusal, ExchangeTransaction};
use std::path::Path;

fn pending(with_receipt: bool) -> ExchangeTransaction {
    let mut transaction = serde_json::json!({"bodies": [], "events": ""});
    if with_receipt {
        transaction["receipt"] = serde_json::json!({
            "schema": "arc-journal-import/1", "bundle_sha256": "a".repeat(64),
            "source_replica": {"name": "sender", "repository_id": "sender-id"},
            "imported_by": {"name": "receiver", "repository_id": "receiver-id"},
            "imported_at": "2026-01-01T00:00:00Z", "artifacts": []
        });
    }
    serde_json::from_value(transaction).unwrap()
}

/// An incomplete import is finished by the import that began it, run
/// against the journal that holds it. Naming the project command for the
/// global journal sends the caller to a journal that refuses the bundle.
#[test]
fn an_incomplete_import_is_finished_in_the_journal_holding_it() {
    let hot = Path::new("/journal");
    let global = exchange_refusal(hot, &pending(true), true);
    assert!(global.contains("`arc journal --global import <bundle>`"));
    let project = exchange_refusal(hot, &pending(true), false);
    assert!(project.contains("`arc journal import <bundle>`"));
    assert!(!project.contains("--global"));
}

/// A prepared append is finished by a write to the journal that holds it,
/// and the global journal is reachable only through `--global`.
#[test]
fn a_prepared_append_is_finished_in_the_journal_holding_it() {
    let hot = Path::new("/journal");
    let global = exchange_refusal(hot, &pending(false), true);
    assert!(global.contains("`arc journal --global log recovery "));
    let project = exchange_refusal(hot, &pending(false), false);
    assert!(project.contains("ARC_JOURNAL_DIR="));
    assert!(project.contains(" arc journal log recovery "));
    assert!(!project.contains("--global"));
}
