use super::{ImportBatch, PrivilegeScope};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

pub(super) type RawEvents = Vec<(String, serde_json::Value)>;

static FILES: OnceLock<Mutex<HashMap<PathBuf, Arc<Vec<u8>>>>> = OnceLock::new();

static DISK_READS: OnceLock<Mutex<HashMap<PathBuf, usize>>> = OnceLock::new();

fn read_from_disk(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
    let namespace = if crate::perf::tracing() {
        crate::perf::namespace_of(path)
    } else {
        ""
    };
    crate::perf::ledger(namespace, "opens", 1);
    let _phase = crate::perf::phase("read");
    if std::env::var_os(super::READ_COUNTS_VAR).is_some() {
        *DISK_READS
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(path.to_path_buf())
            .or_default() += 1;
    }
    let bytes = std::fs::read(path)?;
    crate::perf::ledger(namespace, "opened", 1);
    crate::perf::ledger(namespace, "bytes", bytes.len() as u64);
    Ok(bytes)
}

/// How often the most-read file under each directory kind was read from
/// disk: `repository` event files, `change` event files and `import`
/// batches.
pub(super) fn disk_reads() -> BTreeMap<&'static str, usize> {
    let mut most = BTreeMap::new();
    if let Some(reads) = DISK_READS.get() {
        for (path, count) in reads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
        {
            let path = path.to_string_lossy();
            let kind = if path.contains("/repository/events/") {
                "repository"
            } else if path.contains("/changes/") {
                "change"
            } else {
                "import"
            };
            let held = most.entry(kind).or_insert(0);
            *held = (*held).max(*count);
        }
    }
    most
}

/// Already-held bytes of `path` if read sharing holds them, without
/// touching disk or perf counters.
pub(super) fn cached_file(path: &std::path::Path) -> Option<Arc<Vec<u8>>> {
    if !enabled() {
        return None;
    }
    FILES
        .get()?
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(path)
        .cloned()
}

/// Batch-insert file bytes into the process read-sharing map under a single
/// lock acquisition.
pub(super) fn cache_files(entries: impl IntoIterator<Item = (PathBuf, Arc<Vec<u8>>)>) {
    if !enabled() {
        return;
    }
    let mut files = FILES
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for (path, bytes) in entries {
        files.entry(path).or_insert(bytes);
    }
}

/// A ledger file's bytes, read once while sharing is on.
pub(super) fn file(path: &std::path::Path) -> std::io::Result<Arc<Vec<u8>>> {
    if !enabled() {
        return read_from_disk(path).map(Arc::new);
    }
    let files = FILES.get_or_init(Default::default);
    if let Some(bytes) = files
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(path)
    {
        crate::perf::ledger(crate::perf::namespace_of(path), "shared_hits", 1);
        return Ok(Arc::clone(bytes));
    }
    let bytes = Arc::new(read_from_disk(path)?);
    files
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(path.to_path_buf(), Arc::clone(&bytes));
    Ok(bytes)
}

#[derive(Default)]
pub(super) struct Memo {
    pub repository_files: Option<RawEvents>,
    /// The repository events typed, from the files and the import batches.
    pub repository_events: Option<Arc<Vec<crate::model::Event>>>,
    /// Orientation-ready repository events (omitting `GateBaselineRecorded`
    /// payloads) and compacted repository writers, kept distinct from full
    /// `repository_events`.
    pub orientation_repository_events: Option<Arc<Vec<crate::model::Event>>>,
    pub orientation_repository_writers: Option<Vec<super::SessionWriter>>,
    pub change_files: HashMap<String, (RawEvents, bool)>,
    /// Each change's typed events, read and typed once.
    pub change_events: HashMap<String, Arc<Vec<crate::model::Event>>>,
    pub import_batches: Option<Vec<ImportBatch>>,
    pub scope: Option<Arc<PrivilegeScope>>,
    /// Each change's state, reduced once whichever reader asked first.
    pub change_states: HashMap<String, Arc<crate::state::ChangeState>>,
    /// The readable states, and the warning naming each unreadable one.
    pub states: Option<super::ReadableStates>,
    /// Compact orientation states (full for open changes, summary for
    /// cacheable closed changes), kept distinct from full `states`.
    pub orientation_states: Option<super::ReadableStates>,
    pub replica_events: Option<Vec<crate::replica::ReplicaEvent>>,
    /// Each change's event writers, taken from the read that typed its events.
    pub change_writers: HashMap<String, Vec<super::SessionWriter>>,
    /// Changes forgotten since `states` was read: the next read of the
    /// readable states reduces these again and keeps the rest.
    pub stale: std::collections::BTreeSet<String>,
    /// Whether per-change unreadable warnings for the currently held
    /// states have already been emitted or claimed by a caller in this
    /// process. Reset on invalidation so fresh failures report once.
    pub warnings_reported: bool,
}

static ENABLED: AtomicBool = AtomicBool::new(false);
/// Each ledger's memo behind its own lock, so readers of different
/// ledgers never wait on each other.
static MEMOS: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<Memo>>>>> = OnceLock::new();

pub fn enable() {
    ENABLED.store(true, Ordering::Relaxed);
}

pub(super) fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// Every root a memo is held under that names the ledger at `root`: one
/// ledger opened through two spellings of its path has a memo for each.
fn roots_naming(root: &std::path::Path) -> Vec<PathBuf> {
    let Some(memos) = MEMOS.get() else {
        return Vec::new();
    };
    let canonical = root.canonicalize().ok();
    memos
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .keys()
        .filter(|key| {
            key.as_path() == root || canonical.is_some() && key.canonicalize().ok() == canonical
        })
        .cloned()
        .collect()
}

/// Forget everything shared of the ledger at `root`.
pub(crate) fn forget_root(root: &std::path::Path) {
    for key in roots_naming(root) {
        if let Some(memos) = MEMOS.get() {
            memos
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&key);
        }
        forget_files_under(&key);
    }
    forget_files_under(root);
}

/// Forget one change of the ledger at `root`. Its held state leaves the
/// readable states at their next read, which reduces it again.
pub(crate) fn forget_change(root: &std::path::Path, change_id: &str) {
    for key in roots_naming(root) {
        with(&key, |memo| {
            memo.change_files.remove(change_id);
            memo.change_events.remove(change_id);
            memo.change_states.remove(change_id);
            memo.change_writers.remove(change_id);
            memo.orientation_states = None;
            memo.warnings_reported = false;
            if memo.states.is_some() {
                memo.stale.insert(change_id.to_string());
            }
        });
        forget_files_under(&key.join("changes").join(change_id));
    }
    forget_files_under(&root.join("changes").join(change_id));
}

fn forget_files_under(dir: &std::path::Path) {
    if let Some(files) = FILES.get() {
        files
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|path, _| !path.starts_with(dir));
    }
}

/// Forget every ledger whose root `keep` refuses, and every held file
/// outside the ledgers kept.
pub(crate) fn retain(keep: impl Fn(&std::path::Path) -> bool) {
    let mut kept = Vec::new();
    if let Some(memos) = MEMOS.get() {
        memos
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|root, _| {
                let keeps = keep(root);
                if keeps {
                    kept.push(root.clone());
                }
                keeps
            });
    }
    if let Some(files) = FILES.get() {
        let mut files = files
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        files.retain(|path, _| kept.iter().any(|root| path.starts_with(root)));
        files.shrink_to_fit();
    }
}

/// Drop every held file and every change's events, raw or typed, and
/// keep what was reduced from them.
pub(crate) fn shed_events() {
    if let Some(files) = FILES.get() {
        let mut files = files
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        files.clear();
        files.shrink_to_fit();
    }
    let memos: Vec<Arc<Mutex<Memo>>> = MEMOS
        .get()
        .map(|memos| {
            memos
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .values()
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    for memo in memos {
        let mut memo = memo
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        memo.change_files = HashMap::new();
        memo.change_events = HashMap::new();
        memo.repository_files = None;
    }
}

/// Forget every shared read: the process wrote to a ledger.
pub(crate) fn forget() {
    if let Some(memos) = MEMOS.get() {
        memos
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }
    if let Some(files) = FILES.get() {
        files
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }
}

/// Run `use_memo` on `root`'s memo while holding only that memo's lock.
/// It should copy no more than a pointer: everyone reading the ledger
/// waits for it.
pub(super) fn with<T>(root: &std::path::Path, use_memo: impl FnOnce(&mut Memo) -> T) -> T {
    let memo = {
        let mut memos = MEMOS
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match memos.get(root) {
            Some(memo) => Arc::clone(memo),
            None => Arc::clone(memos.entry(root.to_path_buf()).or_default()),
        }
    };
    let mut memo = memo
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    use_memo(&mut memo)
}
