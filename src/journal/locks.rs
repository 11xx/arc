use super::*;

pub(super) fn lock_key(dir: &Path) -> PathBuf {
    resolve_existing_prefix(dir).unwrap_or_else(|_| canonical_dir(dir))
}

pub(super) fn holds_transition_lock(dir: &Path) -> bool {
    let key = lock_key(dir);
    HELD_TRANSITION_LOCKS.with(|locks| locks.borrow().get(&key).copied().unwrap_or(0) > 0)
}

/// Serialize journal transitions whose preflight depends on current state.
/// The lock file persists, while the OS releases ownership with this handle,
/// so a crashed writer cannot strand the journal behind a stale marker.
pub(crate) struct JournalTransitionLock {
    file: File,
    transition_key: Option<PathBuf>,
}

impl Drop for JournalTransitionLock {
    fn drop(&mut self) {
        if let Some(key) = self.transition_key.take() {
            HELD_TRANSITION_LOCKS.with(|locks| {
                let mut locks = locks.borrow_mut();
                if let Some(count) = locks.get_mut(&key) {
                    if *count <= 1 {
                        locks.remove(&key);
                    } else {
                        *count -= 1;
                    }
                }
            });
        }
        let _ = self.file.unlock();
    }
}

pub(super) fn lock_journal_transition(dir: &Path) -> Result<JournalTransitionLock> {
    lock_journal_file(dir, JOURNAL_TRANSITION_LOCK, "transition")
}

// Transition callers acquire their state lock first, then this write lock.
// Append-only callers take only the write lock; no writer acquires in reverse.
pub(super) fn lock_journal_events(dir: &Path) -> Result<JournalTransitionLock> {
    lock_journal_file(dir, JOURNAL_EVENTS_LOCK, "events")
}

/// Acquire the events lock without running cross-journal promotion recovery
/// that takes `transition.lock`, preserving lock order when another lock
/// below `transition.lock` (such as `replica.lock`) is already held.
pub(super) fn lock_journal_events_without_transition_recovery(
    dir: &Path,
) -> Result<JournalTransitionLock> {
    recover_journal_writes_inner(dir, true)?;
    let lock = lock_journal_file_for_exchange(dir, JOURNAL_EVENTS_LOCK, "events")?;
    ensure_exchange_settled(dir)?;
    check_event_tail(dir, &event_log_raw(dir)?)?;
    Ok(lock)
}

pub(super) fn lock_journal_file(
    dir: &Path,
    name: &str,
    purpose: &str,
) -> Result<JournalTransitionLock> {
    recover_journal_writes_inner(dir, holds_transition_lock(dir))?;
    let lock = lock_journal_file_for_exchange(dir, name, purpose)?;
    ensure_exchange_settled(dir)?;
    check_event_tail(dir, &event_log_raw(dir)?)?;
    Ok(lock)
}

/// Exchange preparation and recovery own the locks while a transaction is pending.
pub(super) fn lock_journal_file_for_exchange(
    dir: &Path,
    name: &str,
    purpose: &str,
) -> Result<JournalTransitionLock> {
    let lock_dir = dir.join(JOURNAL_LOCK_DIR);
    std::fs::create_dir_all(&lock_dir)
        .with_context(|| format!("cannot create journal lock dir {}", lock_dir.display()))?;
    let path = lock_dir.join(name);
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .with_context(|| format!("cannot open journal {purpose} lock {}", path.display()))?;
    crate::store::wait_for_lock(
        &file,
        &path,
        &format!("journal {purpose}"),
        crate::store::LOCK_TIMEOUT,
        crate::store::LockMode::Exclusive,
    )?;
    let transition_key = if name == JOURNAL_TRANSITION_LOCK {
        let key = lock_key(dir);
        HELD_TRANSITION_LOCKS.with(|locks| {
            *locks.borrow_mut().entry(key.clone()).or_insert(0) += 1;
        });
        Some(key)
    } else {
        None
    };
    Ok(JournalTransitionLock {
        file,
        transition_key,
    })
}

/// Acquire a shared read lock on a journal lock file without failing on a
/// read-only journal that has not created its lock directory yet.
pub(super) fn lock_journal_file_shared(
    dir: &Path,
    name: &str,
    purpose: &str,
) -> Result<Option<JournalTransitionLock>> {
    let path = dir.join(JOURNAL_LOCK_DIR).join(name);
    let file = match File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let lock_dir = dir.join(JOURNAL_LOCK_DIR);
            if std::fs::create_dir_all(&lock_dir).is_err() {
                return Ok(None);
            }
            match std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&path)
            {
                Ok(file) => file,
                Err(_) => return Ok(None),
            }
        }
        Err(error) => {
            return Err(error)
                .with_context(|| format!("cannot open journal {purpose} lock {}", path.display()));
        }
    };
    crate::store::wait_for_lock(
        &file,
        &path,
        &format!("journal {purpose}"),
        crate::store::LOCK_TIMEOUT,
        crate::store::LockMode::Shared,
    )?;
    Ok(Some(JournalTransitionLock {
        file,
        transition_key: None,
    }))
}

/// Acquire the same journal lock file across two journals in canonical path
/// order so concurrent multi-journal operations never deadlock.
pub(super) fn lock_two_journal_files_for_exchange(
    first: &Path,
    second: &Path,
    name: &str,
    purpose: &str,
) -> Result<(JournalTransitionLock, Option<JournalTransitionLock>)> {
    let first_key = lock_key(first);
    let second_key = lock_key(second);
    if first_key == second_key {
        return Ok((lock_journal_file_for_exchange(first, name, purpose)?, None));
    }
    if first_key < second_key {
        let a = lock_journal_file_for_exchange(first, name, purpose)?;
        let b = lock_journal_file_for_exchange(second, name, purpose)?;
        Ok((a, Some(b)))
    } else {
        let b = lock_journal_file_for_exchange(second, name, purpose)?;
        let a = lock_journal_file_for_exchange(first, name, purpose)?;
        Ok((a, Some(b)))
    }
}

/// Recover and acquire transition locks across two journals in canonical path
/// order. Recovery runs on both journals before either transition lock is held
/// so cross-journal recovery never re-enters a held transition lock.
pub(super) fn lock_two_journal_transitions(
    first: &Path,
    second: &Path,
) -> Result<(JournalTransitionLock, Option<JournalTransitionLock>)> {
    let first_key = lock_key(first);
    let second_key = lock_key(second);
    if first_key == second_key {
        return Ok((lock_journal_transition(first)?, None));
    }
    let (lo, hi) = if first_key < second_key {
        (first, second)
    } else {
        (second, first)
    };
    recover_journal_writes_inner(lo, holds_transition_lock(lo))?;
    recover_journal_writes_inner(hi, holds_transition_lock(hi))?;
    let lo_lock = lock_journal_file_for_exchange(lo, JOURNAL_TRANSITION_LOCK, "transition")?;
    let hi_lock = lock_journal_file_for_exchange(hi, JOURNAL_TRANSITION_LOCK, "transition")?;
    ensure_exchange_settled(lo)?;
    check_event_tail(lo, &event_log_raw(lo)?)?;
    ensure_exchange_settled(hi)?;
    check_event_tail(hi, &event_log_raw(hi)?)?;
    if first_key < second_key {
        Ok((lo_lock, Some(hi_lock)))
    } else {
        Ok((hi_lock, Some(lo_lock)))
    }
}

/// Workspace-wide lock serializing prerequisite graph mutations across all
/// registered journals so concurrent `progress depend` writes (including
/// multi-hop N-project cycles with disjoint endpoints) cannot race past cycle
/// checks. Placed directly under `cfg.ai_home` (outside `journals/`) so it is
/// never mistaken for a project journal directory.
pub(crate) fn lock_depend_graph(fallback_dir: &Path) -> Result<JournalTransitionLock> {
    let lock_parent = crate::config::load()
        .map(|cfg| cfg.ai_home)
        .unwrap_or_else(|_| fallback_dir.parent().unwrap_or(fallback_dir).to_path_buf());
    std::fs::create_dir_all(&lock_parent)
        .with_context(|| format!("cannot create lock parent {}", lock_parent.display()))?;
    let path = lock_parent.join(".arc-depend-graph.lock");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .with_context(|| format!("cannot open prerequisite graph lock {}", path.display()))?;
    crate::store::wait_for_lock(
        &file,
        &path,
        "prerequisite graph",
        crate::store::LOCK_TIMEOUT,
        crate::store::LockMode::Exclusive,
    )?;
    Ok(JournalTransitionLock {
        file,
        transition_key: None,
    })
}

/// Transition locks held by `arc begin` across source promotion and item
/// linking. When `--from-journal` and `--item` live in different journals,
/// both transition locks are acquired in canonical path order and kept until
/// both consumption and item linking finish so a concurrent `progress source`
/// edit cannot split promotion from attachment.
pub(crate) struct BeginTransitionLocks {
    source: Option<JournalTransitionLock>,
    item: Option<JournalTransitionLock>,
    same_journal: bool,
}

impl BeginTransitionLocks {
    pub(crate) fn source_lock(&self) -> Option<&JournalTransitionLock> {
        self.source.as_ref()
    }

    pub(crate) fn item_lock(&self) -> Option<&JournalTransitionLock> {
        if self.same_journal {
            self.source.as_ref()
        } else {
            self.item.as_ref()
        }
    }
}

pub(crate) fn lock_begin_transitions(
    ctx: &Ctx,
    from_journal: Option<&str>,
    has_item: bool,
) -> Result<BeginTransitionLocks> {
    let source_dir = from_journal
        .map(|reference| locate_artifact(ctx, reference).map(|loc| loc.hot))
        .transpose()?;
    let item_dir = has_item.then(|| resolve_dir(&ctx.cwd)).transpose()?;
    match (source_dir, item_dir) {
        (None, None) => Ok(BeginTransitionLocks {
            source: None,
            item: None,
            same_journal: false,
        }),
        (Some(src), None) => Ok(BeginTransitionLocks {
            source: Some(lock_journal_transition(&src)?),
            item: None,
            same_journal: false,
        }),
        (None, Some(itm)) => Ok(BeginTransitionLocks {
            source: None,
            item: Some(lock_journal_transition(&itm)?),
            same_journal: false,
        }),
        (Some(src), Some(itm)) => {
            let (source, item) = lock_two_journal_transitions(&src, &itm)?;
            let same_journal = item.is_none();
            Ok(BeginTransitionLocks {
                source: Some(source),
                item,
                same_journal,
            })
        }
    }
}
