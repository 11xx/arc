use super::{read_events, write_event, JournalEvent, JOURNAL_SCHEMA};
use std::sync::mpsc;

#[test]
fn two_writers_replay_in_append_order_despite_reversed_observation_times() {
    let root = tempfile::tempdir().unwrap();
    let (appended, ready) = mpsc::channel();
    let event = |message: &str, ts: &str| -> JournalEvent {
        serde_json::from_value(serde_json::json!({
            "schema": JOURNAL_SCHEMA, "topic": "ordering", "event": "log",
            "ts": ts, "message": message
        }))
        .unwrap()
    };
    let delayed = event("prepared first, appended last", "2026-01-01T00:00:00Z");
    let first = event("appended first", "2026-01-01T00:00:01Z");
    std::thread::scope(|scope| {
        let dir = root.path();
        scope.spawn(move || {
            ready.recv().unwrap();
            write_event(dir, &delayed).unwrap();
        });
        scope.spawn(move || {
            write_event(dir, &first).unwrap();
            appended.send(()).unwrap();
        });
    });
    let raw = std::fs::read_to_string(root.path().join("events.jsonl")).unwrap();
    let appended: Vec<JournalEvent> = raw
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let replay = read_events(root.path()).unwrap();
    assert_eq!(
        serde_json::to_value(replay).unwrap(),
        serde_json::to_value(appended).unwrap()
    );
}
