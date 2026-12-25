use super::*;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

const CACHE_VERSION: u32 = 5;
const SUBDIR: &str = "closed-states";
static NEXT_TMP: AtomicU64 = AtomicU64::new(0);

#[derive(Default)]
pub(super) struct ReadMemo {
    shared_context: OnceLock<Option<String>>,
    budget_suspensions: OnceLock<Vec<crate::gate_suspension::Suspension>>,
    candidate_destinations: OnceLock<BTreeSet<String>>,
    cache_dir_safe: OnceLock<bool>,
    no_ladder_targets: Mutex<BTreeMap<String, bool>>,
}

impl ReadMemo {
    fn dir_safe(&self, store: &Store) -> bool {
        *self
            .cache_dir_safe
            .get_or_init(|| path_chain_without_symlinks(&store.root))
    }

    fn shared_context(&self, read: &LedgerRead<'_>) -> Option<&str> {
        self.shared_context
            .get_or_init(|| compute_shared_context(read))
            .as_deref()
    }

    fn budget_suspensions(
        &self,
        read: &LedgerRead<'_>,
    ) -> Option<&[crate::gate_suspension::Suspension]> {
        if let Some(held) = self.budget_suspensions.get() {
            return Some(held.as_slice());
        }
        let repository_events = read.repository_events().ok()?;
        let recorded =
            crate::gate_suspension::recorded(repository_events, &read.store.repository_id);
        Some(self.budget_suspensions.get_or_init(|| recorded).as_slice())
    }

    fn candidate_destinations(&self, read: &LedgerRead<'_>) -> Option<&BTreeSet<String>> {
        if let Some(held) = self.candidate_destinations.get() {
            return Some(held);
        }
        let repository_events = read.repository_events().ok()?;
        let mut destinations = BTreeSet::new();
        for event in repository_events {
            if let Payload::CandidateSelected { destination, .. } = &event.payload {
                destinations.insert(destination.clone());
            }
        }
        Some(self.candidate_destinations.get_or_init(|| destinations))
    }

    fn accepted_target_has_no_ladder(&self, git_dir: &Path, target_branch: &str) -> bool {
        if let Some(&cached) = self
            .no_ladder_targets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(target_branch)
        {
            return cached;
        }
        let no_ladder = matches!(
            crate::declarations::accepted_ladder(git_dir, target_branch),
            Ok(None)
        );
        self.no_ladder_targets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(target_branch.to_string(), no_ladder);
        no_ladder
    }
}

#[derive(Serialize, Deserialize)]
struct CachedEventFile {
    stem: String,
    len: u64,
    ino: u64,
    mtime_sec: i64,
    mtime_nsec: i64,
    ctime_sec: i64,
    ctime_nsec: i64,
    sha256: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct CachedSessionWriter {
    pub(super) harness: String,
    pub(super) session: String,
    pub(super) created_at: chrono::DateTime<chrono::Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) model: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Entry {
    version: u32,
    change_id: String,
    context_digest: String,
    accepted_target: String,
    events_dir_present: bool,
    event_files: Vec<CachedEventFile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    writers: Vec<CachedSessionWriter>,
    state: crate::state::CachedChangeState,
}

struct ScannedEventFile {
    stem: String,
    len: u64,
    ino: u64,
    mtime_sec: i64,
    mtime_nsec: i64,
    ctime_sec: i64,
    ctime_nsec: i64,
}

fn cache_dir(store: &Store) -> PathBuf {
    store.root.join("cache").join(SUBDIR)
}

fn cache_path(store: &Store, change_id: &str) -> PathBuf {
    cache_dir(store).join(format!("{change_id}.json"))
}

fn not_symlink(path: &Path) -> bool {
    match fs::symlink_metadata(path) {
        Ok(meta) => !meta.file_type().is_symlink() && meta.is_dir(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
        Err(_) => false,
    }
}

fn path_chain_without_symlinks(root: &Path) -> bool {
    let cache = root.join("cache");
    let closed = cache.join(SUBDIR);
    not_symlink(root) && not_symlink(&cache) && not_symlink(&closed)
}

fn hash_str(hasher: &mut Sha256, tag: &[u8], value: &str) {
    hasher.update(tag);
    hasher.update((value.len() as u64).to_le_bytes());
    hasher.update(value.as_bytes());
}

fn hash_opt_str(hasher: &mut Sha256, tag: &[u8], value: Option<&str>) {
    match value {
        Some(v) => {
            hasher.update(tag);
            hasher.update([1u8]);
            hash_str(hasher, b"v", v);
        }
        None => {
            hasher.update(tag);
            hasher.update([0u8]);
        }
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn compute_shared_context(read: &LedgerRead<'_>) -> Option<String> {
    let scope = read.scope().ok()?;
    let repository_events = read.repository_events().ok()?;
    let _rewrites = read.rewrites().ok()?;

    let mut hasher = Sha256::new();
    hasher.update(b"arc-closed-cache-shared/1");
    hasher.update(CACHE_VERSION.to_le_bytes());
    hash_str(&mut hasher, b"repo", &read.store.repository_id);
    hash_str(
        &mut hasher,
        b"clearance",
        read.store.review_clearance.as_str(),
    );
    hasher.update([u8::from(read.store.review_context_git_dir().is_some())]);

    // Bind every field of `PrivilegeScope`.
    hash_str(&mut hasher, b"local_origin", &scope.local_origin);
    hash_opt_str(
        &mut hasher,
        b"authority_holder",
        scope.authority_holder.as_deref(),
    );
    hasher.update((scope.authority_grant_holders.len() as u64).to_le_bytes());
    for (k, v) in &scope.authority_grant_holders {
        hash_str(&mut hasher, b"gk", k);
        hash_str(&mut hasher, b"gv", v);
    }
    hasher.update((scope.origin_names.len() as u64).to_le_bytes());
    for (k, v) in &scope.origin_names {
        hash_str(&mut hasher, b"ok", k);
        hash_str(&mut hasher, b"ov", v);
    }
    hasher.update((scope.trusted_review_replicas.len() as u64).to_le_bytes());
    for replica in &scope.trusted_review_replicas {
        hash_str(&mut hasher, b"tr", replica);
    }
    hasher.update((scope.admissions.len() as u64).to_le_bytes());
    for (k, v) in &scope.admissions {
        hash_str(&mut hasher, b"ak", k);
        let encoded = serde_json::to_vec(v).ok()?;
        hasher.update((encoded.len() as u64).to_le_bytes());
        hasher.update(&encoded);
    }
    hasher.update((scope.imported_event_ids.len() as u64).to_le_bytes());
    for id in &scope.imported_event_ids {
        hash_str(&mut hasher, b"ie", id);
    }
    hasher.update((scope.bound_events.len() as u64).to_le_bytes());
    for (id, (sc, orig, hash)) in &scope.bound_events {
        hash_str(&mut hasher, b"bk", id);
        hash_str(&mut hasher, b"bs", sc);
        hash_str(&mut hasher, b"bo", orig);
        hash_str(&mut hasher, b"bh", hash);
    }
    hasher.update((scope.ambiguous_event_ids.len() as u64).to_le_bytes());
    for id in &scope.ambiguous_event_ids {
        hash_str(&mut hasher, b"am", id);
    }

    // Bind all history rewrite events in the repository stream.
    for event in repository_events {
        if matches!(
            event.payload,
            Payload::HistoryRewritten { .. } | Payload::HistoryRewriteWithdrawn { .. }
        ) {
            let encoded = serde_json::to_vec(event).ok()?;
            hasher.update(b"rw");
            hasher.update((encoded.len() as u64).to_le_bytes());
            hasher.update(&encoded);
        }
    }

    Some(hex::encode(hasher.finalize()))
}

fn compute_change_context(read: &LedgerRead<'_>, change_id: &str) -> Option<String> {
    let shared = read.closed_cache.shared_context(read)?;
    let landings = read.landings().ok()?;
    let derived = landings.derived_events(change_id);

    let mut hasher = Sha256::new();
    hasher.update(b"arc-closed-cache-change/1");
    hash_str(&mut hasher, b"shared", shared);
    hash_str(&mut hasher, b"change", change_id);

    for batch in &read.batches {
        if batch.change_id == change_id {
            let encoded = serde_json::to_vec(&batch.events).ok()?;
            hasher.update(b"batch");
            hasher.update((encoded.len() as u64).to_le_bytes());
            hasher.update(&encoded);
        }
    }
    for event in &derived {
        let encoded = serde_json::to_vec(event).ok()?;
        hasher.update(b"derived");
        hasher.update((encoded.len() as u64).to_le_bytes());
        hasher.update(&encoded);
    }

    Some(hex::encode(hasher.finalize()))
}

fn scan_event_dir(store: &Store, change_id: &str) -> Option<(bool, Vec<ScannedEventFile>)> {
    let dir = store.events_dir(change_id);
    match fs::symlink_metadata(&dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return None;
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Some((false, Vec::new()));
        }
        Err(_) => return None,
    }
    let entries = event_entries(&dir).ok()?;
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry.ok()?;
        let ft = entry.file_type().ok()?;
        if ft.is_symlink() {
            return None;
        }
        if !ft.is_file() {
            continue;
        }
        let name = entry.file_name();
        let name_str = name.to_str()?;
        let Some(stem) = name_str.strip_suffix(".json") else {
            continue;
        };
        if ids::validate_id_component(stem).is_err() {
            return None;
        }
        let meta = entry.metadata().ok()?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return None;
        }
        files.push(ScannedEventFile {
            stem: stem.to_string(),
            len: meta.len(),
            ino: meta.ino(),
            mtime_sec: meta.mtime(),
            mtime_nsec: meta.mtime_nsec(),
            ctime_sec: meta.ctime(),
            ctime_nsec: meta.ctime_nsec(),
        });
    }
    files.sort_by(|a, b| a.stem.cmp(&b.stem));
    Some((true, files))
}

fn open_cache_file_nofollow(path: &Path) -> Option<(Vec<u8>, (i64, i64))> {
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    let mtime = (meta.mtime(), meta.mtime_nsec());
    let mut bytes = Vec::with_capacity(meta.len().min(4 * 1024 * 1024) as usize);
    file.read_to_end(&mut bytes).ok()?;
    Some((bytes, mtime))
}

fn event_files_match(
    store: &Store,
    change_id: &str,
    expected_dir_present: bool,
    expected: &[CachedEventFile],
    cache_mtime: (i64, i64),
) -> bool {
    let Some((dir_present, actual)) = scan_event_dir(store, change_id) else {
        return false;
    };
    if dir_present != expected_dir_present || actual.len() != expected.len() {
        return false;
    }
    for (act, exp) in actual.iter().zip(expected.iter()) {
        if act.stem != exp.stem
            || act.len != exp.len
            || act.ino != exp.ino
            || act.mtime_sec != exp.mtime_sec
            || act.mtime_nsec != exp.mtime_nsec
            || act.ctime_sec != exp.ctime_sec
            || act.ctime_nsec != exp.ctime_nsec
        {
            return false;
        }
        // Racy-timestamp guard: if the event file's mtime or ctime is at or
        // after the cache file's mtime, verify its content digest directly
        // so same-tick in-place rewrites never produce a stale hit.
        if (act.mtime_sec, act.mtime_nsec) >= cache_mtime
            || (act.ctime_sec, act.ctime_nsec) >= cache_mtime
        {
            let path = store
                .events_dir(change_id)
                .join(format!("{}.json", act.stem));
            let Ok(bytes) = fs::read(&path) else {
                return false;
            };
            if sha256_hex(&bytes) != exp.sha256 {
                return false;
            }
        }
    }
    true
}

pub(super) fn read(
    read: &LedgerRead<'_>,
    change_id: &str,
    stale_cache: &mut bool,
) -> Option<crate::state::ChangeState> {
    if ids::validate_id_component(change_id).is_err() {
        return None;
    }
    if !read.closed_cache.dir_safe(read.store) {
        return None;
    }
    let path = cache_path(read.store, change_id);
    let (bytes, cache_mtime) = open_cache_file_nofollow(&path)?;
    *stale_cache = true;

    let entry: Entry = serde_json::from_slice(&bytes).ok()?;
    if entry.version != CACHE_VERSION || entry.change_id != change_id {
        return None;
    }
    let expected_context = compute_change_context(read, change_id)?;
    if entry.context_digest != expected_context {
        return None;
    }
    if let Some(git_dir) = read.store.review_context_git_dir() {
        if !read
            .closed_cache
            .accepted_target_has_no_ladder(git_dir, &entry.accepted_target)
        {
            return None;
        }
    }
    if !event_files_match(
        read.store,
        change_id,
        entry.events_dir_present,
        &entry.event_files,
        cache_mtime,
    ) {
        return None;
    }

    let scope = read.scope().ok()?;
    let rewrites = read.rewrites_shared().ok()?;
    let landings = read.landings().ok()?;
    let budget_suspensions = read.closed_cache.budget_suspensions(read)?;
    let candidate_destinations = read.closed_cache.candidate_destinations(read)?;

    let mut state = entry.state.into_state()?;
    state.review_clearance = read.store.review_clearance;
    state.budget_suspensions = budget_suspensions.to_vec();
    state.privilege_scope = Some(Arc::clone(scope));
    if !rewrites.is_empty() {
        state.rewrites = Arc::clone(rewrites);
    }
    state.lands_with = landings.partners(change_id);
    state.cross_repo_lands_with = landings.cross_repo_partners(change_id);
    state.pending_landing = landings.pending(change_id).map(str::to_string);
    state.settle_debt();

    if candidate_destinations.contains(change_id) {
        let repository_events = read.repository_events().ok()?;
        let mut round_trip = std::mem::take(&mut state.round_trip);
        round_trip.join(
            &state,
            repository_events,
            &crate::custody::Custody::at(&read.store.root),
        );
        state.round_trip = round_trip;
    }

    if !state.review_round_origin.0.is_empty() {
        OPENING_IDS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                (read.store.root.clone(), change_id.to_string()),
                state.review_round_origin.0.clone(),
            );
    }

    let writers: Vec<SessionWriter> = entry
        .writers
        .into_iter()
        .map(|w| SessionWriter {
            harness: w.harness,
            session: w.session,
            created_at: w.created_at,
            model: w.model,
        })
        .collect();
    read.store.hold_writers(change_id, || writers);

    *stale_cache = false;
    crate::perf::cache("closed_change_states", true);
    Some(state)
}

/// Best-effort atomic write of a closed change's cache entry. Returns true
/// when the state was cacheable (even if the filesystem refused the write),
/// and false when the state is not cacheable so callers can drop any stale
/// file.
pub(super) fn write(
    read: &LedgerRead<'_>,
    change_id: &str,
    state: &crate::state::ChangeState,
    writers: &[SessionWriter],
) -> bool {
    let Some(cached_state) = crate::state::CachedChangeState::from_state(state) else {
        return false;
    };
    if ids::validate_id_component(change_id).is_err() || !read.closed_cache.dir_safe(read.store) {
        return true;
    }
    let Some(context_digest) = compute_change_context(read, change_id) else {
        return true;
    };
    let Some((events_dir_present, scanned)) = scan_event_dir(read.store, change_id) else {
        return true;
    };
    let events_dir = read.store.events_dir(change_id);
    let mut event_files = Vec::with_capacity(scanned.len());
    for file in scanned {
        let path = events_dir.join(format!("{}.json", file.stem));
        let sha256 = if let Some(bytes) = shared::cached_file(&path) {
            sha256_hex(&bytes)
        } else if let Ok(bytes) = fs::read(&path) {
            sha256_hex(&bytes)
        } else {
            return true;
        };
        event_files.push(CachedEventFile {
            stem: file.stem,
            len: file.len,
            ino: file.ino,
            mtime_sec: file.mtime_sec,
            mtime_nsec: file.mtime_nsec,
            ctime_sec: file.ctime_sec,
            ctime_nsec: file.ctime_nsec,
            sha256,
        });
    }
    let entry = Entry {
        version: CACHE_VERSION,
        change_id: change_id.to_string(),
        context_digest,
        accepted_target: crate::declarations::accepted_target(state).to_string(),
        events_dir_present,
        event_files,
        writers: writers
            .iter()
            .map(|w| CachedSessionWriter {
                harness: w.harness.clone(),
                session: w.session.clone(),
                created_at: w.created_at,
                model: w.model.clone(),
            })
            .collect(),
        state: cached_state,
    };
    let Ok(bytes) = serde_json::to_vec(&entry) else {
        return true;
    };
    let dir = cache_dir(read.store);
    if create_private_dir_all(&dir).is_err() || !path_chain_without_symlinks(&read.store.root) {
        return true;
    }
    let seq = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
    let staged = dir.join(format!(".{change_id}.{}.{seq}.tmp", std::process::id()));
    let wrote = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&staged)
        .and_then(|mut file| file.write_all(&bytes))
        .is_ok();
    if wrote {
        if fs::rename(&staged, cache_path(read.store, change_id)).is_err() {
            let _ = fs::remove_file(&staged);
        }
    } else {
        let _ = fs::remove_file(&staged);
    }
    true
}

pub(super) fn remove_stale(store: &Store, change_id: &str) {
    if ids::validate_id_component(change_id).is_err() || !path_chain_without_symlinks(&store.root) {
        return;
    }
    let _ = fs::remove_file(cache_path(store, change_id));
}

// -----------------------------------------------------------------------
// Validated repository-inputs cache (`.git/arc/cache/repo-inputs-v1.json`)
// -----------------------------------------------------------------------

const REPO_INPUTS_FILENAME: &str = "repo-inputs-v1.json";

#[derive(Serialize, Deserialize)]
struct RepoInputsCache {
    version: u32,
    repository_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    operator_policy_path: Option<String>,
    inputs_digest: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    racy_hashes: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    imported_change_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    batches: Vec<ImportBatch>,
    scope: PrivilegeScope,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    repository_events: Vec<Event>,
    #[serde(default)]
    has_gate_baselines: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    repo_writers: Vec<CachedSessionWriter>,
}

fn repo_inputs_path(store: &Store) -> PathBuf {
    store.root.join("cache").join(REPO_INPUTS_FILENAME)
}

type ScannedTreeFiles = (bool, Vec<(String, PathBuf, ScannedEventFile)>);

fn scan_json_dir_with_paths(dir: &Path, key_prefix: &str) -> Option<ScannedTreeFiles> {
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return None;
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Some((false, Vec::new()));
        }
        Err(_) => return None,
    }
    let entries = fs::read_dir(dir).ok()?;
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry.ok()?;
        let ft = entry.file_type().ok()?;
        if ft.is_symlink() {
            return None;
        }
        if !ft.is_file() {
            continue;
        }
        let name = entry.file_name();
        let name_str = name.to_str()?;
        let Some(stem) = name_str.strip_suffix(".json") else {
            continue;
        };
        let meta = entry.metadata().ok()?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return None;
        }
        let path = entry.path();
        files.push((
            format!("{key_prefix}/{name_str}"),
            path,
            ScannedEventFile {
                stem: stem.to_string(),
                len: meta.len(),
                ino: meta.ino(),
                mtime_sec: meta.mtime(),
                mtime_nsec: meta.mtime_nsec(),
                ctime_sec: meta.ctime(),
                ctime_nsec: meta.ctime_nsec(),
            },
        ));
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    Some((true, files))
}

fn scan_replicas_tree_files(root: &Path) -> Option<ScannedTreeFiles> {
    let dir = root.join("replicas");
    match fs::symlink_metadata(&dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return None;
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Some((false, Vec::new()));
        }
        Err(_) => return None,
    }
    let mut files = Vec::new();
    let mut stack = vec![(dir, "replicas".to_string())];
    while let Some((cur, prefix)) = stack.pop() {
        for entry in fs::read_dir(&cur).ok()? {
            let entry = entry.ok()?;
            let ft = entry.file_type().ok()?;
            if ft.is_symlink() {
                return None;
            }
            let name = entry.file_name();
            let name_str = name.to_str()?;
            let rel = format!("{prefix}/{name_str}");
            let path = entry.path();
            if ft.is_dir() {
                stack.push((path, rel));
            } else if ft.is_file() {
                let meta = entry.metadata().ok()?;
                if meta.file_type().is_symlink() || !meta.is_file() {
                    return None;
                }
                files.push((
                    rel.clone(),
                    path,
                    ScannedEventFile {
                        stem: rel,
                        len: meta.len(),
                        ino: meta.ino(),
                        mtime_sec: meta.mtime(),
                        mtime_nsec: meta.mtime_nsec(),
                        ctime_sec: meta.ctime(),
                        ctime_nsec: meta.ctime_nsec(),
                    },
                ));
            }
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    Some((true, files))
}

enum RepoInputsMode<'a> {
    Validate {
        cache_mtime: (i64, i64),
        expected_racy: &'a BTreeMap<String, String>,
    },
    Record {
        write_cutoff: (i64, i64),
        racy_out: BTreeMap<String, String>,
    },
}

fn feed_scanned_file(
    hasher: &mut Sha256,
    key: &str,
    path: &Path,
    file: &ScannedEventFile,
    mode: &mut RepoInputsMode<'_>,
) -> bool {
    hash_str(hasher, b"f", key);
    hasher.update(file.len.to_le_bytes());
    hasher.update(file.ino.to_le_bytes());
    hasher.update(file.mtime_sec.to_le_bytes());
    hasher.update(file.mtime_nsec.to_le_bytes());
    hasher.update(file.ctime_sec.to_le_bytes());
    hasher.update(file.ctime_nsec.to_le_bytes());
    match mode {
        RepoInputsMode::Validate {
            cache_mtime,
            expected_racy,
        } => {
            if (file.mtime_sec, file.mtime_nsec) >= *cache_mtime
                || (file.ctime_sec, file.ctime_nsec) >= *cache_mtime
            {
                let Some(expected) = expected_racy.get(key) else {
                    return false;
                };
                let Ok(bytes) = fs::read(path) else {
                    return false;
                };
                if sha256_hex(&bytes) != *expected {
                    return false;
                }
            }
        }
        RepoInputsMode::Record {
            write_cutoff,
            racy_out,
        } => {
            if (file.mtime_sec, file.mtime_nsec) >= *write_cutoff
                || (file.ctime_sec, file.ctime_nsec) >= *write_cutoff
            {
                let sha = if let Some(bytes) = shared::cached_file(path) {
                    sha256_hex(&bytes)
                } else if let Ok(bytes) = fs::read(path) {
                    sha256_hex(&bytes)
                } else {
                    return false;
                };
                racy_out.insert(key.to_string(), sha);
            }
        }
    }
    true
}

fn compute_repo_inputs_digest(
    store: &Store,
    imported_change_ids: &[String],
    mode: &mut RepoInputsMode<'_>,
) -> Option<String> {
    let mut hasher = Sha256::new();
    hasher.update(b"arc-repo-inputs/1");
    hasher.update(CACHE_VERSION.to_le_bytes());
    hash_str(&mut hasher, b"repo", &store.repository_id);
    let policy_str = store
        .operator_policy_path
        .as_deref()
        .and_then(Path::to_str)
        .map(str::to_owned);
    hash_opt_str(&mut hasher, b"pol", policy_str.as_deref());
    if let Some(policy_path) = store.operator_policy_path.as_deref() {
        match fs::symlink_metadata(policy_path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_file() {
                    return None;
                }
                hasher.update([1u8]);
                let scanned = ScannedEventFile {
                    stem: "operator-policy".into(),
                    len: meta.len(),
                    ino: meta.ino(),
                    mtime_sec: meta.mtime(),
                    mtime_nsec: meta.mtime_nsec(),
                    ctime_sec: meta.ctime(),
                    ctime_nsec: meta.ctime_nsec(),
                };
                if !feed_scanned_file(&mut hasher, "operator-policy", policy_path, &scanned, mode) {
                    return None;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                hasher.update([0u8]);
            }
            Err(_) => return None,
        }
    }

    let (re_present, re_files) = scan_json_dir_with_paths(&store.repository_events_dir(), "repo")?;
    hasher.update([u8::from(re_present)]);
    hasher.update((re_files.len() as u64).to_le_bytes());
    for (key, path, file) in &re_files {
        if !feed_scanned_file(&mut hasher, key, path, file, mode) {
            return None;
        }
    }

    let (imp_present, imp_files) = scan_json_dir_with_paths(&store.root.join("imports"), "imp")?;
    hasher.update([u8::from(imp_present)]);
    hasher.update((imp_files.len() as u64).to_le_bytes());
    for (key, path, file) in &imp_files {
        if !feed_scanned_file(&mut hasher, key, path, file, mode) {
            return None;
        }
    }

    let (rep_present, rep_files) = scan_replicas_tree_files(&store.root)?;
    hasher.update([u8::from(rep_present)]);
    hasher.update((rep_files.len() as u64).to_le_bytes());
    for (key, path, file) in &rep_files {
        if !feed_scanned_file(&mut hasher, key, path, file, mode) {
            return None;
        }
    }

    // Bind event directories of every change named by an import batch so
    // `PrivilegeScope::bound_events` invalidates on any local mutation.
    let mut sorted_ids: Vec<&str> = imported_change_ids.iter().map(String::as_str).collect();
    sorted_ids.sort_unstable();
    sorted_ids.dedup();
    hasher.update((sorted_ids.len() as u64).to_le_bytes());
    for change_id in sorted_ids {
        hash_str(&mut hasher, b"ic", change_id);
        let dir = store.events_dir(change_id);
        let prefix = format!("ic/{change_id}");
        let (present, files) = scan_json_dir_with_paths(&dir, &prefix)?;
        hasher.update([u8::from(present)]);
        hasher.update((files.len() as u64).to_le_bytes());
        for (key, path, file) in &files {
            if !feed_scanned_file(&mut hasher, key, path, file, mode) {
                return None;
            }
        }
    }

    Some(hex::encode(hasher.finalize()))
}

pub(super) fn try_open_cached_read<'a>(store: &'a Store) -> Option<LedgerRead<'a>> {
    if !summary_dir_safe(&store.root) || std::env::var_os(READ_COUNTS_VAR).is_some() {
        return None;
    }
    let path = repo_inputs_path(store);
    let (bytes, cache_mtime) = open_cache_file_nofollow(&path)?;
    let cached: RepoInputsCache = serde_json::from_slice(&bytes).ok()?;
    if cached.version != CACHE_VERSION || cached.repository_id != store.repository_id {
        return None;
    }
    let expected_policy = store
        .operator_policy_path
        .as_deref()
        .and_then(Path::to_str)
        .map(str::to_owned);
    if cached.operator_policy_path != expected_policy {
        return None;
    }
    let mut mode = RepoInputsMode::Validate {
        cache_mtime,
        expected_racy: &cached.racy_hashes,
    };
    let actual_digest = compute_repo_inputs_digest(store, &cached.imported_change_ids, &mut mode)?;
    if actual_digest != cached.inputs_digest {
        return None;
    }

    let scope = Arc::new(cached.scope);
    let repository_events = Arc::new(cached.repository_events);
    let repo_writers: Vec<SessionWriter> = cached
        .repo_writers
        .into_iter()
        .map(|w| SessionWriter {
            harness: w.harness,
            session: w.session,
            created_at: w.created_at,
            model: w.model,
        })
        .collect();
    if store.shares_reads() {
        shared::with(&store.root, |memo| {
            if memo.import_batches.is_none() {
                memo.import_batches = Some(cached.batches.clone());
            }
            if memo.scope.is_none() {
                memo.scope = Some(Arc::clone(&scope));
            }
            if memo.orientation_repository_events.is_none() {
                memo.orientation_repository_events = Some(Arc::clone(&repository_events));
            }
            if memo.orientation_repository_writers.is_none() {
                memo.orientation_repository_writers = Some(repo_writers);
            }
            if !cached.has_gate_baselines && memo.repository_events.is_none() {
                memo.repository_events = Some(Arc::clone(&repository_events));
            }
        });
    }
    let scope_lock = std::sync::OnceLock::new();
    let _ = scope_lock.set(scope);
    let repo_events_lock = std::sync::OnceLock::new();
    let _ = repo_events_lock.set(repository_events);
    crate::perf::cache("repo_inputs_cache", true);
    Some(LedgerRead {
        store,
        batches: cached.batches,
        scope: scope_lock,
        rewrites: Default::default(),
        repository_events: repo_events_lock,
        landings: Default::default(),
        closed_cache: Default::default(),
    })
}

pub(super) fn write_repo_inputs(read: &LedgerRead<'_>) {
    if !summary_dir_safe(&read.store.root) || std::env::var_os(READ_COUNTS_VAR).is_some() {
        return;
    }
    let Ok(scope) = read.scope() else {
        return;
    };
    let Ok(repository_events) = read.repository_events() else {
        return;
    };
    crate::perf::cache("repo_inputs_cache", false);
    let mut imported_change_ids: Vec<String> = read
        .batches
        .iter()
        .map(|batch| batch.change_id.clone())
        .collect();
    imported_change_ids.sort();
    imported_change_ids.dedup();
    let now_secs = chrono::Utc::now().timestamp();
    let write_cutoff = (now_secs.saturating_sub(SUMMARY_RACY_WINDOW_SECS), 0i64);
    let mut mode = RepoInputsMode::Record {
        write_cutoff,
        racy_out: BTreeMap::new(),
    };
    let Some(inputs_digest) =
        compute_repo_inputs_digest(read.store, &imported_change_ids, &mut mode)
    else {
        return;
    };
    let racy_hashes = match mode {
        RepoInputsMode::Record { racy_out, .. } => racy_out,
        RepoInputsMode::Validate { .. } => BTreeMap::new(),
    };
    let mut has_gate_baselines = false;
    let mut filtered_repo_events = Vec::with_capacity(repository_events.len());
    for event in repository_events {
        if matches!(event.payload, Payload::GateBaselineRecorded { .. }) {
            has_gate_baselines = true;
        } else {
            filtered_repo_events.push(event.clone());
        }
    }
    let repo_writers = compact_writers(&SessionWriter::of(repository_events));
    let payload = RepoInputsCache {
        version: CACHE_VERSION,
        repository_id: read.store.repository_id.clone(),
        operator_policy_path: read
            .store
            .operator_policy_path
            .as_deref()
            .and_then(Path::to_str)
            .map(str::to_owned),
        inputs_digest,
        racy_hashes,
        imported_change_ids,
        batches: read.batches.clone(),
        scope: (**scope).clone(),
        repository_events: filtered_repo_events,
        has_gate_baselines,
        repo_writers,
    };
    let Ok(bytes) = serde_json::to_vec(&payload) else {
        return;
    };
    let dir = read.store.root.join("cache");
    if create_private_dir_all(&dir).is_err() || !summary_dir_safe(&read.store.root) {
        return;
    }
    let seq = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
    let staged = dir.join(format!(
        ".{REPO_INPUTS_FILENAME}.{}.{seq}.tmp",
        std::process::id()
    ));
    let wrote = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&staged)
        .and_then(|mut file| file.write_all(&bytes))
        .is_ok();
    if wrote {
        if fs::rename(&staged, repo_inputs_path(read.store)).is_err() {
            let _ = fs::remove_file(&staged);
        }
    } else {
        let _ = fs::remove_file(&staged);
    }
}

// -----------------------------------------------------------------------
// Packed closed-summary index (`.git/arc/cache/closed-summary-v1.json`)
// -----------------------------------------------------------------------

const SUMMARY_FILENAME: &str = "closed-summary-v1.json";
const SUMMARY_RACY_WINDOW_SECS: i64 = 2;

#[derive(Serialize, Deserialize)]
struct SummaryIndex {
    version: u32,
    shared_context_digest: String,
    entries: BTreeMap<String, SummaryEntry>,
}

#[derive(Serialize, Deserialize)]
struct SummaryEntry {
    overlay_digest: String,
    accepted_target: String,
    events_dir_present: bool,
    events_digest: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    racy_file_hashes: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    writers: Vec<CachedSessionWriter>,
    summary: crate::state::CachedClosedSummary,
}

fn summary_path(store: &Store) -> PathBuf {
    store.root.join("cache").join(SUMMARY_FILENAME)
}

fn summary_dir_safe(root: &Path) -> bool {
    not_symlink(root) && not_symlink(&root.join("cache"))
}

fn scanned_events_digest(dir_present: bool, files: &[ScannedEventFile]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"arc-closed-summary-events/1");
    hasher.update([u8::from(dir_present)]);
    hasher.update((files.len() as u64).to_le_bytes());
    for file in files {
        hash_str(&mut hasher, b"s", &file.stem);
        hasher.update(file.len.to_le_bytes());
        hasher.update(file.ino.to_le_bytes());
        hasher.update(file.mtime_sec.to_le_bytes());
        hasher.update(file.mtime_nsec.to_le_bytes());
        hasher.update(file.ctime_sec.to_le_bytes());
        hasher.update(file.ctime_nsec.to_le_bytes());
    }
    hex::encode(hasher.finalize())
}

fn compute_overlay_digest(read: &LedgerRead<'_>, change_id: &str) -> Option<String> {
    let landings = read.landings().ok()?;
    let derived = landings.derived_events(change_id);
    let has_batch = read
        .batches
        .iter()
        .any(|batch| batch.change_id == change_id);
    if !has_batch && derived.is_empty() {
        return Some(String::new());
    }
    let mut hasher = Sha256::new();
    hasher.update(b"arc-closed-summary-overlay/1");
    for batch in &read.batches {
        if batch.change_id == change_id {
            let encoded = serde_json::to_vec(&batch.events).ok()?;
            hasher.update(b"batch");
            hasher.update((encoded.len() as u64).to_le_bytes());
            hasher.update(&encoded);
        }
    }
    for event in &derived {
        let encoded = serde_json::to_vec(event).ok()?;
        hasher.update(b"derived");
        hasher.update((encoded.len() as u64).to_le_bytes());
        hasher.update(&encoded);
    }
    Some(hex::encode(hasher.finalize()))
}

/// Collapse one change's event writers per unique `(harness, session)`
/// while preserving exact `RecentSession::observe` semantics (newest
/// timestamp, latest known model, and every distinct recorded model)
/// across arbitrary replay orders.
pub(super) fn compact_writers(writers: &[SessionWriter]) -> Vec<CachedSessionWriter> {
    struct SessionTrack {
        last_model: Option<(chrono::DateTime<chrono::Utc>, String)>,
        distinct_models: BTreeMap<String, chrono::DateTime<chrono::Utc>>,
        max_ts: chrono::DateTime<chrono::Utc>,
        model_at_max: Option<String>,
    }
    let mut per_session: BTreeMap<(&str, &str), SessionTrack> = BTreeMap::new();
    for w in writers {
        let entry = per_session
            .entry((w.harness.as_str(), w.session.as_str()))
            .or_insert_with(|| SessionTrack {
                last_model: None,
                distinct_models: BTreeMap::new(),
                max_ts: w.created_at,
                model_at_max: None,
            });
        if let Some(model) = &w.model {
            if crate::coordinate::model_recorded(Some(model.as_str()), Some(&w.session)) {
                entry
                    .distinct_models
                    .entry(model.clone())
                    .and_modify(|ts| {
                        if w.created_at < *ts {
                            *ts = w.created_at;
                        }
                    })
                    .or_insert(w.created_at);
            }
        }
        if w.created_at >= entry.max_ts {
            entry.max_ts = w.created_at;
            if let Some(model) = &w.model {
                entry.model_at_max = Some(model.clone());
                entry.last_model = Some((w.created_at, model.clone()));
            } else if entry
                .last_model
                .as_ref()
                .is_some_and(|(ts, _)| *ts == w.created_at)
            {
                // Model already recorded at this exact timestamp.
            } else {
                entry.model_at_max = None;
            }
        } else if let Some(model) = &w.model {
            if entry
                .last_model
                .as_ref()
                .is_none_or(|(ts, _)| w.created_at >= *ts)
            {
                entry.last_model = Some((w.created_at, model.clone()));
            }
        }
    }
    let mut out = Vec::with_capacity(per_session.len());
    for ((harness, session), track) in per_session {
        let latest_emitted_model = track
            .model_at_max
            .as_deref()
            .or_else(|| track.last_model.as_ref().map(|(_, m)| m.as_str()));
        for (model, first_ts) in &track.distinct_models {
            if Some(model.as_str()) == latest_emitted_model {
                continue;
            }
            out.push(CachedSessionWriter {
                harness: harness.to_string(),
                session: session.to_string(),
                created_at: *first_ts,
                model: Some(model.clone()),
            });
        }
        if let Some(model) = track.model_at_max {
            out.push(CachedSessionWriter {
                harness: harness.to_string(),
                session: session.to_string(),
                created_at: track.max_ts,
                model: Some(model),
            });
        } else {
            if let Some((model_ts, model)) = track.last_model {
                out.push(CachedSessionWriter {
                    harness: harness.to_string(),
                    session: session.to_string(),
                    created_at: model_ts,
                    model: Some(model),
                });
            }
            out.push(CachedSessionWriter {
                harness: harness.to_string(),
                session: session.to_string(),
                created_at: track.max_ts,
                model: None,
            });
        }
    }
    out
}

fn summary_events_match(
    store: &Store,
    change_id: &str,
    entry: &SummaryEntry,
    cache_mtime: (i64, i64),
) -> bool {
    let Some((dir_present, actual)) = scan_event_dir(store, change_id) else {
        return false;
    };
    if dir_present != entry.events_dir_present {
        return false;
    }
    if scanned_events_digest(dir_present, &actual) != entry.events_digest {
        return false;
    }
    for act in &actual {
        if (act.mtime_sec, act.mtime_nsec) >= cache_mtime
            || (act.ctime_sec, act.ctime_nsec) >= cache_mtime
        {
            let Some(expected_sha) = entry.racy_file_hashes.get(&act.stem) else {
                return false;
            };
            let path = store
                .events_dir(change_id)
                .join(format!("{}.json", act.stem));
            let Ok(bytes) = fs::read(&path) else {
                return false;
            };
            if sha256_hex(&bytes) != *expected_sha {
                return false;
            }
        }
    }
    true
}

fn build_summary_entry(
    read: &LedgerRead<'_>,
    change_id: &str,
    state: &crate::state::ChangeState,
    write_cutoff: (i64, i64),
) -> Option<SummaryEntry> {
    let summary = crate::state::CachedClosedSummary::from_state(state)?;
    if ids::validate_id_component(change_id).is_err() {
        return None;
    }
    let events = read.held_events(change_id).ok();
    // Skip caching changes with VerificationBaseReused so cross-change reuse stays derived live.
    if let Some(events) = &events {
        if events
            .iter()
            .any(|event| matches!(event.payload, Payload::VerificationBaseReused { .. }))
        {
            return None;
        }
    }
    let overlay_digest = compute_overlay_digest(read, change_id)?;
    let (events_dir_present, scanned) = scan_event_dir(read.store, change_id)?;
    let events_digest = scanned_events_digest(events_dir_present, &scanned);
    let events_dir = read.store.events_dir(change_id);
    let mut racy_file_hashes = BTreeMap::new();
    for file in &scanned {
        if (file.mtime_sec, file.mtime_nsec) >= write_cutoff
            || (file.ctime_sec, file.ctime_nsec) >= write_cutoff
        {
            let path = events_dir.join(format!("{}.json", file.stem));
            let sha = if let Some(bytes) = shared::cached_file(&path) {
                sha256_hex(&bytes)
            } else if let Ok(bytes) = fs::read(&path) {
                sha256_hex(&bytes)
            } else {
                return None;
            };
            racy_file_hashes.insert(file.stem.clone(), sha);
        }
    }
    let writers = if let Some(w) = read.store.held_writers(change_id) {
        compact_writers(&w)
    } else if let Some(events) = &events {
        compact_writers(&SessionWriter::of(events))
    } else {
        return None;
    };
    Some(SummaryEntry {
        overlay_digest,
        accepted_target: crate::declarations::accepted_target(state).to_string(),
        events_dir_present,
        events_digest,
        racy_file_hashes,
        writers,
        summary,
    })
}

fn hydrate_summary_state(
    read: &LedgerRead<'_>,
    change_id: &str,
    entry: SummaryEntry,
) -> Option<(crate::state::ChangeState, Vec<SessionWriter>)> {
    let scope = read.scope().ok()?;
    let rewrites = read.rewrites_shared().ok()?;
    let landings = read.landings().ok()?;
    let budget_suspensions = read.closed_cache.budget_suspensions(read)?;
    let candidate_destinations = read.closed_cache.candidate_destinations(read)?;

    let mut state = entry.summary.into_state();
    state.review_clearance = read.store.review_clearance;
    if !budget_suspensions.is_empty() {
        state.budget_suspensions = budget_suspensions.to_vec();
    }
    state.privilege_scope = Some(Arc::clone(scope));
    if !rewrites.is_empty() {
        state.rewrites = Arc::clone(rewrites);
    }
    state.lands_with = landings.partners(change_id);
    state.cross_repo_lands_with = landings.cross_repo_partners(change_id);
    state.pending_landing = landings.pending(change_id).map(str::to_string);
    if state.debt.is_some() {
        state.settle_debt();
    }

    if candidate_destinations.contains(change_id) {
        let repository_events = read.repository_events().ok()?;
        let mut round_trip = std::mem::take(&mut state.round_trip);
        round_trip.join(
            &state,
            repository_events,
            &crate::custody::Custody::at(&read.store.root),
        );
        state.round_trip = round_trip;
    }

    let writers: Vec<SessionWriter> = entry
        .writers
        .into_iter()
        .map(|w| SessionWriter {
            harness: w.harness,
            session: w.session,
            created_at: w.created_at,
            model: w.model,
        })
        .collect();
    Some((state, writers))
}

fn write_summary_index(store: &Store, index: &SummaryIndex) {
    if !summary_dir_safe(&store.root) {
        return;
    }
    let Ok(bytes) = serde_json::to_vec(index) else {
        return;
    };
    let dir = store.root.join("cache");
    if create_private_dir_all(&dir).is_err() || !summary_dir_safe(&store.root) {
        return;
    }
    let seq = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
    let staged = dir.join(format!(
        ".{SUMMARY_FILENAME}.{}.{seq}.tmp",
        std::process::id()
    ));
    let wrote = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&staged)
        .and_then(|mut file| file.write_all(&bytes))
        .is_ok();
    if wrote {
        if fs::rename(&staged, summary_path(store)).is_err() {
            let _ = fs::remove_file(&staged);
        }
    } else {
        let _ = fs::remove_file(&staged);
    }
}

pub(super) struct PreloadedSummaryIndex {
    index: SummaryIndex,
    mtime: (i64, i64),
}

/// Read and deserialize `.git/arc/cache/closed-summary-v1.json` without
/// validating its context digest yet, so parsing can overlap with
/// `try_open_cached_read`.
pub(super) fn preload_summary_index(store: &Store) -> Option<PreloadedSummaryIndex> {
    if !summary_dir_safe(&store.root) {
        return None;
    }
    let path = summary_path(store);
    let (bytes, mtime) = open_cache_file_nofollow(&path)?;
    let index: SummaryIndex = serde_json::from_slice(&bytes).ok()?;
    if index.version != CACHE_VERSION {
        return None;
    }
    Some(PreloadedSummaryIndex { index, mtime })
}

/// Read orientation-ready states for every change in `change_ids`, serving
/// validated closed changes from `.git/arc/cache/closed-summary-v1.json`
/// and falling back per-change to `read.reduce(id)` for open, new, or
/// invalidated changes.
pub(super) fn read_orientation_states(
    read: &LedgerRead<'_>,
    change_ids: &[String],
    preloaded: Option<PreloadedSummaryIndex>,
    persist: bool,
) -> Vec<Result<crate::state::ChangeState>> {
    let dir_safe = summary_dir_safe(&read.store.root);
    // Pre-warm shared read inputs once before fanning out across threads.
    let _ = read.scope();
    let _ = read.rewrites();
    let _ = read.landings();
    let shared_context = read.closed_cache.shared_context(read).map(str::to_owned);

    let loaded_index: Option<(SummaryIndex, (i64, i64))> = if dir_safe {
        shared_context.as_deref().and_then(|expected_ctx| {
            let candidate = preloaded.or_else(|| preload_summary_index(read.store))?;
            if candidate.index.shared_context_digest != expected_ctx {
                return None;
            }
            Some((candidate.index, candidate.mtime))
        })
    } else {
        None
    };

    let mut loaded_entries: BTreeMap<String, SummaryEntry> = BTreeMap::new();
    let mut cache_mtime = (0i64, 0i64);
    let had_index = if let Some((index, mtime)) = loaded_index {
        loaded_entries = index.entries;
        cache_mtime = mtime;
        true
    } else {
        false
    };

    // Partition `loaded_entries` into per-change slots aligned with
    // `change_ids` so worker threads can validate and hydrate in parallel
    // without copying or locking a shared map.
    let mut entry_slots: Vec<Option<SummaryEntry>> = change_ids
        .iter()
        .map(|id| loaded_entries.remove(id))
        .collect();
    let had_removed_keys = !loaded_entries.is_empty();

    // Check target ladders once per distinct target before parallel fanout.
    if let Some(git_dir) = read.store.review_context_git_dir() {
        let targets: BTreeSet<&str> = entry_slots
            .iter()
            .flatten()
            .map(|entry| entry.accepted_target.as_str())
            .collect();
        for target in targets {
            let _ = read
                .closed_cache
                .accepted_target_has_no_ladder(git_dir, target);
        }
    }

    let now_secs = chrono::Utc::now().timestamp();
    let write_cutoff = (now_secs.saturating_sub(SUMMARY_RACY_WINDOW_SECS), 0i64);

    struct HitMeta {
        overlay_digest: String,
        accepted_target: String,
        events_dir_present: bool,
        events_digest: String,
        racy_file_hashes: BTreeMap<String, String>,
        writers: Vec<CachedSessionWriter>,
    }

    enum Outcome {
        Hit(Box<crate::state::ChangeState>, Vec<SessionWriter>, HitMeta),
        Reduced(
            Box<Result<crate::state::ChangeState>>,
            Option<Box<SummaryEntry>>,
        ),
        Held(Box<crate::state::ChangeState>),
    }

    let process_one = |change_id: &str, candidate: Option<SummaryEntry>| -> Outcome {
        if let Some(held) = read.store.held_state(change_id) {
            crate::perf::cache("change_states", true);
            return Outcome::Held(Box::new(held.as_ref().clone()));
        }
        crate::perf::cache("change_states", false);
        if let Some(entry) = candidate {
            let ladder_ok = read.store.review_context_git_dir().is_none_or(|git_dir| {
                read.closed_cache
                    .accepted_target_has_no_ladder(git_dir, &entry.accepted_target)
            });
            let overlay_ok = compute_overlay_digest(read, change_id)
                .is_some_and(|digest| digest == entry.overlay_digest);
            if ladder_ok
                && overlay_ok
                && summary_events_match(read.store, change_id, &entry, cache_mtime)
            {
                let meta = HitMeta {
                    overlay_digest: entry.overlay_digest.clone(),
                    accepted_target: entry.accepted_target.clone(),
                    events_dir_present: entry.events_dir_present,
                    events_digest: entry.events_digest.clone(),
                    racy_file_hashes: entry.racy_file_hashes.clone(),
                    writers: entry.writers.clone(),
                };
                if let Some((state, writers)) = hydrate_summary_state(read, change_id, entry) {
                    crate::perf::cache("closed_change_states", true);
                    crate::perf::cache("closed_summary_index", true);
                    return Outcome::Hit(Box::new(state), writers, meta);
                }
            }
        }
        if had_index {
            crate::perf::cache("closed_summary_index", false);
        }
        let reduced = read.reduce_with_cache(change_id, persist);
        let new_entry = if persist {
            reduced
                .as_ref()
                .ok()
                .filter(|state| state.is_closed())
                .and_then(|state| build_summary_entry(read, change_id, state, write_cutoff))
                .map(Box::new)
        } else {
            None
        };
        Outcome::Reduced(Box::new(reduced), new_entry)
    };

    const CHANGES_PER_THREAD: usize = 64;
    let workers = std::thread::available_parallelism()
        .map_or(1, |count| count.get())
        .min(8)
        .min(change_ids.len() / CHANGES_PER_THREAD);

    let outcomes: Vec<Outcome> = if workers <= 1 {
        change_ids
            .iter()
            .zip(entry_slots)
            .map(|(id, slot)| process_one(id, slot))
            .collect()
    } else {
        let slots: Vec<Mutex<Option<SummaryEntry>>> =
            entry_slots.drain(..).map(Mutex::new).collect();
        let results: Vec<Mutex<Option<Outcome>>> =
            change_ids.iter().map(|_| Mutex::new(None)).collect();
        let next = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| loop {
                    let at = next.fetch_add(1, Ordering::Relaxed);
                    let Some(change_id) = change_ids.get(at) else {
                        break;
                    };
                    let candidate = slots[at]
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .take();
                    let outcome = process_one(change_id, candidate);
                    *results[at]
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(outcome);
                });
            }
        });
        results
            .into_iter()
            .map(|slot| {
                slot.into_inner()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .expect("every change is processed")
            })
            .collect()
    };

    let mut dirty = !had_index || had_removed_keys;
    let mut states_out = Vec::with_capacity(change_ids.len());
    let mut hit_metas: Vec<(usize, HitMeta)> = Vec::new();
    let mut hit_writers: Vec<(String, Vec<SessionWriter>)> = Vec::new();
    let mut hit_openings: Vec<(String, String)> = Vec::new();
    let mut new_entries: BTreeMap<String, SummaryEntry> = BTreeMap::new();
    for (idx, (change_id, outcome)) in change_ids.iter().zip(outcomes).enumerate() {
        match outcome {
            Outcome::Hit(state, writers, meta) => {
                if !state.review_round_origin.0.is_empty() {
                    hit_openings.push((change_id.clone(), state.review_round_origin.0.clone()));
                }
                hit_writers.push((change_id.clone(), writers));
                hit_metas.push((idx, meta));
                states_out.push(Ok(*state));
            }
            Outcome::Reduced(res, maybe_entry) => {
                if let Some(entry) = maybe_entry {
                    dirty = true;
                    new_entries.insert(change_id.clone(), *entry);
                } else if res.as_ref().as_ref().is_ok_and(|s| s.is_closed()) {
                    dirty = true;
                }
                states_out.push(*res);
            }
            Outcome::Held(state) => {
                if state.is_closed() {
                    if let Some(entry) = build_summary_entry(read, change_id, &state, write_cutoff)
                    {
                        new_entries.insert(change_id.clone(), entry);
                    }
                }
                states_out.push(Ok(*state));
            }
        }
    }
    if !hit_openings.is_empty() {
        let mut openings = OPENING_IDS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (change_id, opening_id) in hit_openings {
            openings.insert((read.store.root.clone(), change_id), opening_id);
        }
    }
    if !hit_writers.is_empty() && read.store.shares_reads() {
        shared::with(&read.store.root, |memo| {
            for (change_id, writers) in hit_writers {
                memo.change_writers.entry(change_id).or_insert(writers);
            }
        });
    }

    if persist && dirty && dir_safe {
        for (idx, meta) in hit_metas {
            if let Ok(state) = &states_out[idx] {
                if let Some(summary) = crate::state::CachedClosedSummary::from_state(state) {
                    let change_id = &change_ids[idx];
                    new_entries.insert(
                        change_id.clone(),
                        SummaryEntry {
                            overlay_digest: meta.overlay_digest,
                            accepted_target: meta.accepted_target,
                            events_dir_present: meta.events_dir_present,
                            events_digest: meta.events_digest,
                            racy_file_hashes: meta.racy_file_hashes,
                            writers: meta.writers,
                            summary,
                        },
                    );
                }
            }
        }
        if !new_entries.is_empty() {
            if let Some(shared_context_digest) = shared_context {
                write_summary_index(
                    read.store,
                    &SummaryIndex {
                        version: CACHE_VERSION,
                        shared_context_digest,
                        entries: new_entries,
                    },
                );
            }
        }
    }

    states_out
}
