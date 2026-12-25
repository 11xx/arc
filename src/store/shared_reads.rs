use super::*;

/// Share ledger reads across the store handles this process opens for
/// reading. Called once, at start, by a command that only reads: one that
/// renders once, or a follower that invalidates held history when a notice
/// or fallback asks for fresh reads.
pub fn share_reads() {
    shared::enable();
}

/// A ledger file's bytes, shared with every other read of it while the
/// process shares reads.
pub(crate) fn read_ledger_file(path: &Path) -> std::io::Result<Arc<Vec<u8>>> {
    shared::file(path)
}

/// A ledger event file's JSON: an unreadable file fails as its I/O error, an
/// unparseable one as malformed.
pub(super) fn event_file_value(path: &Path) -> Result<serde_json::Value> {
    let bytes = read_ledger_file(path)?;
    let _phase = crate::perf::phase("decode");
    crate::perf::ledger(crate::perf::namespace_of(path), "decoded", 1);
    serde_json::from_slice(&bytes)
        .with_context(|| format!("malformed event file {}", path.display()))
}

/// Count one listing of a ledger directory and the entries it held.
pub(super) fn enumerated(namespace: &'static str, entries: usize) {
    crate::perf::ledger(namespace, "enumerations", 1);
    crate::perf::ledger(namespace, "entries", entries as u64);
}

/// Names a file a process writes its ledger read counts to as it exits, for
/// tests that bound how often one command reads the ledger.
pub(super) const READ_COUNTS_VAR: &str = "ARC_TEST_LEDGER_READS";

/// Write how often the most-read ledger file of each kind was read from disk,
/// how many Git processes ran, how many status reports were built, how often
/// the most-read journal's event log was read and parsed, the most cost
/// report entries held rendered and unwritten at once, and the tapes reader's
/// work (cost's backend sets, whole-recording passes, and the project scopes
/// and backend sets session discovery built), to the file
/// `ARC_TEST_LEDGER_READS` names.
pub(crate) fn write_read_counts() {
    let Some(path) = std::env::var_os(READ_COUNTS_VAR) else {
        return;
    };
    let (discovery_scopes, discovery_backend_sets) = crate::session_store::discovery_builds();
    let counts = serde_json::json!({
        "most_reads_per_file": shared::disk_reads(),
        "git_processes": crate::gitio::processes(),
        "status_reports": crate::status::reports_built(),
        "most_projections_per_journal": crate::journal::projections(),
        "cost": {
            "entries_held_most": crate::commands::cost_entries_held_most(),
        },
        "tapes": {
            "backend_sets": crate::commands::cost_backend_sets(),
            "recording_passes": agent_tapes_core::counters::recording_passes(),
            "discovery_scopes": discovery_scopes,
            "discovery_backend_sets": discovery_backend_sets,
        },
    });
    let _ = std::fs::write(path, counts.to_string());
}

/// Whether this process shares its ledger reads.
pub(crate) fn shares_reads() -> bool {
    shared::enabled()
}

/// Forget what the process shares of the ledger at `root`, so its next read
/// sees the ledger as it now stands.
pub(crate) fn forget_ledger(root: &Path) {
    shared::forget_root(root);
}

/// Forget what the process shares of one change. Its next read, and the next
/// read of the ledger's readable states, reduce it again from its events;
/// every other change keeps its held state.
pub(crate) fn forget_change(root: &Path, change_id: &str) {
    shared::forget_change(root, change_id);
}

/// Forget what the process shares of every ledger but those whose root
/// `keep` accepts, under any spelling the root was opened by.
pub(crate) fn retain_shared_reads(keep: impl Fn(&Path) -> bool) {
    shared::retain(|root| {
        keep(root) || root.canonicalize().is_ok_and(|canonical| keep(&canonical))
    });
}

/// Drop the events the process holds, keeping each ledger's reduced states:
/// what a reader that stays up keeps between reads.
pub(crate) fn shed_events() {
    shared::shed_events();
}

/// Forget shared ledger reads, scoping locked replica reads to the written path.
/// A refresh without a write path forgets every held read.
pub(crate) fn forget_shared_reads(write_path: Option<&Path>) {
    shared::forget();
    crate::replica::forget_held_events(write_path);
    crate::journal::forget_projections();
}

/// Only published JSON records participate in ledger reads.
pub fn import_batches(root: &Path) -> Result<Vec<ImportBatch>> {
    Ok(import_batches_with_paths(root)?
        .into_iter()
        .map(|(_, batch)| batch)
        .collect())
}

pub(super) fn import_batches_with_paths(root: &Path) -> Result<Vec<(PathBuf, ImportBatch)>> {
    let _phase = crate::perf::phase("enumerate");
    let dir = root.join("imports");
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).with_context(|| format!("cannot read {}", dir.display())),
    };
    let mut paths = entries
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    enumerated("import", paths.len());
    paths.retain(|path| {
        path.extension()
            .is_some_and(|extension| extension == "json")
    });
    paths.sort();
    const BATCHES_PER_THREAD: usize = 2;
    let workers = std::thread::available_parallelism()
        .map_or(1, |count| count.get())
        .min(8)
        .min(paths.len() / BATCHES_PER_THREAD);
    if workers <= 1 || paths.len() < 4 {
        let mut batches = Vec::with_capacity(paths.len());
        for path in paths {
            let batch = read_import_batch(&path)?;
            batches.push((path, batch));
        }
        return Ok(batches);
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let results: Vec<std::sync::Mutex<Option<Result<ImportBatch>>>> =
        paths.iter().map(|_| Default::default()).collect();
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let at = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(path) = paths.get(at) else {
                    break;
                };
                let batch = read_import_batch(path);
                *results[at]
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(batch);
            });
        }
    });
    let mut batches = Vec::with_capacity(paths.len());
    for (path, slot) in paths.into_iter().zip(results) {
        let batch = slot
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .expect("every batch is read")?;
        batches.push((path, batch));
    }
    Ok(batches)
}

pub(crate) fn read_import_batch(path: &Path) -> Result<ImportBatch> {
    let bytes = read_ledger_file(path)?;
    let batch: ImportBatch = {
        let _phase = crate::perf::phase("decode");
        crate::perf::ledger("import", "decoded", 1);
        serde_json::from_slice(&bytes)
            .with_context(|| format!("malformed import batch {}", path.display()))?
    };
    if batch.schema != "arc-import-batch/1" {
        bail!("unsupported import batch schema {}", batch.schema);
    }
    ids::validate_id_component(&batch.change_id)?;
    for value in &batch.events {
        if value["change_id"].as_str() != Some(batch.change_id.as_str()) {
            bail!(
                "batch event {} belongs to another change",
                value["event_id"]
            );
        }
    }
    if let Some(receipt) = &batch.authorization {
        let values: Vec<_> = batch
            .events
            .iter()
            .cloned()
            .map(|value| ("change".into(), value))
            .chain(
                batch
                    .repository_events
                    .iter()
                    .cloned()
                    .map(|value| ("repository".into(), value)),
            )
            .collect();
        crate::perf::count("receipt_validations", 1);
        crate::import_authorization::validate_receipt_events(receipt, &values)?;
    }
    Ok(batch)
}

/// A batch replaces the directory as a unit. If its old hard links were
/// retired during enumeration, discard the possibly truncated listing.
/// Every name in a complete listing remains readable in the new directory.
pub(crate) fn event_entries(dir: &Path) -> std::io::Result<Vec<std::io::Result<fs::DirEntry>>> {
    use std::os::unix::fs::MetadataExt;
    loop {
        let before = fs::metadata(dir)?;
        let entries = fs::read_dir(dir)?.collect();
        let after = fs::metadata(dir)?;
        if (before.dev(), before.ino()) == (after.dev(), after.ino()) {
            return Ok(entries);
        }
    }
}

pub(super) fn event_file_stems(dir: &Path) -> Result<BTreeSet<String>> {
    let _phase = crate::perf::phase("enumerate");
    let entries = match event_entries(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(error) => return Err(error).with_context(|| format!("cannot read {}", dir.display())),
    };
    let mut stems = BTreeSet::new();
    let mut visited = 0;
    for entry in entries {
        visited += 1;
        let name = entry?.file_name().to_string_lossy().into_owned();
        if let Some(stem) = name.strip_suffix(".json") {
            stems.insert(stem.to_string());
        }
    }
    enumerated(crate::perf::namespace_of(&dir.join("_")), visited);
    Ok(stems)
}

pub(super) fn decode_repository_event(value: serde_json::Value) -> Option<Result<Event>> {
    if let Err(error) = crate::model::WorkIntent::check_dispatch(&value) {
        return Some(Err(error));
    }
    match serde_json::from_value::<Event>(value) {
        Ok(event) if matches!(event.payload, Payload::Unknown) => None,
        other => Some(
            other
                .context("malformed repository event")
                .and_then(|event| {
                    crate::gate_work::validate_event(&event)?;
                    Ok(event)
                }),
        ),
    }
}

pub(super) fn typed_repository_events(raw: Vec<(String, serde_json::Value)>) -> Result<Vec<Event>> {
    let _phase = crate::perf::phase("decode");
    crate::perf::ledger("repository", "typed", raw.len() as u64);
    const EVENTS_PER_THREAD: usize = 64;
    let workers = std::thread::available_parallelism()
        .map_or(1, |count| count.get())
        .min(8)
        .min(raw.len() / EVENTS_PER_THREAD);
    if workers <= 1 {
        return raw
            .into_iter()
            .filter_map(|(_, value)| decode_repository_event(value))
            .collect();
    }
    let chunk_size = raw.len().div_ceil(workers);
    let mut chunks: Vec<Vec<(String, serde_json::Value)>> = Vec::with_capacity(workers);
    let mut iter = raw.into_iter();
    loop {
        let chunk: Vec<_> = iter.by_ref().take(chunk_size).collect();
        if chunk.is_empty() {
            break;
        }
        chunks.push(chunk);
    }
    let mut outputs: Vec<Result<Vec<Event>>> = Vec::with_capacity(chunks.len());
    std::thread::scope(|scope| {
        let handles: Vec<_> = chunks
            .into_iter()
            .map(|chunk| {
                scope.spawn(move || {
                    chunk
                        .into_iter()
                        .filter_map(|(_, value)| decode_repository_event(value))
                        .collect::<Result<Vec<Event>>>()
                })
            })
            .collect();
        for handle in handles {
            outputs.push(handle.join().expect("repository decode worker panicked"));
        }
    });
    let mut events = Vec::new();
    for part in outputs {
        events.extend(part?);
    }
    Ok(events)
}

pub(super) fn typed_events(raw: Vec<(String, serde_json::Value)>) -> Result<Vec<Event>> {
    let _phase = crate::perf::phase("decode");
    crate::perf::ledger("change", "typed", raw.len() as u64);
    raw.into_iter()
        .filter_map(|(_, value)| match serde_json::from_value::<Event>(value) {
            Ok(event) if matches!(event.payload, Payload::Unknown) => None,
            other => Some(
                other
                    .context("malformed event file in change ledger")
                    .and_then(|event| {
                        crate::gate_work::validate_event(&event)?;
                        Ok(event)
                    }),
            ),
        })
        .collect()
}

pub(super) fn merge_raw(
    events: &mut Vec<(String, serde_json::Value)>,
    incoming: impl IntoIterator<Item = serde_json::Value>,
    seen: &BTreeSet<String>,
) -> Result<()> {
    for value in incoming {
        let id = value
            .get("event_id")
            .and_then(serde_json::Value::as_str)
            .context("imported event has no ID")?
            .to_string();
        ids::validate_id_component(&id)?;
        if seen.contains(&id) {
            continue;
        }
        if let Some((_, existing)) = events.iter().find(|(held, _)| held == &id) {
            if existing != &value {
                bail!("event {id} has conflicting stored contents");
            }
        } else {
            events.push((id, value));
        }
    }
    events.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(())
}
