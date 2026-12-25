use super::*;

/// Replay understood events in the order the append lock published them.
/// A journal's replayed events. While the process shares its ledger reads,
/// each journal is projected once and every later read takes a copy.
pub(crate) fn read_events(dir: &Path) -> Result<Vec<JournalEvent>> {
    if !crate::store::shares_reads() {
        return Ok(replay_events(read_understood_records(dir)?));
    }
    let key = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    let projected = PROJECTED.get_or_init(Default::default);
    if let Some(events) = projected
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&key)
    {
        return Ok(events.as_ref().clone());
    }
    let dir_lock = {
        let mut locks = PROJECT_LOCKS
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::sync::Arc::clone(locks.entry(key.clone()).or_default())
    };
    let _guard = dir_lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(events) = projected
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&key)
    {
        return Ok(events.as_ref().clone());
    }
    let events = std::sync::Arc::new(replay_events(read_understood_records(dir)?));
    projected
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(key, std::sync::Arc::clone(&events));
    Ok(events.as_ref().clone())
}

pub(super) type Projected = std::sync::Mutex<HashMap<PathBuf, std::sync::Arc<Vec<JournalEvent>>>>;

pub(super) type ProjectLocks =
    std::sync::Mutex<HashMap<PathBuf, std::sync::Arc<std::sync::Mutex<()>>>>;

pub(super) type StrictProjected =
    std::sync::Mutex<HashMap<PathBuf, Option<std::sync::Arc<Vec<JournalEvent>>>>>;

pub(super) static PROJECTED: std::sync::OnceLock<Projected> = std::sync::OnceLock::new();

pub(super) static PROJECT_LOCKS: std::sync::OnceLock<ProjectLocks> = std::sync::OnceLock::new();

pub(super) static STRICT_PROJECTED: std::sync::OnceLock<StrictProjected> =
    std::sync::OnceLock::new();

/// Forget the shared projection of the journal in `dir`.
pub(crate) fn forget_projection(dir: &Path) {
    let key = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    if let Some(projected) = PROJECTED.get() {
        projected
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&key);
    }
    if let Some(strict) = STRICT_PROJECTED.get() {
        strict
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&key);
    }
}

/// Forget the shared projection of every journal but those `keep` accepts,
/// by canonical directory.
pub(crate) fn retain_projections(keep: impl Fn(&Path) -> bool) {
    if let Some(projected) = PROJECTED.get() {
        projected
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|dir, _| keep(dir));
    }
    if let Some(strict) = STRICT_PROJECTED.get() {
        strict
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|dir, _| keep(dir));
    }
}

/// Forget every shared journal projection: the process wrote.
pub(crate) fn forget_projections() {
    if let Some(projected) = PROJECTED.get() {
        projected
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }
    if let Some(strict) = STRICT_PROJECTED.get() {
        strict
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }
}

pub(super) static PROJECTIONS: std::sync::OnceLock<std::sync::Mutex<HashMap<PathBuf, usize>>> =
    std::sync::OnceLock::new();

/// How many times this process read and parsed one journal's event log, for
/// the journal it read most often.
pub(crate) fn projections() -> usize {
    PROJECTIONS.get().map_or(0, |counts| {
        counts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .copied()
            .max()
            .unwrap_or(0)
    })
}

/// Understood physical records include events that state replay rejects.
pub(super) fn read_understood_records(dir: &Path) -> Result<Vec<JournalEvent>> {
    let _phase = crate::perf::phase("journal");
    crate::perf::count("journal_projections", 1);
    *PROJECTIONS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .entry(dir.to_path_buf())
        .or_default() += 1;
    let mut events = Vec::new();
    let jsonl = dir.join("events.jsonl");
    if jsonl.is_file() {
        let bytes =
            std::fs::read(&jsonl).with_context(|| format!("cannot read {}", jsonl.display()))?;
        check_event_tail(dir, &bytes)?;
        let text =
            String::from_utf8(bytes).with_context(|| format!("cannot read {}", jsonl.display()))?;
        events.extend(text.lines().filter_map(|line| {
            let event: JournalEvent = serde_json::from_str(line).ok()?;
            event.known().then_some(event)
        }));
    }
    Ok(events)
}

pub(super) fn ensure_no_dangling_ancestor_symlink(path: &Path) -> Result<()> {
    for ancestor in path.ancestors() {
        if ancestor.as_os_str().is_empty() {
            continue;
        }
        match std::fs::symlink_metadata(ancestor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    std::fs::metadata(ancestor).with_context(|| {
                        format!(
                            "dangling or inaccessible symlink {} in local journal path {}",
                            ancestor.display(),
                            path.display()
                        )
                    })?;
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => bail!(
                "cannot inspect ancestor {} of local journal path {}: {err}",
                ancestor.display(),
                path.display()
            ),
        }
    }
    Ok(())
}

/// Strictly resolve and read this project's local journal for readiness proof
/// enforcement.
///
/// Returns `Ok(None)` only when the journal directory or its `events.jsonl`
/// genuinely does not exist yet (meaning no progress series exist here).
/// Every resolution failure, dangling parent/leaf symlink, permission error,
/// non-regular event log, torn tail, invalid UTF-8, or malformed JSON /
/// recognized journal event returns `Err(...)` so proof enforcement fails
/// closed rather than silently passing.
pub(crate) fn read_events_for_proof_check(cwd: &Path) -> Result<Option<Vec<JournalEvent>>> {
    if std::env::var_os("ARC_JOURNAL_DIR").is_some_and(|v| v.is_empty()) {
        bail!("cannot resolve local project journal: ARC_JOURNAL_DIR is set but empty");
    }
    let dir = resolve_dir(cwd).context("cannot resolve local project journal")?;
    read_events_strict_in(&dir)
}

/// Strict replay for a local journal whose directory has already been established.
pub(crate) fn read_events_strict_in(dir: &Path) -> Result<Option<Vec<JournalEvent>>> {
    let shares = crate::store::shares_reads();
    let cache_key = shares.then(|| dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf()));
    if let Some(ref key) = cache_key {
        if let Some(cached) = STRICT_PROJECTED
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(key)
        {
            return Ok(cached.as_ref().map(|ev| ev.as_ref().clone()));
        }
    }
    match std::fs::symlink_metadata(dir) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            ensure_no_dangling_ancestor_symlink(dir)?;
            if let Some(key) = cache_key {
                STRICT_PROJECTED
                    .get_or_init(Default::default)
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(key, None);
            }
            return Ok(None);
        }
        Err(err) => bail!(
            "cannot inspect local journal directory {}: {err}",
            dir.display()
        ),
        Ok(_) => {
            let meta = std::fs::metadata(dir).with_context(|| {
                format!("cannot access local journal directory {}", dir.display())
            })?;
            if !meta.is_dir() {
                bail!("local journal path {} is not a directory", dir.display());
            }
        }
    }
    let jsonl = dir.join("events.jsonl");
    match std::fs::symlink_metadata(&jsonl) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            ensure_no_dangling_ancestor_symlink(&jsonl)?;
            if let Some(key) = cache_key {
                STRICT_PROJECTED
                    .get_or_init(Default::default)
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(key, None);
            }
            return Ok(None);
        }
        Err(err) => bail!(
            "cannot inspect local journal event log {}: {err}",
            jsonl.display()
        ),
        Ok(_) => {
            let meta = std::fs::metadata(&jsonl).with_context(|| {
                format!("cannot access local journal event log {}", jsonl.display())
            })?;
            if !meta.is_file() {
                bail!(
                    "local journal event log {} is not a regular file",
                    jsonl.display()
                );
            }
        }
    }
    let bytes =
        std::fs::read(&jsonl).with_context(|| format!("cannot read {}", jsonl.display()))?;
    check_event_tail(dir, &bytes)?;
    let text =
        String::from_utf8(bytes).with_context(|| format!("cannot read {}", jsonl.display()))?;
    let mut events = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        // Fast path: deserialize directly into `JournalEvent` when well-formed
        // and known, avoiding double-decoding via `serde_json::Value`.
        if let Ok(event) = serde_json::from_str::<JournalEvent>(line) {
            if event.known() {
                events.push(event);
                continue;
            }
        }
        let value: serde_json::Value = serde_json::from_str(line).with_context(|| {
            format!("malformed JSON in {} at line {}", jsonl.display(), idx + 1)
        })?;
        let Some(obj) = value.as_object() else {
            bail!(
                "malformed journal record in {} at line {}: expected JSON object",
                jsonl.display(),
                idx + 1
            );
        };
        let event_name = obj
            .get("event")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string);
        let recognized = event_name.as_deref().is_some_and(is_recognized_event_name);
        match serde_json::from_value::<JournalEvent>(value) {
            Ok(event) => {
                if event.known() {
                    events.push(event);
                } else if recognized {
                    bail!(
                        "malformed '{}' journal event in {} at line {}",
                        event.event,
                        jsonl.display(),
                        idx + 1
                    );
                }
            }
            Err(err) if recognized || event_name.is_none() => {
                bail!(
                    "malformed journal event in {} at line {}: {err}",
                    jsonl.display(),
                    idx + 1
                );
            }
            Err(_) => {}
        }
    }
    let replayed = replay_events(events);
    if let Some(key) = cache_key {
        let shared = std::sync::Arc::new(replayed);
        STRICT_PROJECTED
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(key.clone(), Some(std::sync::Arc::clone(&shared)));
        PROJECTED
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(key)
            .or_insert_with(|| std::sync::Arc::clone(&shared));
        return Ok(Some(shared.as_ref().clone()));
    }
    Ok(Some(replayed))
}

pub(super) fn replay_events(events: Vec<JournalEvent>) -> Vec<JournalEvent> {
    let mut machine = QuestionMachine::default();
    events
        .into_iter()
        .filter(|event| machine.accept(event))
        .collect()
}
