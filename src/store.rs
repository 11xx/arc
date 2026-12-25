use crate::gitio;
use crate::ids;
use crate::import_authorization::PrivilegeScope;
use crate::model::{ActorSource, Event, Payload};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

// A known opening ID locates an immutable event directly when the directory
// becomes unlistable. The event bytes are still validated before any append.
static OPENING_IDS: std::sync::Mutex<BTreeMap<(PathBuf, String), String>> =
    std::sync::Mutex::new(BTreeMap::new());

#[cfg(test)]
thread_local! {
    static EVENT_ID_CANDIDATE: std::cell::Cell<Option<ulid::Ulid>> = const { std::cell::Cell::new(None) };
    static LOCAL_PUBLICATION_PAUSE: std::cell::RefCell<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>> = const { std::cell::RefCell::new(None) };
    /// Called each time a lock wait on this thread finds its lock held.
    static LOCK_CONTENTION: std::cell::RefCell<Option<Box<dyn Fn()>>> = const { std::cell::RefCell::new(None) };
}

// Candidate payload variants and wire names share one format barrier.
macro_rules! candidate_format_barrier {
    ($($variant:ident => $wire:literal),+ $(,)?) => {
        fn is_candidate_payload(payload: &Payload) -> bool {
            matches!(payload, $(Payload::$variant { .. })|+)
        }

        #[cfg(test)]
        fn is_candidate_event_type(event_type: &str) -> bool {
            matches!(event_type, $($wire)|+)
        }
    };
}

candidate_format_barrier! {
    CandidateRegistered => "candidate-registered",
    CandidateJudged => "candidate-judged",
    CandidateRetired => "candidate-retired",
    CandidateEvidenceReceived => "candidate-evidence-received",
    CandidateVerified => "candidate-verified",
    CandidateSelected => "candidate-selected",
    CandidatePromoted => "candidate-promoted",
}

/// Persisted state for an interrupted guarded stacked rebase (`arc rebase --parent`).
///
/// Stored per change under `rebase-intents/<change_id>.json` so `arc rebase --continue`
/// and `arc rebase --abort` verify pinned parent/child identities and record exact
/// commit mappings without relying on ambient Git state alone.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct StackedRebaseState {
    pub version: u32,
    pub change_id: String,
    pub branch: String,
    pub worktree: String,
    pub target_branch: String,
    pub parent_change_id: String,
    pub parent_branch: String,
    pub parent_rev: String,
    pub previous_base: String,
    pub old_head: String,
    /// Linear commits in `previous_base..old_head`, oldest first.
    pub old_commits: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replay_of_patchset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_contributors: Option<Vec<String>>,
    pub started_at: chrono::DateTime<chrono::Utc>,
    /// Verified old -> new commit pairs captured from Git's rebase state across steps.
    #[serde(default)]
    pub captured_mapping: BTreeMap<String, String>,
    /// Patchset ID recorded if completion was interrupted before finishing history rewrite.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_patchset_id: Option<String>,
    /// Completed branch head recorded once Git replay finished before ledger cleanup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_head: Option<String>,
}

impl StackedRebaseState {
    pub const VERSION: u32 = 1;
}

/// How long a ledger, journal or publication lock is waited for. Worktrees
/// share one ledger, so a sibling's short critical section is routine, and on
/// a loaded machine it can outlast a second. A holder past this budget is
/// stuck or is an arc re-entered beneath its own lock, and is refused.
pub(crate) const LOCK_TIMEOUT: Duration = Duration::from_secs(15);
/// The target lock is legitimately held across a real merge, so waiters get a
/// budget sized to an integration rather than to a state append. The
/// replica-state lock an integration holds around that wait shares it.
pub(crate) const TARGET_LOCK_TIMEOUT: Duration = Duration::from_secs(30);
/// A wait longer than this is announced on stderr, naming the lock.
const LOCK_NOTICE_AFTER: Duration = Duration::from_secs(1);
/// The lock a writer holds to issue and publish an event ID.
const EVENT_IDS_LOCK: &str = "event-ids.lock";
const LOCK_RETRY: Duration = Duration::from_millis(10);

#[derive(Clone, Copy)]
pub(crate) enum LockMode {
    Exclusive,
    Shared,
}

/// Wait up to `timeout` for `file`, the lock at `path`, announcing a wait
/// that outlasts `LOCK_NOTICE_AFTER` and refusing past the budget with the
/// lock's name and a request to retry. Every acquisition discards held Git
/// answers because a previous holder may have moved refs before releasing it.
pub(crate) fn wait_for_lock(
    file: &File,
    path: &Path,
    description: &str,
    timeout: Duration,
    mode: LockMode,
) -> Result<()> {
    #[cfg(debug_assertions)]
    let timeout = std::env::var("ARC_TEST_LOCK_BUDGET_MS")
        .ok()
        .and_then(|value| value.parse().ok())
        .map_or(timeout, Duration::from_millis);
    // Only the debug-build test pause moves the start.
    #[cfg_attr(not(debug_assertions), allow(unused_mut))]
    let mut started = Instant::now();
    let mut contended = false;
    let mut announced = false;
    loop {
        let attempt = match mode {
            LockMode::Exclusive => file.try_lock(),
            LockMode::Shared => file.try_lock_shared(),
        };
        match attempt {
            Ok(()) => {
                gitio::forget_answers();
                return Ok(());
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                let first = !std::mem::replace(&mut contended, true);
                #[cfg(test)]
                LOCK_CONTENTION.with_borrow(|report| report.as_ref().map(|report| report()));
                // A test pauses here, once the lock is known to be held,
                // and the pause does not count against the timeout.
                #[cfg(not(debug_assertions))]
                let _ = first;
                #[cfg(debug_assertions)]
                if first {
                    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
                    crate::import_authorization::test_rendezvous(&format!("{stem}-contended"))?;
                    started = Instant::now();
                }
                let waited = started.elapsed();
                if waited >= timeout {
                    bail!(
                        "{description} lock {} is busy after {}s; another process holds it; \
                         retry the command",
                        path.display(),
                        timeout.as_secs_f32()
                    );
                }
                if waited >= LOCK_NOTICE_AFTER && !std::mem::replace(&mut announced, true) {
                    eprintln!(
                        "waiting for {description} lock {}, held by another process (up to {}s)",
                        path.display(),
                        timeout.as_secs_f32()
                    );
                }
                thread::sleep(LOCK_RETRY);
            }
            Err(std::fs::TryLockError::Error(error)) => {
                return Err(error)
                    .with_context(|| format!("cannot lock {description} {}", path.display()));
            }
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct StoreConfig {
    schema_version: u32,
    repository_id: String,
    created_at: chrono::DateTime<chrono::Utc>,
}

/// Presence state of the change ledger for one working directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum LedgerPresence {
    /// Not inside a Git repository (and no `ARC_DATA_DIR` override is set).
    NoRepository,
    /// Repository (or override) resolved, but no initialized ledger exists yet.
    Absent,
    /// Initialized ledger exists and is readable, with zero changes.
    Empty,
    /// Initialized ledger exists and is readable, with at least one change.
    Present,
    /// Repository discovery, configuration, or ledger reading failed.
    Unreadable,
}

/// Read-only presence report for a directory's change ledger.
#[derive(Debug, Clone)]
pub struct LedgerStatus {
    pub state: LedgerPresence,
    pub ledger_exists: Option<bool>,
    pub ledger_root: Option<PathBuf>,
    pub repository_id: Option<String>,
    pub change_count: Option<usize>,
    pub cause: Option<String>,
}

/// Scope that owns one ledger event record.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum EventScope {
    Repository,
    Change(String),
}

impl EventScope {
    pub fn label(&self) -> String {
        match self {
            Self::Repository => "repository".to_string(),
            Self::Change(change_id) => format!("change {change_id}"),
        }
    }
}

/// One raw ledger event resolved by exact event ID without state reduction.
#[derive(Debug, Clone)]
pub struct RawEventRecord {
    pub scope: EventScope,
    pub event_id: String,
    pub event: serde_json::Value,
}

/// Outcome of resolving one exact event ID across raw ledger records.
#[derive(Debug)]
pub enum EventLookup {
    Found(RawEventRecord),
    Missing { searched: String },
    Ambiguous { matches: Vec<EventScope> },
    Unreadable { errors: Vec<String> },
}

/// Distinguish an actual non-repository directory from one whose Git metadata
/// could not be read, using the same `GIT_CEILING_DIRECTORIES` scope as Git.
fn check_git_markers(cwd: &Path, error: anyhow::Error) -> Result<()> {
    let limits = std::env::var_os("GIT_CEILING_DIRECTORIES").unwrap_or_default();
    let ceilings: Vec<_> = std::env::split_paths(&limits)
        .filter(|path| path.is_absolute())
        .map(|path| crate::config::resolved(&path))
        .collect();
    let resolved_cwd = crate::config::resolved(cwd);
    for ancestor in resolved_cwd.ancestors() {
        if ancestor != resolved_cwd && ceilings.iter().any(|limit| limit == ancestor) {
            break;
        }
        let marker = ancestor.join(".git");
        match marker.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                return Err(e).with_context(|| format!("cannot inspect {}", marker.display()));
            }
            Ok(_) => {
                return Err(error).with_context(|| {
                    format!("cannot resolve Git metadata at {}", marker.display())
                });
            }
        }
    }
    Ok(())
}

/// Verify that a ledger root lacking `config.json` is genuinely absent or an
/// empty readable directory rather than a broken symlink, file, or unreadable
/// directory.
fn check_absent_root(root: &Path) -> Result<()> {
    match fs::symlink_metadata(root) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("cannot inspect {}", root.display())),
        Ok(_) => {
            let meta =
                fs::metadata(root).with_context(|| format!("cannot inspect {}", root.display()))?;
            if !meta.is_dir() {
                bail!("ledger root {} is not a directory", root.display());
            }
            fs::read_dir(root).with_context(|| format!("cannot read {}", root.display()))?;
            Ok(())
        }
    }
}

fn validate_raw_event_record(
    scope: &EventScope,
    event_id: &str,
    value: &serde_json::Value,
) -> std::result::Result<(), String> {
    if !value.is_object() {
        return Err("event record is not a JSON object".to_string());
    }
    match value.get("event_id").and_then(serde_json::Value::as_str) {
        Some(recorded) if recorded == event_id => {}
        Some(recorded) => {
            return Err(format!(
                "recorded event_id {recorded:?} does not match {event_id:?}"
            ));
        }
        None => return Err("event record has no string event_id".to_string()),
    }
    let expected_change_id = match scope {
        EventScope::Repository => Store::REPOSITORY_SCOPE,
        EventScope::Change(change_id) => change_id.as_str(),
    };
    match value.get("change_id").and_then(serde_json::Value::as_str) {
        Some(recorded) if recorded == expected_change_id => Ok(()),
        Some(recorded) => Err(format!(
            "recorded change_id {recorded:?} does not match expected scope {expected_change_id:?}"
        )),
        None => Err("event record has no string change_id".to_string()),
    }
}

/// Every change's state in a ledger, either borrowed from the process-wide
/// shared map or owned for an unshared read.
pub(crate) enum AllStates {
    Shared(Arc<BTreeMap<String, crate::state::ChangeState>>),
    Owned(Vec<crate::state::ChangeState>),
}

impl AllStates {
    pub(crate) fn iter(&self) -> impl Iterator<Item = &crate::state::ChangeState> {
        let (shared, owned) = match self {
            Self::Shared(map) => (Some(map.values()), None),
            Self::Owned(vec) => (None, Some(vec.iter())),
        };
        shared
            .into_iter()
            .flatten()
            .chain(owned.into_iter().flatten())
    }

    pub(crate) fn into_vec(self) -> Vec<crate::state::ChangeState> {
        match self {
            Self::Shared(map) => map.values().cloned().collect(),
            Self::Owned(vec) => vec,
        }
    }
}

/// The machine-local operational store: one directory of append-only
/// event files per change, shared by every worktree of the repository.
pub struct Store {
    pub operator_policy_path: Option<PathBuf>,
    pub root: PathBuf,
    pub repository_id: String,
    /// Whether this repository requires every writer to declare itself, read
    /// once from the invoking checkout when the store was opened. This guard
    /// covers repository-wide events that have no change target; integration
    /// also checks the change target's policy before merging.
    ///
    /// Reading it per append would let a command's own merge change the rule
    /// it is being judged by: `integrate` can bring in a commit that enables
    /// the policy, and the closure event would then be refused by a rule that
    /// did not exist when the merge was authorised.
    pub require_declared_actor: bool,
    /// Files that enabled the declared-actor requirement.
    pub require_declared_actor_sources: Vec<String>,
    /// What a read must show to clear review, read once when the store was
    /// opened and applied to every change this handle projects. Discharge is
    /// a projection, so it follows the policy in force at the read.
    pub review_clearance: crate::policy::ReviewClearance,
    /// Opened for reading only: the append policy was never parsed, so this
    /// handle refuses every append.
    pub read_only: bool,
}

/// A change's state as a process holds it: inside its ledger's readable
/// states, or by itself.
enum HeldState {
    InMap(Arc<BTreeMap<String, crate::state::ChangeState>>, String),
    Alone(Arc<crate::state::ChangeState>),
}

impl AsRef<crate::state::ChangeState> for HeldState {
    fn as_ref(&self) -> &crate::state::ChangeState {
        match self {
            Self::InMap(states, change_id) => &states[change_id],
            Self::Alone(state) => state,
        }
    }
}

/// A ledger's readable change states, and the warning naming each change
/// that could not be read.
pub(crate) type ReadableStates = (
    Arc<BTreeMap<String, crate::state::ChangeState>>,
    Arc<Vec<String>>,
);

/// One read of the ledger. Import batches, repository events, rewrites and the
/// privilege scope are each loaded or derived at most once, the first time the
/// read needs them, and shared by every change it reads. A read of N changes
/// then costs N changes' events, not N times the ledger.
///
/// The handle describes the ledger as it stood when it was opened: a reader
/// that writes opens a new one afterwards.
pub struct LedgerRead<'a> {
    store: &'a Store,
    batches: Vec<ImportBatch>,
    scope: std::sync::OnceLock<Arc<PrivilegeScope>>,
    rewrites: std::sync::OnceLock<Arc<crate::rewrite::RewriteMap>>,
    repository_events: std::sync::OnceLock<Arc<Vec<Event>>>,
    landings: std::sync::OnceLock<crate::landing::Landings>,
    closed_cache: closed_cache::ReadMemo,
}

impl LedgerRead<'_> {
    pub fn change_ids(&self) -> Result<Vec<String>> {
        self.store.list_change_ids_in(&self.batches)
    }

    pub fn events(&self, change_id: &str) -> Result<Vec<Event>> {
        self.store.load_events_in(change_id, &self.batches)
    }

    /// `events`, shared rather than copied.
    pub(crate) fn held_events(&self, change_id: &str) -> Result<Arc<Vec<Event>>> {
        self.store.change_events(change_id, &self.batches)
    }

    /// A change's events with those its completed landings derive for it, in
    /// ID order: what a reader of integration events reads.
    pub fn events_with_landings(&self, change_id: &str) -> Result<Vec<Event>> {
        let events = self.events(change_id)?;
        let derived = self.landings()?.derived_events(change_id);
        Ok(crate::landing::with_derived(&events, derived))
    }

    pub fn rewrites(&self) -> Result<&crate::rewrite::RewriteMap> {
        Ok(self.rewrites_shared()?.as_ref())
    }

    pub(crate) fn rewrites_shared(&self) -> Result<&Arc<crate::rewrite::RewriteMap>> {
        if let Some(held) = self.rewrites.get() {
            return Ok(held);
        }
        let loaded = Arc::new(
            self.load_rewrites()
                .context("cannot read the recorded history rewrites; `arc doctor` reports which")?,
        );
        Ok(self.rewrites.get_or_init(|| loaded))
    }

    /// Resolve against the same import batches as the repository events.
    pub(crate) fn load_rewrites(&self) -> Result<crate::rewrite::RewriteMap> {
        let events = self.repository_events()?;
        if !events.iter().any(|event| {
            matches!(
                event.payload,
                Payload::HistoryRewritten { .. } | Payload::HistoryRewriteWithdrawn { .. }
            )
        }) {
            return Ok(crate::rewrite::RewriteMap::default());
        }
        crate::rewrite::RewriteMap::admitted(events, self.scope()?)
    }

    /// The landings the repository events record, gathered once per read.
    pub(crate) fn landings(&self) -> Result<&crate::landing::Landings> {
        if let Some(held) = self.landings.get() {
            return Ok(held);
        }
        let gathered = crate::landing::Landings::from_events(self.repository_events()?);
        Ok(self.landings.get_or_init(|| gathered))
    }

    pub(crate) fn repository_events(&self) -> Result<&[Event]> {
        if let Some(held) = self.repository_events.get() {
            return Ok(held);
        }
        let loaded = self
            .store
            .shared_repository_events(|| self.store.raw_repository_events_in(&self.batches))?;
        Ok(self.repository_events.get_or_init(|| loaded))
    }

    /// The scope, derived when first asked for. A read that never asks, as one
    /// over an empty ledger does not, never derives it, and one that cannot
    /// derive it fails at each change that asks.
    pub fn scope(&self) -> Result<&Arc<PrivilegeScope>> {
        if let Some(held) = self.scope.get() {
            return Ok(held);
        }
        let derived = self.store.privilege_scope_over(&self.batches)?;
        Ok(self.scope.get_or_init(|| derived))
    }

    /// A change's events reduced under this read's rewrites and scope.
    pub fn project(&self, events: &[Event]) -> Result<crate::state::ChangeState> {
        self.project_with_shared_rewrites(events, self.rewrites_shared()?)
    }

    /// Reduce held events under a supplied map, sharing this read's repository facts.
    pub(crate) fn project_with_shared_rewrites(
        &self,
        events: &[Event],
        rewrites: &Arc<crate::rewrite::RewriteMap>,
    ) -> Result<crate::state::ChangeState> {
        self.store.project_state_with_shared_rewrites(
            self.scope()?,
            events,
            rewrites,
            self.repository_events()?,
            self.landings()?,
        )
    }

    pub fn state(&self, change_id: &str) -> Result<crate::state::ChangeState> {
        self.store
            .shared_state(change_id, || self.reduce(change_id))
    }

    /// Each change's state for a whole-ledger read, which holds the result
    /// itself: a state the process already holds is copied from it, and the
    /// rest are reduced without a second, per-change copy.
    fn states_held_once(&self, change_ids: &[String]) -> Vec<Result<crate::state::ChangeState>> {
        self.states_with(change_ids, |change_id| {
            if let Some(held) = self.store.held_state(change_id) {
                crate::perf::cache("change_states", true);
                return Ok(held.as_ref().clone());
            }
            crate::perf::cache("change_states", false);
            self.reduce(change_id)
        })
    }

    /// One change's state reduced from its events, shared with nobody.
    fn reduce(&self, change_id: &str) -> Result<crate::state::ChangeState> {
        self.reduce_with_cache(change_id, true)
    }

    fn reduce_with_cache(
        &self,
        change_id: &str,
        persist: bool,
    ) -> Result<crate::state::ChangeState> {
        let mut stale_cache = false;
        if let Some(cached) = self.try_read_closed_cache(change_id, &mut stale_cache) {
            return Ok(cached);
        }
        let events = self.held_events(change_id)?;
        let writers = SessionWriter::of(&events);
        self.store.hold_writers(change_id, || writers.clone());
        self.rewrites()?;
        let state = self.project(&events)?;
        if state.is_closed() {
            crate::perf::cache("closed_change_states", false);
            if persist {
                let has_base_reuse = events
                    .iter()
                    .any(|event| matches!(event.payload, Payload::VerificationBaseReused { .. }));
                if !has_base_reuse {
                    if !self.write_closed_cache(change_id, &state, &writers) && stale_cache {
                        closed_cache::remove_stale(self.store, change_id);
                    }
                } else if stale_cache {
                    closed_cache::remove_stale(self.store, change_id);
                }
            }
        } else if persist && stale_cache {
            closed_cache::remove_stale(self.store, change_id);
        }
        Ok(state)
    }

    fn try_read_closed_cache(
        &self,
        change_id: &str,
        stale_cache: &mut bool,
    ) -> Option<crate::state::ChangeState> {
        closed_cache::read(self, change_id, stale_cache)
    }

    fn write_closed_cache(
        &self,
        change_id: &str,
        state: &crate::state::ChangeState,
        writers: &[SessionWriter],
    ) -> bool {
        closed_cache::write(self, change_id, state, writers)
    }

    /// What `state` answers for each change, in the order given. A ledger
    /// with enough changes to share is read on several threads, after the
    /// inputs every change shares are loaded once.
    fn states_with(
        &self,
        change_ids: &[String],
        state: impl Fn(&str) -> Result<crate::state::ChangeState> + Sync,
    ) -> Vec<Result<crate::state::ChangeState>> {
        const CHANGES_PER_THREAD: usize = 64;
        let workers = std::thread::available_parallelism()
            .map_or(1, |count| count.get())
            .min(change_ids.len() / CHANGES_PER_THREAD);
        if workers <= 1 {
            return change_ids.iter().map(|id| state(id)).collect();
        }
        // A scope that cannot be derived fails each change that asks, as it
        // does read one at a time.
        let _ = self.scope();
        let _ = self.rewrites();
        let _ = self.landings();
        let next = std::sync::atomic::AtomicUsize::new(0);
        let states: Vec<std::sync::Mutex<Option<Result<crate::state::ChangeState>>>> =
            change_ids.iter().map(|_| Default::default()).collect();
        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| loop {
                    let at = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(change_id) = change_ids.get(at) else {
                        break;
                    };
                    let state = state(change_id);
                    *states[at]
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(state);
                });
            }
        });
        states
            .into_iter()
            .map(|state| {
                state
                    .into_inner()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .expect("every change is read")
            })
            .collect()
    }

    /// The session behind each of a change's events, in event order. While
    /// the process shares reads they come from the read that reduced the
    /// change, so its events are typed once.
    pub fn writers(&self, change_id: &str) -> Result<Vec<SessionWriter>> {
        if let Some(held) = self.store.held_writers(change_id) {
            return Ok(held);
        }
        let writers = SessionWriter::of(&self.held_events(change_id)?);
        self.store.hold_writers(change_id, || writers.clone());
        Ok(writers)
    }
}

/// The session that wrote one event: its harness and session, when it wrote
/// it, and the model it recorded.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionWriter {
    pub harness: String,
    pub session: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub model: Option<String>,
}

impl SessionWriter {
    /// The writer of each event that names both a harness and a session.
    pub fn of(events: &[Event]) -> Vec<Self> {
        events
            .iter()
            .filter_map(|event| {
                Some(Self {
                    harness: event.harness.clone()?,
                    session: event.session.clone()?,
                    created_at: event.created_at,
                    model: event.model.clone(),
                })
            })
            .collect()
    }
}

/// A process-scoped transition guard. The lock file is intentionally
/// persistent: the OS releases the advisory lock when this handle is dropped
/// or the process exits, so a crash cannot leave a stale ownership marker.
pub struct TransitionLock(File);

/// A local fact without an issued identity. Only publication or a durable
/// provisional intent can assign its event ID.
pub(crate) struct LocalEvent(Event);

impl LocalEvent {
    pub(crate) fn draft(event: Event) -> Self {
        Self(event)
    }

    /// A speculative replay places the draft after the held history without
    /// issuing an identity or recording anything.
    pub(crate) fn preview_after(&self, events: &[Event]) -> Result<Event> {
        let mut preview = self.0.clone();
        let latest = events.iter().map(|event| event.event_id.as_str()).max();
        preview.event_id = match latest {
            Some(id) => ids::after_floor(ulid::Ulid::new(), id.parse::<ulid::Ulid>()?)
                .context("no event ID remains for a speculative replay")?
                .to_string(),
            None => ulid::Ulid::new().to_string(),
        };
        Ok(preview)
    }

    pub(crate) fn into_event(self) -> Event {
        self.0
    }
}

impl std::ops::Deref for LocalEvent {
    type Target = Event;
    fn deref(&self) -> &Event {
        &self.0
    }
}

impl std::ops::DerefMut for LocalEvent {
    fn deref_mut(&mut self) -> &mut Event {
        &mut self.0
    }
}

impl Drop for TransitionLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportBatch {
    pub schema: String,
    pub change_id: String,
    pub events: Vec<serde_json::Value>,
    pub repository_events: Vec<serde_json::Value>,
    pub authorization: Option<crate::import_authorization::ImportAuthorization>,
}

/// Ledger history shared across every store handle in a process. A command
/// that renders once enables `share_reads` at start; a follower invalidates
/// held history before each fresh observation. Each event file, import batch,
/// repository event, privilege scope, change state and writer, aggregate state
/// and replica event is read once per observation. A ledger write forgets
/// everything shared, and a failed read is never held.
mod shared {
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
}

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
fn event_file_value(path: &Path) -> Result<serde_json::Value> {
    let bytes = read_ledger_file(path)?;
    let _phase = crate::perf::phase("decode");
    crate::perf::ledger(crate::perf::namespace_of(path), "decoded", 1);
    serde_json::from_slice(&bytes)
        .with_context(|| format!("malformed event file {}", path.display()))
}

/// Count one listing of a ledger directory and the entries it held.
fn enumerated(namespace: &'static str, entries: usize) {
    crate::perf::ledger(namespace, "enumerations", 1);
    crate::perf::ledger(namespace, "entries", entries as u64);
}

/// Names a file a process writes its ledger read counts to as it exits, for
/// tests that bound how often one command reads the ledger.
const READ_COUNTS_VAR: &str = "ARC_TEST_LEDGER_READS";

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

fn import_batches_with_paths(root: &Path) -> Result<Vec<(PathBuf, ImportBatch)>> {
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

fn event_file_stems(dir: &Path) -> Result<BTreeSet<String>> {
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

fn decode_repository_event(value: serde_json::Value) -> Option<Result<Event>> {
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

fn typed_repository_events(raw: Vec<(String, serde_json::Value)>) -> Result<Vec<Event>> {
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

fn typed_events(raw: Vec<(String, serde_json::Value)>) -> Result<Vec<Event>> {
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

fn merge_raw(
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

impl Store {
    /// Locate (creating on first use) the store for the repository
    /// containing `cwd`. Precedence: `ARC_DATA_DIR` (exact directory for
    /// exactly one repository) > configured `data_root` (per-repo slug
    /// subdirectory, sandbox-friendly) > the repository's Git common dir.
    pub fn discover(cwd: &Path) -> Result<Store> {
        Self::discover_with(cwd, false)
    }

    /// Locate the store as `discover` does, for a command that records
    /// nothing. The invoking checkout's policy governs only appends, so it is
    /// never parsed here: a checkout whose policy is unreadable can still be
    /// reported on, and every append through this handle is refused.
    pub fn discover_for_reading(cwd: &Path) -> Result<Store> {
        Self::discover_with(cwd, true)
    }

    /// Locate a partner repository's store from its anchor directory, resolving
    /// its own ledger root rather than reusing any single-repository
    /// `ARC_DATA_DIR` override meant for the caller's checkout.
    pub fn discover_for_partner(anchor: &Path, read_only: bool) -> Result<Store> {
        let root = Self::resolve_root_for_partner(anchor)?;
        Self::discover_at_root(anchor, root, read_only)
    }

    /// Open held history without initializing or repairing ledger files.
    pub fn discover_existing_for_reading(cwd: &Path) -> Result<Option<Store>> {
        let mut store = Self::open_at_for(&Self::resolve_root(cwd)?, cwd)?;
        if let Some(store) = store.as_mut() {
            store.read_only = true;
        }
        Ok(store)
    }

    /// Inspect whether a change ledger exists for `cwd` without creating any
    /// directory, config file, lock file, or Git ref.
    pub fn ledger_status(cwd: &Path) -> LedgerStatus {
        let root = match Self::resolve_root(cwd) {
            Ok(root) => root,
            Err(error) if error.is::<gitio::OutsideRepository>() => {
                return match check_git_markers(cwd, error) {
                    Ok(()) => LedgerStatus {
                        state: LedgerPresence::NoRepository,
                        ledger_exists: Some(false),
                        ledger_root: None,
                        repository_id: None,
                        change_count: None,
                        cause: None,
                    },
                    Err(unreadable) => LedgerStatus {
                        state: LedgerPresence::Unreadable,
                        ledger_exists: None,
                        ledger_root: None,
                        repository_id: None,
                        change_count: None,
                        cause: Some(format!("{unreadable:#}")),
                    },
                };
            }
            Err(error) => {
                return LedgerStatus {
                    state: LedgerPresence::Unreadable,
                    ledger_exists: None,
                    ledger_root: None,
                    repository_id: None,
                    change_count: None,
                    cause: Some(format!("{error:#}")),
                };
            }
        };
        match Self::open_at_for(&root, cwd) {
            Ok(Some(mut store)) => {
                store.read_only = true;
                match store.list_change_ids() {
                    Ok(ids) => LedgerStatus {
                        state: if ids.is_empty() {
                            LedgerPresence::Empty
                        } else {
                            LedgerPresence::Present
                        },
                        ledger_exists: Some(true),
                        ledger_root: Some(root),
                        repository_id: Some(store.repository_id),
                        change_count: Some(ids.len()),
                        cause: None,
                    },
                    Err(error) => LedgerStatus {
                        state: LedgerPresence::Unreadable,
                        ledger_exists: Some(true),
                        ledger_root: Some(root),
                        repository_id: Some(store.repository_id),
                        change_count: None,
                        cause: Some(format!("{error:#}")),
                    },
                }
            }
            Ok(None) => match check_absent_root(&root) {
                Ok(()) => LedgerStatus {
                    state: LedgerPresence::Absent,
                    ledger_exists: Some(false),
                    ledger_root: Some(root),
                    repository_id: None,
                    change_count: None,
                    cause: None,
                },
                Err(error) => LedgerStatus {
                    state: LedgerPresence::Unreadable,
                    ledger_exists: None,
                    ledger_root: Some(root),
                    repository_id: None,
                    change_count: None,
                    cause: Some(format!("{error:#}")),
                },
            },
            Err(error) => LedgerStatus {
                state: LedgerPresence::Unreadable,
                ledger_exists: None,
                ledger_root: Some(root),
                repository_id: None,
                change_count: None,
                cause: Some(format!("{error:#}")),
            },
        }
    }

    fn discover_with(cwd: &Path, read_only: bool) -> Result<Store> {
        let root = Self::resolve_root(cwd)?;
        Self::discover_at_root(cwd, root, read_only)
    }

    fn discover_at_root(cwd: &Path, root: PathBuf, read_only: bool) -> Result<Store> {
        // Read the invoking checkout's policy before creating anything. An
        // unreadable local policy fails with the filesystem untouched, and
        // repository-wide appends have no change target to read instead.
        let checkout = gitio::toplevel(cwd).ok();
        let (require_declared_actor, require_declared_actor_sources, review_clearance) =
            match checkout {
                Some(top) if !read_only => {
                    let policy = crate::policy::load(&top)?;
                    let required = policy.policy.require_declared_actor;
                    let sources = if required {
                        policy
                            .sources
                            .sources_for("policy.require_declared_actor=true")
                    } else {
                        Vec::new()
                    };
                    (required, sources, policy.policy.review_clearance)
                }
                // A read appends nothing, so it honours no append policy, but
                // it projects discharge under the clearance rule in force. A
                // policy it cannot read leaves the stricter rule.
                Some(top) => (
                    false,
                    Vec::new(),
                    crate::policy::load(&top)
                        .map(|policy| policy.policy.review_clearance)
                        .unwrap_or(crate::policy::ReviewClearance::Assessed),
                ),
                None => (
                    false,
                    Vec::new(),
                    crate::policy::operator_clearance(&crate::policy::operator_path(cwd)?),
                ),
            };
        create_private_dir(&root)?;
        let config_path = root.join("config.json");
        let repository_id = match fs::read(&config_path) {
            Ok(bytes) => {
                let cfg: StoreConfig =
                    serde_json::from_slice(&bytes).context("malformed arc config.json")?;
                ensure_readable_format(cfg.schema_version, &config_path)?;
                cfg.repository_id
            }
            Err(_) => {
                let cfg = StoreConfig {
                    schema_version: 1,
                    repository_id: ids::new_identifier(),
                    created_at: chrono::Utc::now(),
                };
                write_exclusive(&config_path, &serde_json::to_vec_pretty(&cfg)?).or_else(|_| {
                    // Lost a creation race: the winner's config is authoritative.
                    fs::read(&config_path)
                        .map(|_| ())
                        .context("arc config.json unreadable after creation race")
                })?;
                let cfg: StoreConfig = serde_json::from_slice(&fs::read(&config_path)?)?;
                // The winner of a creation race may be a newer build, so the
                // config now on disk is not necessarily the one written above.
                ensure_readable_format(cfg.schema_version, &config_path)?;
                cfg.repository_id
            }
        };
        let store = Store {
            operator_policy_path: Some(crate::policy::operator_path(cwd)?),
            root,
            repository_id,
            require_declared_actor,
            require_declared_actor_sources,
            review_clearance,
            read_only,
        };
        store.repair_missing_format_three_stamp()?;
        Ok(store)
    }

    /// Open an existing store at an exact root directory, read-only. Returns
    /// `None` when the directory is not an arc store (no `config.json`), so
    /// callers scanning a `data_root` can skip non-store entries. Never
    /// creates anything.
    pub fn open_at(root: &Path) -> Result<Option<Store>> {
        match Self::repository_id_at(root)? {
            Some(repository_id) => Ok(Some(Store {
                operator_policy_path: Some(root.join("operator-policy.toml")),
                root: root.to_path_buf(),
                repository_id,
                require_declared_actor: false,
                require_declared_actor_sources: Vec::new(),
                review_clearance: crate::policy::operator_clearance(
                    &root.join("operator-policy.toml"),
                ),
                read_only: false,
            })),
            None => Ok(None),
        }
    }

    pub fn open_at_for(root: &Path, cwd: &Path) -> Result<Option<Store>> {
        let mut store = Self::open_at(root)?;
        if let Some(store) = &mut store {
            let operator = crate::policy::operator_path(cwd)?;
            store.review_clearance = crate::policy::operator_clearance(&operator);
            store.operator_policy_path = Some(operator);
        }
        Ok(store)
    }

    pub fn resolve_root(cwd: &Path) -> Result<PathBuf> {
        if let Some(dir) = std::env::var_os("ARC_DATA_DIR") {
            return Ok(PathBuf::from(dir));
        }
        Self::resolve_root_for_partner(cwd)
    }

    fn resolve_root_for_partner(cwd: &Path) -> Result<PathBuf> {
        let config = crate::config::load()?;
        let common = gitio::common_dir(cwd)
            .context("not inside a Git repository (and no path override is set)")?;
        Ok(Self::root_for_common_dir(&config, &common))
    }

    pub(crate) fn root_for_common_dir(config: &crate::config::Config, common: &Path) -> PathBuf {
        if let Some(data_root) = &config.data_root {
            // Key by the main repository path (the common dir's parent),
            // never a worktree path: all worktrees share one ledger.
            let repo_path = if common.file_name().is_some_and(|n| n == ".git") {
                common.parent().unwrap_or(common)
            } else {
                common
            };
            return data_root.join(crate::config::path_slug(repo_path));
        }
        common.join("arc")
    }

    fn changes_dir(&self) -> PathBuf {
        self.root.join("changes")
    }

    fn events_dir(&self, change_id: &str) -> PathBuf {
        self.changes_dir().join(change_id).join("events")
    }

    /// Events about the repository rather than about one change. A history
    /// rewrite is not change-scoped: it happens to every recorded revision at
    /// once, and filing it under one change would misstate what it is.
    fn repository_events_dir(&self) -> PathBuf {
        self.root.join("repository").join("events")
    }

    /// The reserved `change_id` a repository-scoped event carries, so the
    /// event schema stays one shape.
    pub const REPOSITORY_SCOPE: &'static str = "repository";

    fn append_repository_event_locked(&self, event: &Event) -> Result<()> {
        crate::gate_work::validate_event(event)?;
        self.ensure_repository_event_allowed(event)?;
        self.stamp_session_resolution(event.session_resolution)?;
        self.stamp_format_for(&event.payload)?;
        let dir = self.repository_events_dir();
        create_private_dir_all(&dir)?;
        let path = dir.join(format!("{}.json", event.event_id));
        let mut body = serde_json::to_vec_pretty(event)?;
        body.push(b'\n');
        write_exclusive(&path, &body)
            .with_context(|| format!("cannot append event {}", event.event_id))
    }

    pub(crate) fn ensure_repository_event_allowed(&self, event: &Event) -> Result<()> {
        self.refuse_read_only()?;
        self.refuse_undeclared_author(event)?;
        if event.event_id.is_empty() {
            Ok(())
        } else {
            ids::validate_id_component(&event.event_id)
        }
    }

    /// Repository-scoped events in ID order. A repository that has never had
    /// one has no directory, which is not an error.
    pub fn load_repository_events(&self) -> Result<Vec<Event>> {
        Ok(self.repository_events()?.to_vec())
    }

    /// `load_repository_events`, typed once while this handle shares reads.
    pub(crate) fn repository_events(&self) -> Result<Arc<Vec<Event>>> {
        self.shared_repository_events(|| self.raw_repository_events_unseen(&BTreeSet::new()))
    }

    /// The repository events `read` gives, typed once when this handle shares
    /// reads. Every reader passes the repository event files merged with the
    /// import batches, which a sharing process reads once, so one typing
    /// answers them all.
    fn shared_repository_events(
        &self,
        read: impl FnOnce() -> Result<Vec<(String, serde_json::Value)>>,
    ) -> Result<Arc<Vec<Event>>> {
        self.shared_or(
            "repository_events",
            |memo| &mut memo.repository_events,
            || Ok(Arc::new(typed_repository_events(read()?)?)),
        )
    }

    /// One exact staging transition is retained per change until its event is durable.
    pub(crate) fn provisional_intent_path(&self, change: &str) -> Result<PathBuf> {
        ids::validate_id_component(change)?;
        Ok(self.root.join("provisional").join(format!("{change}.json")))
    }
    pub(crate) fn provisional_intent(
        &self,
        change: &str,
    ) -> Result<Option<crate::commands::provisional::Intent>> {
        let path = self.provisional_intent_path(change)?;
        match fs::read(&path) {
            Ok(bytes) => {
                let intent: crate::commands::provisional::Intent =
                    serde_json::from_slice(&bytes).context("malformed provisional intent")?;
                if intent.event.change_id != change
                    || intent.event.repository_id != self.repository_id
                {
                    bail!("provisional intent identity conflicts with this store/change");
                }
                Ok(Some(intent))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }
    pub(crate) fn write_provisional_intent(
        &self,
        intent: &mut crate::commands::provisional::Intent,
    ) -> Result<()> {
        self.refuse_read_only()?;
        let _ledger = self.lock_event_ids()?;
        if !intent.event.event_id.is_empty() {
            bail!("provisional intent already has an issued identity");
        }
        self.issue_identity(&mut intent.event)?;
        self.stamp_format_for(&intent.event.payload)?;
        let path = self.provisional_intent_path(&intent.event.change_id)?;
        create_private_dir_all(path.parent().context("intent has no parent")?)?;
        write_exclusive(&path, &serde_json::to_vec(intent)?)
    }
    pub(crate) fn provisional_intents(&self) -> Result<Vec<crate::commands::provisional::Intent>> {
        let directory = self.root.join("provisional");
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error).context("cannot read provisional intents"),
        };
        let mut changes = Vec::new();
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            if let Some(change) = name.to_str().and_then(|name| name.strip_suffix(".json")) {
                changes.push(change.to_string());
            }
        }
        changes.sort();
        changes
            .into_iter()
            .map(|change| {
                self.provisional_intent(&change)?
                    .with_context(|| format!("provisional intent for {change} disappeared"))
            })
            .collect()
    }
    pub(crate) fn publish_provisional_event(&self, event: &Event) -> Result<()> {
        self.refuse_read_only()?;
        let _ledger = self.lock_event_ids()?;
        if self.reservation_abandoned(event)? {
            bail!(
                "provisional reservation {} was abandoned by recovery",
                event.event_id
            );
        }
        if !self.event_is_published(event)? {
            self.advance_event_id(&event.event_id)?;
            self.write_event(event)?;
        }
        self.sync_published_event(&serde_json::to_value(event)?)
    }

    /// Confirm the exact event's backing publication, loose or imported, by
    /// syncing its file and directory entry to stable storage.
    pub(crate) fn sync_published_event(&self, expected: &serde_json::Value) -> Result<()> {
        let change_id = expected["change_id"]
            .as_str()
            .context("event has no change ID")?;
        let event_id = expected["event_id"].as_str().context("event has no ID")?;
        ids::validate_id_component(change_id)?;
        ids::validate_id_component(event_id)?;
        let (file, directory) = self
            .published_event_file(expected, &self.events_dir(change_id), false)?
            .with_context(|| format!("published event {event_id} has no backing publication"))?;
        file.sync_all()?;
        File::open(directory)?.sync_all()?;
        Ok(())
    }
    pub(crate) fn clear_provisional_intent(&self, change: &str) -> Result<()> {
        let path = self.provisional_intent_path(change)?;
        fs::remove_file(&path)?;
        File::open(path.parent().context("intent has no parent")?)?
            .sync_all()
            .map_err(Into::into)
    }

    fn landing_intents_dir(&self) -> PathBuf {
        self.root.join("landing-intents")
    }

    pub(crate) fn landing_intent_path(&self, attempt: &str) -> Result<PathBuf> {
        ids::validate_id_component(attempt)?;
        Ok(self.landing_intents_dir().join(format!("{attempt}.json")))
    }

    /// The intent a landing attempt left, if it left one.
    pub(crate) fn landing_intent(&self, attempt: &str) -> Result<Option<crate::landing::Intent>> {
        let path = self.landing_intent_path(attempt)?;
        match fs::read(&path) {
            Ok(bytes) => {
                let intent: crate::landing::Intent = serde_json::from_slice(&bytes)
                    .with_context(|| format!("malformed landing intent {}", path.display()))?;
                if intent.attempt != attempt {
                    bail!(
                        "landing intent {} names attempt {}",
                        path.display(),
                        intent.attempt
                    );
                }
                Ok(Some(intent))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error).with_context(|| format!("cannot read {}", path.display())),
        }
    }

    pub(crate) fn landing_intents(&self) -> Result<Vec<crate::landing::Intent>> {
        let mut attempts = Vec::new();
        for id in event_file_stems(&self.landing_intents_dir())? {
            attempts.push(id);
        }
        attempts.sort();
        let mut intents = Vec::new();
        for attempt in attempts {
            if let Some(intent) = self.landing_intent(&attempt)? {
                intents.push(intent);
            }
        }
        Ok(intents)
    }

    /// Replace the attempt's intent with `intent`, synced before returning.
    pub(crate) fn write_landing_intent(&self, intent: &crate::landing::Intent) -> Result<()> {
        self.refuse_read_only()?;
        let path = self.landing_intent_path(&intent.attempt)?;
        create_private_dir_all(&self.landing_intents_dir())?;
        let mut body = serde_json::to_vec_pretty(intent)?;
        body.push(b'\n');
        crate::commands::write_atomically(&path, &body, crate::commands::FileMode::Create(0o600))
    }

    /// Issue `count` event IDs and save `intent` with them under one hold of
    /// the ledger ID lock, so no cursor reads past an ID the intent reserves.
    pub(crate) fn reserve_landing_ids(
        &self,
        count: usize,
        save: impl FnOnce(Vec<String>) -> Result<crate::landing::Intent>,
    ) -> Result<crate::landing::Intent> {
        let _ledger = self.lock_event_ids()?;
        let mut issued = Vec::with_capacity(count);
        for _ in 0..count {
            issued.push(self.issue_event_id()?.to_string());
        }
        let intent = save(issued)?;
        self.write_landing_intent(&intent)?;
        Ok(intent)
    }

    pub(crate) fn clear_landing_intent(&self, attempt: &str) -> Result<()> {
        let path = self.landing_intent_path(attempt)?;
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                return Err(error).with_context(|| format!("cannot remove {}", path.display()))
            }
        }
        File::open(self.landing_intents_dir())?
            .sync_all()
            .map_err(Into::into)
    }

    fn rebase_intents_dir(&self) -> PathBuf {
        self.root.join("rebase-intents")
    }

    pub(crate) fn rebase_intent_path(&self, change_id: &str) -> Result<PathBuf> {
        ids::validate_id_component(change_id)?;
        Ok(self.rebase_intents_dir().join(format!("{change_id}.json")))
    }

    /// The persisted state of an interrupted guarded stacked rebase, if one stands.
    pub(crate) fn rebase_intent(&self, change_id: &str) -> Result<Option<StackedRebaseState>> {
        let path = self.rebase_intent_path(change_id)?;
        match fs::read(&path) {
            Ok(bytes) => {
                let state: StackedRebaseState = serde_json::from_slice(&bytes)
                    .with_context(|| format!("malformed rebase state {}", path.display()))?;
                if state.change_id != change_id {
                    bail!(
                        "rebase state {} names change {} instead of {change_id}",
                        path.display(),
                        state.change_id
                    );
                }
                if state.version != StackedRebaseState::VERSION {
                    bail!(
                        "unsupported rebase state version {} in {}",
                        state.version,
                        path.display()
                    );
                }
                Ok(Some(state))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error).with_context(|| format!("cannot read {}", path.display())),
        }
    }

    pub(crate) fn rebase_intents(&self) -> Result<Vec<StackedRebaseState>> {
        let mut states = Vec::new();
        for change_id in event_file_stems(&self.rebase_intents_dir())? {
            if let Some(state) = self.rebase_intent(&change_id)? {
                states.push(state);
            }
        }
        Ok(states)
    }

    /// Persist or update the guarded stacked rebase state atomically.
    pub(crate) fn write_rebase_intent(&self, state: &StackedRebaseState) -> Result<()> {
        self.refuse_read_only()?;
        let path = self.rebase_intent_path(&state.change_id)?;
        create_private_dir_all(&self.rebase_intents_dir())?;
        let mut body = serde_json::to_vec_pretty(state)?;
        body.push(b'\n');
        crate::commands::write_atomically(&path, &body, crate::commands::FileMode::Create(0o600))
    }

    /// Remove the persisted guarded stacked rebase state once finished or aborted.
    pub(crate) fn clear_rebase_intent(&self, change_id: &str) -> Result<()> {
        let path = self.rebase_intent_path(change_id)?;
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                return Err(error).with_context(|| format!("cannot remove {}", path.display()))
            }
        }
        if self.rebase_intents_dir().exists() {
            File::open(self.rebase_intents_dir())?.sync_all()?;
        }
        Ok(())
    }

    /// Publish a repository event whose ID an intent reserved, once, and
    /// confirm it durable.
    pub(crate) fn publish_reserved_repository_event(&self, event: &Event) -> Result<()> {
        self.refuse_read_only()?;
        let _ledger = self.lock_event_ids()?;
        if !self.repository_event_is_published(event)? {
            self.advance_event_id(&event.event_id)?;
            self.append_repository_event_locked(event)?;
        }
        let path = self
            .repository_events_dir()
            .join(format!("{}.json", event.event_id));
        File::open(&path)?.sync_all()?;
        File::open(self.repository_events_dir())?.sync_all()?;
        Ok(())
    }

    /// Where a rewrite writes down what it is about to do, beside the events
    /// its map will become. One repository, one rewrite at a time.
    pub fn rewrite_intent_path(&self) -> PathBuf {
        self.root.join("repository").join("rewrite-intent.json")
    }

    /// The rewrite an interrupted run left to be finished, if there is one.
    pub fn rewrite_intent(&self) -> Result<Option<crate::rewrite::RewriteIntent>> {
        let path = self.rewrite_intent_path();
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error).with_context(|| format!("cannot read {}", path.display()))
            }
        };
        // An unreadable intent is fatal rather than absent: it stands between
        // a half-applied rewrite and the run that would finish it, and
        // treating it as absent is exactly the second rewrite it exists to
        // prevent.
        serde_json::from_slice(&bytes)
            .map(Some)
            .with_context(|| format!("malformed rewrite intent {}", path.display()))
    }

    /// Write down a rewrite before any of it is applied. Fsynced and linked
    /// into place, because a rewrite that outlived its own intent file is the
    /// case the file exists to rule out.
    pub fn write_rewrite_intent(&self, intent: &crate::rewrite::RewriteIntent) -> Result<()> {
        let path = self.rewrite_intent_path();
        create_private_dir_all(
            path.parent()
                .context("the rewrite intent path has no parent directory")?,
        )?;
        let mut body = serde_json::to_vec_pretty(intent)?;
        body.push(b'\n');
        write_exclusive(&path, &body).with_context(|| {
            format!(
                "a rewrite is already in progress; finish it by running `arc history rewrite sign` or \
                 `arc history rewrite trailers` again, or remove {}",
                path.display()
            )
        })
    }

    /// Drop the intent, which is what says the rewrite finished.
    pub fn clear_rewrite_intent(&self) -> Result<()> {
        let path = self.rewrite_intent_path();
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error).with_context(|| format!("cannot remove {}", path.display())),
        }
    }

    /// Serialize state-derived transitions for one change across processes.
    pub fn lock_transition(&self, change_id: &str) -> Result<TransitionLock> {
        ids::validate_id_component(change_id)?;
        self.lock_file(
            &format!("{change_id}.lock"),
            "change transition",
            LOCK_TIMEOUT,
        )
    }

    /// Serialize dependency graph reads and writes across every change.
    pub fn lock_graph(&self) -> Result<TransitionLock> {
        self.lock_file("graph.lock", "repository graph", LOCK_TIMEOUT)
    }

    /// Prove the store's advisory-lock path is writable without mutating state.
    /// Serialize writes to the repository's own events. They are not
    /// change-scoped, so a per-change lock does not order two imports of
    /// different changes — and the map they build is judged as a whole.
    pub fn lock_repository_events(&self) -> Result<TransitionLock> {
        self.lock_file("repository-events.lock", "repository events", LOCK_TIMEOUT)
    }

    pub fn lock_probe(&self) -> Result<TransitionLock> {
        self.lock_file("probe.lock", "writability probe", LOCK_TIMEOUT)
    }

    fn lock_format(&self) -> Result<TransitionLock> {
        self.lock_file("format.lock", "store format", LOCK_TIMEOUT)
    }

    /// Take after transition/replica locks and before format/publication locks.
    /// Only filesystem work belongs inside this guard.
    pub(crate) fn lock_event_ids(&self) -> Result<TransitionLock> {
        self.refuse_read_only()?;
        self.lock_file(EVENT_IDS_LOCK, "ledger event IDs", LOCK_TIMEOUT)
    }

    /// Run `read` against a consistent view of reservations and visible
    /// events. Readers share the event-ID lock with each other and exclude
    /// writers, and they never create it: the lock is opened read-only, so a
    /// ledger that cannot be written can still be read. A ledger with no lock
    /// file has had no writer, and a writer creates the file before it
    /// publishes anything, so a read that finishes with the file still absent
    /// saw no concurrent write. `read` must not run Git, hooks, or any
    /// consumer of the event stream, and may run more than once.
    pub(crate) fn read_event_cursor<T>(&self, read: impl Fn() -> Result<T>) -> Result<T> {
        let path = self.root.join("locks").join(EVENT_IDS_LOCK);
        loop {
            let file = match File::open(&path) {
                Ok(file) => file,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    let value = read()?;
                    if path.exists() {
                        continue;
                    }
                    return Ok(value);
                }
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!("cannot open ledger event IDs lock {}", path.display())
                    });
                }
            };
            wait_for_lock(
                &file,
                &path,
                "ledger event IDs",
                LOCK_TIMEOUT,
                LockMode::Shared,
            )?;
            let _held = TransitionLock(file);
            return read();
        }
    }

    fn read_id_marker(&self, name: &str) -> Result<Option<String>> {
        match fs::read_to_string(self.root.join(name)) {
            Ok(value) => {
                let id = value.trim();
                if !id.is_empty() {
                    ids::validate_id_component(id)?;
                }
                Ok(Some(id.to_string()))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error).with_context(|| format!("cannot read {name} marker")),
        }
    }

    fn write_id_marker(&self, name: &str, id: &str) -> Result<()> {
        crate::commands::write_atomically(
            &self.root.join(name),
            id.as_bytes(),
            crate::commands::FileMode::Create(0o600),
        )
    }

    /// Recover the sequence from each event namespace once. Ordinary appends
    /// read only the two constant-size markers. The floor is written first,
    /// before publication, so interruption cannot hide an issued ID.
    fn event_id_floor(&self) -> Result<String> {
        let marker = self.read_id_marker("event-id")?;
        let witness = self.read_id_marker("event-id-floor")?;
        if let (Some(marker), Some(witness)) = (marker.as_ref(), witness.as_ref()) {
            if marker >= witness {
                return Ok(marker.clone());
            }
        }
        let mut newest = marker.into_iter().chain(witness).max().unwrap_or_default();
        let mut include = |id: &str| -> Result<()> {
            ids::validate_id_component(id)?;
            if id > newest.as_str() {
                newest = id.to_string();
            }
            Ok(())
        };
        for change in self.change_dir_ids(&self.changes_dir())? {
            for id in event_file_stems(&self.events_dir(&change))? {
                include(&id)?;
            }
        }
        for id in event_file_stems(&self.repository_events_dir())? {
            include(&id)?;
        }
        for batch in self.import_batches()? {
            for event in batch.events.iter().chain(&batch.repository_events) {
                include(
                    event["event_id"]
                        .as_str()
                        .context("imported event has no ID")?,
                )?;
            }
        }
        for event in crate::replica::load_events(self)? {
            include(&event.event_id)?;
        }
        for intent in self.provisional_intents()? {
            include(&intent.event.event_id)?;
        }
        for intent in self.landing_intents()? {
            if let Some(completion) = &intent.completion {
                include(&completion.event_id)?;
            }
        }
        for id in event_file_stems(&self.root.join("provisional-abandoned"))? {
            include(&id)?;
        }
        self.write_id_marker("event-id-floor", &newest)?;
        self.write_id_marker("event-id", &newest)?;
        Ok(newest)
    }

    /// Advance before publication; imported identities are preserved and only
    /// contribute a floor for subsequent local issuance.
    /// The caller holds the ledger ID lock through the subsequent publication.
    pub(crate) fn advance_event_id(&self, id: &str) -> Result<()> {
        ids::validate_id_component(id)?;
        let newest = self.event_id_floor()?.max(id.to_string());
        self.write_id_marker("event-id-floor", &newest)?;
        self.write_id_marker("event-id", &newest)
    }

    fn reservation_abandoned(&self, event: &Event) -> Result<bool> {
        ids::validate_id_component(&event.event_id)?;
        let path = self
            .root
            .join("provisional-abandoned")
            .join(format!("{}.json", event.event_id));
        match fs::read(&path) {
            Ok(bytes) => {
                if serde_json::from_slice::<serde_json::Value>(&bytes)?
                    != serde_json::to_value(event)?
                {
                    bail!(
                        "abandoned reservation {} differs from its retained intent",
                        event.event_id
                    );
                }
                Ok(true)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error).context("cannot read abandoned event reservation"),
        }
    }

    /// The recovery caller has proved that this exact transition is unapplied
    /// and its change abandoned. Keep the intent as evidence; release its cursor.
    pub(crate) fn abandon_provisional_reservation(&self, event: &Event) -> Result<()> {
        let _ledger = self.lock_event_ids()?;
        let held = self
            .provisional_intent(&event.change_id)?
            .context("no retained provisional intent to abandon")?;
        if serde_json::to_value(&held.event)? != serde_json::to_value(event)? {
            bail!("provisional intent changed before abandoning its reservation");
        }
        if self.event_is_published(event)? {
            bail!("a published provisional event cannot be abandoned");
        }
        let directory = self.root.join("provisional-abandoned");
        create_private_dir_all(&directory)?;
        let path = directory.join(format!("{}.json", event.event_id));
        if !self.reservation_abandoned(event)? {
            write_exclusive(&path, &serde_json::to_vec(event)?)?;
        }
        File::open(&path)?.sync_all()?;
        File::open(directory)?.sync_all()?;
        Ok(())
    }

    /// Called under the ledger cursor lock. A reservation is its durable intent;
    /// exact publication or a durable recovery abandonment resolves it.
    pub(crate) fn oldest_event_reservation(&self) -> Result<Option<String>> {
        let mut oldest: Option<String> = None;
        for intent in self.provisional_intents()? {
            if !self.event_is_published(&intent.event)?
                && !self.reservation_abandoned(&intent.event)?
            {
                let id = intent.event.event_id;
                if oldest.as_ref().is_none_or(|held| id < *held) {
                    oldest = Some(id);
                }
            }
        }
        for intent in self.landing_intents()? {
            let Some(id) = intent.reservation() else {
                continue;
            };
            let completion = intent
                .completion
                .as_ref()
                .expect("a reservation is its completion");
            if !self.repository_event_is_published(completion)?
                && oldest.as_deref().is_none_or(|held| id < held)
            {
                oldest = Some(id.to_string());
            }
        }
        Ok(oldest)
    }

    /// The caller holds the ledger ID lock through publication or reservation.
    pub(crate) fn issue_event_id(&self) -> Result<ulid::Ulid> {
        let floor = self.event_id_floor()?;
        let unfloored = floor.is_empty();
        let floor = if floor.is_empty() {
            ulid::Ulid::default()
        } else {
            let parsed: ulid::Ulid = floor.parse().with_context(|| {
                format!("cannot issue a local event after non-ULID history {floor:?}")
            })?;
            if parsed.to_string() != floor {
                bail!("cannot issue a local event after noncanonical ULID history {floor:?}");
            }
            parsed
        };
        let issue = || -> Result<ulid::Ulid> {
            if unfloored {
                Ok(ids::new_event_id()?.parse()?)
            } else {
                ids::new_event_id_after(floor)
            }
        };
        #[cfg(test)]
        let id = match EVENT_ID_CANDIDATE.take() {
            Some(candidate) => {
                ids::after_floor(candidate, floor).context("event ID sequence exhausted")?
            }
            None => issue()?,
        };
        #[cfg(not(test))]
        let id = issue()?;
        self.write_id_marker("event-id-floor", &id.to_string())?;
        self.write_id_marker("event-id", &id.to_string())?;
        Ok(id)
    }

    /// Give a local event its identity and the invocation that issued it,
    /// for a caller holding the ledger lock. Every change or repository event
    /// this process writes is stamped here, except a landing completion, whose
    /// identity the landing reserved and which is stamped when it is built.
    pub(crate) fn issue_identity(&self, event: &mut Event) -> Result<()> {
        event.event_id = self.issue_event_id()?.to_string();
        event.stamp_invocation();
        Ok(())
    }

    /// Issue and publish under the same ledger-wide lock. No caller work,
    /// hook, or subprocess runs between these two operations.
    pub(crate) fn append_local_event(&self, event: &mut LocalEvent) -> Result<()> {
        let _ledger = self.lock_event_ids()?;
        if !event.event_id.is_empty() {
            bail!("local event already has an issued identity");
        }
        self.issue_identity(event)?;
        self.write_event(event)
    }

    /// Publish a single change's local facts together. Hard links preserve
    /// existing records byte for byte, including fields this reader ignores.
    /// The ledger lock excludes other writers throughout staging and exchange.
    pub(crate) fn append_local_events(&self, events: &mut [LocalEvent]) -> Result<()> {
        use std::os::unix::fs::DirBuilderExt;
        let change = match events {
            [] => bail!("empty event batch"),
            [event] => return self.append_local_event(event),
            [first, ..] => first.change_id.clone(),
        };
        ids::validate_id_component(&change)?;
        if events
            .iter()
            .any(|ev| ev.change_id != change || !ev.event_id.is_empty())
        {
            bail!("a batch requires unissued local events for one change");
        }
        let _ledger = self.lock_event_ids()?;
        let live = self.events_dir(&change);
        create_private_dir_all(&live)?;
        anyhow::ensure!(
            fs::symlink_metadata(&live)?.is_dir(),
            "invalid events directory"
        );
        let parent = live.parent().expect("events directory has a parent");
        let staging = parent.join(format!(".events-{}.tmp", ids::new_identifier()));
        fs::DirBuilder::new().mode(0o700).create(&staging)?;
        let staged = (|| -> Result<()> {
            for entry in fs::read_dir(&live)? {
                let entry = entry?;
                anyhow::ensure!(
                    entry.file_type()?.is_file(),
                    "unexpected entry in {}",
                    live.display()
                );
                fs::hard_link(entry.path(), staging.join(entry.file_name()))?;
            }
            for event in events.iter_mut() {
                self.issue_identity(event)?;
                let body = self.event_bytes(event)?;
                let mut file = File::create_new(staging.join(format!("{}.json", event.event_id)))?;
                file.write_all(&body)?;
                file.sync_all()?;
            }
            File::open(&staging)?.sync_all()?;
            exchange_event_dirs(&staging, &live)
        })();
        if let Err(error) = staged {
            let _ = fs::remove_dir_all(&staging);
            return Err(error).context("cannot publish event batch");
        }
        forget_shared_reads(Some(&live));
        File::open(parent)
            .and_then(|dir| dir.sync_all())
            .context("event batch published but directory sync failed")?;
        for event in events {
            crate::feed::ledger_written(&live.join(format!("{}.json", event.event_id)));
        }
        if let Err(error) = fs::remove_dir_all(&staging) {
            eprintln!(
                "warning: batch published but cannot retire {}: {error}",
                staging.display()
            );
        }
        Ok(())
    }

    pub(crate) fn append_local_repository_event(&self, event: &mut LocalEvent) -> Result<()> {
        let _ledger = self.lock_event_ids()?;
        if !event.event_id.is_empty() {
            bail!("local event already has an issued identity");
        }
        self.issue_identity(event)?;
        self.append_repository_event_locked(event)
    }

    /// Create and return the directory used for probe-only event-path writes.
    pub fn probe_events_dir(&self) -> Result<PathBuf> {
        let dir = self.changes_dir();
        create_private_dir_all(&dir)?;
        Ok(dir)
    }

    /// Serialize integrations that mutate the same target branch/worktree.
    pub fn lock_target(&self, target: &str) -> Result<TransitionLock> {
        if target.is_empty() {
            bail!("target branch cannot be empty");
        }
        let digest = Sha256::digest(target.as_bytes());
        self.lock_file(
            &format!("target-{}.lock", hex::encode(digest)),
            "integration target",
            TARGET_LOCK_TIMEOUT,
        )
    }

    fn lock_file(
        &self,
        name: &str,
        description: &str,
        timeout: Duration,
    ) -> Result<TransitionLock> {
        let dir = self.root.join("locks");
        create_private_dir_all(&dir)?;
        let path = dir.join(name);
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .with_context(|| format!("cannot open {description} lock {}", path.display()))?;
        wait_for_lock(&file, &path, description, timeout, LockMode::Exclusive)?;
        Ok(TransitionLock(file))
    }

    /// Every change in the ledger. A ledger with no changes directory has no
    /// changes; one whose directory cannot be read is an error, never empty.
    pub fn list_change_ids(&self) -> Result<Vec<String>> {
        let dir = self.changes_dir();
        let mut ids_out = self.change_dir_ids(&dir)?;
        for batch in self.import_batches()? {
            ids_out.insert(batch.change_id);
        }
        Ok(ids_out.into_iter().collect())
    }

    /// `list_change_ids` over import batches the caller already holds, so a
    /// reader that consults the batches for several purposes reads and
    /// validates them once.
    pub fn list_change_ids_in(&self, batches: &[ImportBatch]) -> Result<Vec<String>> {
        let mut ids_out = self.change_dir_ids(&self.changes_dir())?;
        ids_out.extend(batches.iter().map(|batch| batch.change_id.clone()));
        Ok(ids_out.into_iter().collect())
    }

    fn change_dir_ids(&self, dir: &Path) -> Result<BTreeSet<String>> {
        let _phase = crate::perf::phase("enumerate");
        let mut ids_out = BTreeSet::new();
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(ids_out),
            Err(error) => {
                return Err(error).with_context(|| format!("cannot read {}", dir.display()))
            }
        };
        let mut visited = 0;
        for entry in entries {
            visited += 1;
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.file_type()?.is_dir() && ids::validate_id_component(&name).is_ok() {
                ids_out.insert(name);
            }
        }
        enumerated("change", visited);
        Ok(ids_out)
    }

    /// Resolve a user-supplied change reference: exact ID, else unique
    /// prefix (which covers bare slugs, since IDs are slug-prefixed).
    pub fn resolve_change(&self, needle: &str) -> Result<String> {
        ids::validate_id_component(needle)?;
        let all = self.list_change_ids()?;
        if all.iter().any(|c| c == needle) {
            return Ok(needle.to_string());
        }
        let matches: Vec<&String> = all.iter().filter(|c| c.starts_with(needle)).collect();
        match matches.len() {
            0 => {
                if needle.parse::<ulid::Ulid>().is_ok() {
                    bail!(
                        "no change matches {needle:?} (looks like an event ID; inspect with `arc events --id {needle}`)"
                    );
                }
                bail!("no change matches {needle:?}");
            }
            1 => Ok(matches[0].clone()),
            _ => bail!(
                "ambiguous change {needle:?}: matches {}",
                matches
                    .iter()
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }

    /// Resolve a comment or finding event ID, then a finding ID, exactly or by
    /// unique prefix.
    pub fn resolve_discussion_event(&self, change_id: &str, needle: &str) -> Result<Event> {
        Self::resolve_discussion_event_in(&self.load_events(change_id)?, needle)
    }

    pub(crate) fn resolve_discussion_event_in(events: &[Event], needle: &str) -> Result<Event> {
        ids::validate_id_component(needle)?;
        let matches = events
            .iter()
            .filter(|event| {
                matches!(
                    event.payload,
                    Payload::CommentAdded { .. }
                        | Payload::FindingAdded { .. }
                        | Payload::AuditFindingAdded { .. }
                )
            })
            .filter(|event| event.event_id == needle || event.event_id.starts_with(needle))
            .collect::<Vec<_>>();
        if let Some(event) = matches.iter().find(|event| event.event_id == needle) {
            return Ok((*event).clone());
        }
        match matches.len() {
            0 => {}
            1 => return Ok(matches[0].clone()),
            _ => bail!(
                "ambiguous discussion event {needle:?}: matches {}",
                matches
                    .iter()
                    .map(|event| event.event_id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }

        let finding_matches = events
            .iter()
            .flat_map(|event| match &event.payload {
                Payload::FindingAdded { finding_id, .. }
                | Payload::AuditFindingAdded { finding_id, .. }
                    if finding_id == needle || finding_id.starts_with(needle) =>
                {
                    vec![(event, finding_id)]
                }
                Payload::VerdictRecorded { findings, .. } => findings
                    .iter()
                    .filter(|finding| {
                        finding.finding_id == needle || finding.finding_id.starts_with(needle)
                    })
                    .map(|finding| (event, &finding.finding_id))
                    .collect(),
                Payload::AuditVerdictRecorded { findings, .. } => findings
                    .iter()
                    .filter(|finding| {
                        finding.finding_id == needle || finding.finding_id.starts_with(needle)
                    })
                    .map(|finding| (event, &finding.finding_id))
                    .collect(),
                _ => Vec::new(),
            })
            .collect::<Vec<_>>();
        let resolved_finding = |event: &Event, finding_id: &str| {
            let mut resolved = event.clone();
            if let Payload::VerdictRecorded {
                patchset_id,
                findings,
                ..
            } = &event.payload
            {
                let finding = findings
                    .iter()
                    .find(|finding| finding.finding_id == finding_id)
                    .expect("matched inline finding remains present");
                resolved.payload = Payload::FindingAdded {
                    forge_sources: finding.forge_sources.clone(),
                    finding_id: finding.finding_id.clone(),
                    blocking: finding.blocking,
                    tags: finding.tags.clone(),
                    severity: finding.severity,
                    summary: finding.summary.clone(),
                    body: finding.body.clone(),
                    patchset_id: Some(patchset_id.clone()),
                    anchor: finding.anchor.clone(),
                };
            } else if let Payload::AuditVerdictRecorded { findings, .. } = &event.payload {
                let finding = findings
                    .iter()
                    .find(|finding| finding.finding_id == finding_id)
                    .expect("matched inline audit finding remains present");
                resolved.payload = Payload::AuditFindingAdded {
                    finding_id: finding.finding_id.clone(),
                    blocking: finding.blocking,
                    tags: finding.tags.clone(),
                    severity: finding.severity,
                    summary: finding.summary.clone(),
                    body: finding.body.clone(),
                    anchor: finding.anchor.clone(),
                };
            }
            resolved.event_id = finding_id.to_string();
            resolved
        };
        if let Some((event, finding_id)) = finding_matches
            .iter()
            .find(|(_, finding_id)| finding_id.as_str() == needle)
        {
            return Ok(resolved_finding(event, finding_id));
        }
        match finding_matches.len() {
            0 => bail!("no discussion event matches {needle:?}"),
            1 => {
                let (event, finding_id) = finding_matches[0];
                Ok(resolved_finding(event, finding_id))
            }
            _ => bail!(
                "ambiguous discussion event {needle:?}: matches {}",
                finding_matches
                    .iter()
                    .map(|(_, finding_id)| finding_id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }

    /// Append one event. The file is created exclusively; a collision on
    /// a ULID event ID indicates a real bug and fails loudly.
    #[cfg(test)]
    pub fn append_event(&self, event: &Event) -> Result<()> {
        let _ledger = self.lock_event_ids()?;
        self.advance_event_id(&event.event_id)?;
        self.append_event_locked(event)
    }

    #[cfg(test)]
    fn append_event_locked(&self, event: &Event) -> Result<()> {
        self.refuse_read_only()?;
        self.refuse_undeclared_author(event)?;
        ids::validate_id_component(&event.change_id)?;
        ids::validate_id_component(&event.event_id)?;
        let key = (self.root.clone(), event.change_id.clone());
        let known = OPENING_IDS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&key)
            .cloned();
        let opening_id = if let Some(id) = known {
            let path = self.events_dir(&event.change_id).join(format!("{id}.json"));
            match fs::read(&path) {
                Ok(bytes) => {
                    let value: serde_json::Value = serde_json::from_slice(&bytes)?;
                    if value["event_id"] != id
                        || value["change_id"] != event.change_id
                        || value["event_type"] != "change-opened"
                    {
                        bail!("known opening event changed; refusing append");
                    }
                    Some(id)
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => self
                    .raw_events(&event.change_id)?
                    .into_iter()
                    .find(|(_, value)| value["event_type"] == "change-opened")
                    .map(|(id, _)| id),
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!("cannot inspect opening event {}", path.display())
                    })
                }
            }
        } else if self
            .list_change_ids()?
            .iter()
            .any(|id| id == &event.change_id)
        {
            self.raw_events(&event.change_id)?
                .into_iter()
                .find(|(_, value)| value["event_type"] == "change-opened")
                .map(|(id, _)| id)
        } else {
            None
        };
        if let Some(opening_id) = opening_id {
            if event.event_id < opening_id {
                bail!(
                    "event {} sorts before change {} opening {}; nothing was written",
                    event.event_id,
                    event.change_id,
                    opening_id
                );
            }
        }
        self.write_event(event)
    }

    fn event_bytes(&self, event: &Event) -> Result<Vec<u8>> {
        crate::gate_work::validate_event(event)?;
        #[cfg(test)]
        if let Some((issued, release)) = LOCAL_PUBLICATION_PAUSE.take() {
            issued.send(()).unwrap();
            release.recv().unwrap();
        }
        self.refuse_read_only()?;
        self.refuse_undeclared_author(event)?;
        self.stamp_session_resolution(event.session_resolution)?;
        self.stamp_format_for(&event.payload)?;
        ids::validate_id_component(&event.change_id)?;
        ids::validate_id_component(&event.event_id)?;
        let mut body = serde_json::to_vec_pretty(event)?;
        body.push(b'\n');
        Ok(body)
    }

    fn write_event(&self, event: &Event) -> Result<()> {
        let body = self.event_bytes(event)?;
        let dir = self.events_dir(&event.change_id);
        create_private_dir_all(&dir)?;
        let path = dir.join(format!("{}.json", event.event_id));
        write_exclusive(&path, &body)
            .with_context(|| format!("cannot append event {}", event.event_id))
    }

    /// Check the exact event after an append error, including a directory
    /// fsync failure after publication. An unreadable or different file is
    /// ambiguous and must not be treated as an absent event.
    pub fn event_is_published(&self, event: &Event) -> Result<bool> {
        ids::validate_id_component(&event.change_id)?;
        self.event_is_published_at(event, &self.events_dir(&event.change_id), false)
    }

    /// Where an event stands after its append reported an error: `visible-unconfirmed`
    /// when the exact event is readable but its publication did not complete,
    /// `absent` when it is not in the ledger, `unknown` when the ledger could
    /// not be read to tell.
    pub(crate) fn publication_after_failed_append(&self, event: &Event) -> &'static str {
        match self.event_is_published(event) {
            Ok(true) => "visible-unconfirmed",
            Ok(false) => "absent",
            Err(_) => "unknown",
        }
    }

    pub(crate) fn repository_event_is_published(&self, event: &Event) -> Result<bool> {
        self.event_is_published_at(event, &self.repository_events_dir(), true)
    }

    fn event_is_published_at(
        &self,
        event: &Event,
        directory: &Path,
        repository: bool,
    ) -> Result<bool> {
        if event.event_id.is_empty() {
            return Ok(false);
        }
        Ok(self
            .published_event_file(&serde_json::to_value(event)?, directory, repository)?
            .is_some())
    }

    /// Retain the descriptor whose complete content was checked, so durability
    /// confirmation flushes that publication rather than reopening its name.
    fn published_event_file(
        &self,
        expected: &serde_json::Value,
        directory: &Path,
        repository: bool,
    ) -> Result<Option<(File, PathBuf)>> {
        let id = expected["event_id"].as_str().context("event has no ID")?;
        ids::validate_id_component(id)?;
        let path = directory.join(format!("{id}.json"));
        let mut backing = None;
        match File::open(&path) {
            Ok(file) => {
                let published: serde_json::Value = serde_json::from_reader(&file)?;
                if &published != expected {
                    bail!("published event {id} differs from the attempted event");
                }
                backing = Some((file, directory.to_path_buf()));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("cannot inspect {}", path.display()))
            }
        }
        for (path, batch) in import_batches_with_paths(&self.root)? {
            let values = if repository {
                &batch.repository_events
            } else if expected["change_id"].as_str() == Some(batch.change_id.as_str()) {
                &batch.events
            } else {
                continue;
            };
            let mut matching = values
                .iter()
                .filter(|value| value["event_id"].as_str() == Some(id));
            let Some(published) = matching.next() else {
                continue;
            };
            if published != expected || matching.any(|value| value != expected) {
                bail!("published event {id} differs from the attempted event");
            }
            if backing.is_none() {
                let file = File::open(&path)?;
                let held: ImportBatch = serde_json::from_reader(&file)?;
                if serde_json::to_value(&held)? != serde_json::to_value(&batch)? {
                    bail!("import backing event {id} changed during confirmation");
                }
                backing = Some((
                    file,
                    path.parent().context("import has no parent")?.to_path_buf(),
                ));
            }
        }
        Ok(backing)
    }

    /// Record that this store now holds events an older build would skip.
    ///
    /// The format barrier only works if the store says which format it is. A
    /// ledger created by an older arc keeps its stamp until something writes
    /// an event that older arc would not understand — and a skipped lifecycle
    /// event is how a closed change gets read as open and closed a second way.
    /// Stamping at that moment, rather than on every open, means a build that
    /// only read a ledger never locks its owner out of it.
    fn stamp_session_resolution(
        &self,
        resolution: Option<crate::model::SessionResolution>,
    ) -> Result<()> {
        if resolution == Some(crate::model::SessionResolution::Unresolved) {
            self.stamp_format(Some(5))?;
        }
        Ok(())
    }

    pub(crate) fn adopt_concurrency(&self) -> Result<()> {
        self.refuse_read_only()?;
        self.stamp_format(Some(11))
    }

    pub(crate) fn adopt_base_passes(&self) -> Result<()> {
        self.refuse_read_only()?;
        self.stamp_format(Some(10))
    }

    pub(crate) fn adopt_budgets(&self) -> Result<()> {
        self.refuse_read_only()?;
        self.stamp_format(Some(9))
    }

    pub(crate) fn adopt_budget_modes(&self) -> Result<()> {
        self.refuse_read_only()?;
        self.stamp_format(Some(17))
    }

    fn stamp_format_for(&self, payload: &Payload) -> Result<()> {
        if crate::gate_budget::payload_uses_budget_mode(payload) {
            self.adopt_budget_modes()?;
        }
        if crate::gate_work::payload_uses_work(payload) {
            self.stamp_format(Some(12))?;
        }
        if crate::gate_suspension::payload_uses_suspension(payload) {
            self.stamp_format(Some(13))?;
        }
        if crate::gate_concurrency::payload_uses_concurrency(payload) {
            self.adopt_concurrency()?;
        }
        if crate::gate_budget::budgeted_payload(payload) {
            self.adopt_budgets()?;
        }
        if payload_uses_review_rounds(payload) {
            self.stamp_format(Some(14))?;
        }
        if payload_uses_cross_repo_lands_with(payload) {
            self.stamp_format(Some(15))?;
        }
        if payload_uses_final_round_max_lines(payload) {
            self.stamp_format(Some(16))?;
        }
        let introduced_in = match payload {
            Payload::GateBaselineRecorded { .. } | Payload::VerificationBaseReused { .. } => {
                Some(10)
            }
            // An older reader ignores the field and keeps a finding resolved
            // that the event reopens, so it must refuse the store instead.
            Payload::VerdictRecorded { dispositions, .. }
            | Payload::AuditVerdictRecorded { dispositions, .. }
                if !dispositions.is_empty() =>
            {
                Some(7)
            }
            // An older reader ignores an extent and reads the obligation as
            // discharged by a read that does not cover it.
            Payload::DebtDeclared {
                extent: Some(_), ..
            }
            | Payload::AuditVerdictRecorded {
                extent: Some(_), ..
            } => Some(7),
            Payload::ChangeProvisionallyIntegrated { .. }
            | Payload::ProvisionalIntegrationResolved { .. } => Some(7),
            Payload::VerdictRecorded {
                authority_observed: Some(_),
                ..
            } => Some(7),
            Payload::ExternalVerdictRecorded { .. }
            | Payload::ReadyToSend { .. }
            | Payload::IntegrationAsserted {
                external_reference: Some(_),
                ..
            }
            | Payload::ChangeIntegrated {
                authorization:
                    Some(crate::model::AuthorizationBasis {
                        external_verdict: Some(_),
                        ..
                    }),
                ..
            } => Some(4),
            Payload::ChangeIntegrated {
                authorization: Some(authorization),
                ..
            } if authorization.verdict_event_id.is_none() => Some(3),
            // An older reader follows an approval through every rewrite, the
            // ones that changed content included.
            Payload::HistoryRewritten { .. } => Some(6),
            // An older reader skips the candidate ledger and would report a
            // registered candidate's pin as unregistered, and skips relations
            // and would explain a change with recorded reads as having none.
            payload if is_candidate_payload(payload) => Some(7),
            Payload::ContextRead { .. }
            | Payload::ContextDeclared { .. }
            | Payload::ContextCaptureReported { .. } => Some(7),
            Payload::HistoryRewriteWithdrawn { .. }
            | Payload::ChangeRolesAsserted { .. }
            | Payload::ChangeCheckoutBound { .. }
            | Payload::SlotLeased { .. }
            | Payload::SlotReleased { .. } => Some(7),
            // An older reader skips a post-integration disposition and reports
            // the finding with no disposition after it shipped.
            Payload::PostIntegrationDispositionRecorded { .. } => Some(7),
            // An older reader skips a post-integration verification and reports
            // the integrated change with nothing observed after it shipped.
            Payload::PostIntegrationVerificationRecorded { .. } => Some(7),
            // An older reader lists a journal-subject dispatch as unattributed
            // and skips a binding, reporting a bound run as unbound.
            Payload::RunDispatched {
                journal: Some(_), ..
            }
            | Payload::RunBound { .. }
            | Payload::CostFactsRetained { .. } => Some(7),
            // An older reader projects a record that a change needs no entry
            // as an entry with an empty category and body.
            Payload::ChangelogRecorded {
                no_entry_reason: Some(_),
                ..
            } => Some(7),
            // An older reader skips a relation and integrates one member
            // alone, and skips a landing and reads its members as open.
            Payload::LandsWithDeclared { .. }
            | Payload::LandsWithWithdrawn { .. }
            | Payload::LandingPrepared { .. }
            | Payload::LandingCompleted { .. }
            | Payload::LandingAbandoned { .. } => Some(7),
            // An older reader skips a checkpoint and reports none recorded.
            Payload::CheckpointRecorded { .. } => Some(7),
            Payload::ChangeIntegrated { .. } | Payload::IntegrationAsserted { .. } => Some(2),
            _ => None,
        };
        self.stamp_format(introduced_in)
    }

    /// Decide the format barrier from imported JSON. Candidate event kinds
    /// share their classification with typed records.
    #[cfg(test)]
    fn stamp_format_for_value(&self, value: Option<&serde_json::Value>) -> Result<()> {
        if value.is_some_and(has_budget_mode_semantics) {
            self.adopt_budget_modes()?;
        }
        if value.is_some_and(has_final_round_max_lines_semantics) {
            self.stamp_format(Some(16))?;
        }
        if value.is_some_and(has_cross_repo_lands_with_semantics) {
            self.stamp_format(Some(15))?;
        }
        if value.is_some_and(has_review_round_semantics) {
            self.stamp_format(Some(14))?;
        }
        if value.is_some_and(has_work_semantics) {
            self.stamp_format(Some(12))?;
        }
        if value.is_some_and(has_suspension_semantics) {
            self.stamp_format(Some(13))?;
        }
        if value.is_some_and(has_concurrent_semantics) {
            self.adopt_concurrency()?;
        }
        if value.is_some_and(has_base_pass_semantics) {
            self.adopt_base_passes()?;
        }
        if value.is_some_and(has_budget_semantics) {
            self.adopt_budgets()?;
        }
        if value
            .and_then(|value| value.get("session_resolution"))
            .and_then(serde_json::Value::as_str)
            == Some("unresolved")
        {
            self.stamp_format(Some(5))?;
        }
        let introduced_in = match value
            .and_then(|value| value.get("event_type"))
            .and_then(serde_json::Value::as_str)
        {
            Some("verdict-recorded") | Some("audit-verdict-recorded")
                if value
                    .and_then(|value| value.get("dispositions"))
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|dispositions| !dispositions.is_empty()) =>
            {
                Some(7)
            }
            Some("debt-declared") | Some("audit-verdict-recorded")
                if value
                    .and_then(|value| value.get("extent"))
                    .is_some_and(|extent| !extent.is_null()) =>
            {
                Some(7)
            }
            Some("external-verdict-recorded") | Some("ready-to-send") => Some(4),
            Some("history-rewritten") => Some(6),
            Some("verdict-recorded")
                if value
                    .and_then(|value| value.get("authority_observed"))
                    .is_some_and(|observed| !observed.is_null()) =>
            {
                Some(7)
            }
            Some(event_type) if is_candidate_event_type(event_type) => Some(7),
            Some("context-read") | Some("context-declared") | Some("context-capture-reported") => {
                Some(7)
            }
            Some("history-rewrite-withdrawn")
            | Some("change-roles-asserted")
            | Some("change-checkout-bound") => Some(7),
            Some("post-integration-disposition-recorded")
            | Some("post-integration-verification-recorded") => Some(7),
            Some("run-bound") | Some("cost-facts-retained") => Some(7),
            Some("run-dispatched")
                if value
                    .and_then(|value| value.get("journal"))
                    .is_some_and(|journal| !journal.is_null()) =>
            {
                Some(7)
            }
            Some("changelog-recorded")
                if value
                    .and_then(|value| value.get("no_entry_reason"))
                    .is_some_and(|reason| !reason.is_null()) =>
            {
                Some(7)
            }
            Some("integration-asserted")
                if value
                    .and_then(|value| value.get("external_reference"))
                    .and_then(serde_json::Value::as_str)
                    .is_some() =>
            {
                Some(4)
            }
            Some("change-integrated")
                if value
                    .and_then(|value| value.get("authorization"))
                    .and_then(serde_json::Value::as_object)
                    .is_some_and(authorization_has_external_verdict) =>
            {
                Some(4)
            }
            Some("change-integrated")
                if value
                    .and_then(|value| value.get("authorization"))
                    .and_then(serde_json::Value::as_object)
                    .is_some_and(authorization_has_no_verdict) =>
            {
                Some(3)
            }
            Some("change-provisionally-integrated" | "provisional-integration-resolved") => Some(7),
            Some(
                "lands-with-declared"
                | "lands-with-withdrawn"
                | "landing-prepared"
                | "landing-completed"
                | "landing-abandoned"
                | "checkpoint-recorded",
            ) => Some(7),
            Some("change-integrated") | Some("integration-asserted") => Some(2),
            _ => None,
        };
        self.stamp_format(introduced_in)
    }

    fn stamp_format(&self, introduced_in: Option<u32>) -> Result<()> {
        let Some(introduced_in) = introduced_in else {
            return Ok(());
        };
        // Different changes have different transition locks, but all of them
        // update this one monotonic barrier. Serialize the read-modify-rename
        // so a stale writer for an older format cannot land after a newer one.
        let _format = self.lock_format()?;
        self.stamp_format_locked(introduced_in)
    }

    fn stamp_format_locked(&self, introduced_in: u32) -> Result<()> {
        let config_path = self.root.join("config.json");
        let mut cfg: StoreConfig = match fs::read(&config_path) {
            Ok(bytes) => serde_json::from_slice(&bytes).context("malformed arc config.json")?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let cfg = StoreConfig {
                    schema_version: introduced_in,
                    repository_id: self.repository_id.clone(),
                    created_at: chrono::Utc::now(),
                };
                write_exclusive(&config_path, &serde_json::to_vec_pretty(&cfg)?)?;
                return Ok(());
            }
            Err(error) => return Err(error.into()),
        };
        if cfg.schema_version >= introduced_in {
            return Ok(());
        }
        cfg.schema_version = introduced_in;
        let body = serde_json::to_vec_pretty(&cfg)?;
        let temporary = config_path.with_extension(format!("json.{}", ids::new_identifier()));
        forget_shared_reads(Some(&self.root));
        let publish = (|| -> Result<()> {
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)
                .with_context(|| format!("cannot create {}", temporary.display()))?;
            file.write_all(&body)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&temporary, &config_path).with_context(|| {
                format!("cannot stamp store format in {}", config_path.display())
            })?;
            let directory = File::open(&self.root)
                .with_context(|| format!("cannot fsync {}", self.root.display()))?;
            directory
                .sync_all()
                .with_context(|| format!("cannot fsync {}", self.root.display()))?;
            Ok(())
        })();
        if publish.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        publish
    }

    /// Repair stores written during the format-3 omission window. Those
    /// ledgers already contain waiver-only integration events that a format-2
    /// reader cannot decode, so restoring the barrier records an existing fact
    /// rather than upgrading an otherwise old-readable store on mere access.
    fn repair_missing_format_three_stamp(&self) -> Result<()> {
        let config_path = self.root.join("config.json");
        let cfg: StoreConfig = serde_json::from_slice(&fs::read(&config_path)?)
            .context("malformed arc config.json")?;
        if cfg.schema_version >= 3 || !self.contains_waiver_only_integration()? {
            return Ok(());
        }
        self.stamp_format(Some(3))
    }

    fn contains_waiver_only_integration(&self) -> Result<bool> {
        let changes = self.changes_dir();
        let entries = match fs::read_dir(&changes) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => {
                return Err(error).with_context(|| format!("cannot read {}", changes.display()))
            }
        };
        for change in entries {
            let events = change?.path().join("events");
            let event_entries = match event_entries(&events) {
                Ok(entries) => entries,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    return Err(error).with_context(|| format!("cannot read {}", events.display()))
                }
            };
            for event in event_entries {
                let path = event?.path();
                if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                    continue;
                }
                let Ok(value) = serde_json::from_slice::<serde_json::Value>(&fs::read(&path)?)
                else {
                    continue;
                };
                if value.get("event_type").and_then(serde_json::Value::as_str)
                    == Some("change-integrated")
                    && value
                        .get("authorization")
                        .and_then(serde_json::Value::as_object)
                        .is_some_and(authorization_has_no_verdict)
                {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    pub(crate) fn refuse_read_only(&self) -> Result<()> {
        if self.read_only {
            bail!("this ledger handle was opened for reading and records nothing");
        }
        Ok(())
    }

    /// Under `require_declared_actor`, refuse to record an event whose author
    /// nobody claimed.
    ///
    /// The check lives at the append rather than at the command, because no
    /// list of writing commands stays accurate as commands are added, and what
    /// the policy is about is the permanence of the record.
    ///
    /// A bundle import is deliberately outside this. Its events are another
    /// repository's history being transferred, not this session's claim about
    /// who acted, and a ledger that cannot receive history is worse than one
    /// that receives an identity it would not have written itself.
    fn refuse_undeclared_author(&self, event: &Event) -> Result<()> {
        let delegated = event
            .on_behalf_of
            .as_deref()
            .is_some_and(|subject| !subject.trim().is_empty());
        let declared =
            event.actor_source.is_some_and(ActorSource::declared) && !event.actor.trim().is_empty();
        if delegated || declared {
            return Ok(());
        }
        if !self.require_declared_actor {
            return Ok(());
        }
        bail!(
            "policy requires a declared actor (declared by {}): {:?} on event {} was not declared by anyone. Pass --actor or set ARC_ACTOR.",
            if self.require_declared_actor_sources.is_empty() {
                "source unavailable".to_string()
            } else {
                self.require_declared_actor_sources.join(", ")
            },
            event.actor,
            event.event_id
        )
    }

    /// The current view of one change: its events reduced, with every
    /// recorded revision followed forward through the repository's recorded
    /// history rewrites.
    ///
    /// Reducing the events directly answers in the revisions that were
    /// recorded, which after a rewrite name commits this repository does not
    /// hold. Both answers are legitimate and they are wanted in different
    /// places, so the store offers the resolved one and every reader that
    /// wants the repository's own terms takes it from here rather than
    /// remembering to resolve.
    ///
    /// A projection whose rewrites cannot be read is refused rather than
    /// answered without them. An unreadable map and no rewrite at all are
    /// different facts that look identical in the answer: every revision would
    /// come back at its pre-rewrite value, naming commits this repository does
    /// not hold, and every reader would present that as the current state.
    /// `arc doctor` reports the contradiction as `invalid-rewrite-mapping`,
    /// which is where the refusal points.
    pub fn project_state(
        &self,
        events: &[Event],
        rewrites: &crate::rewrite::RewriteMap,
    ) -> Result<crate::state::ChangeState> {
        self.project_state_in(&self.privilege_scope()?, events, rewrites)
    }

    /// `project_state` judged by a scope the caller derived for this read.
    pub fn project_state_in(
        &self,
        scope: &Arc<PrivilegeScope>,
        events: &[Event],
        rewrites: &crate::rewrite::RewriteMap,
    ) -> Result<crate::state::ChangeState> {
        self.project_state_with_repository(scope, events, rewrites, &self.repository_events()?)
    }

    /// `project_state` as of `event_id`: the relations and landings recorded
    /// after it are left out, so a landing completed later neither closes
    /// the change nor holds it pending.
    pub fn project_state_before(
        &self,
        events: &[Event],
        rewrites: &crate::rewrite::RewriteMap,
        event_id: &str,
    ) -> Result<crate::state::ChangeState> {
        let repository_events: Vec<Event> = self
            .repository_events()?
            .iter()
            .filter(|event| {
                event.event_id.as_str() <= event_id || !crate::landing::is_landing_fact(event)
            })
            .cloned()
            .collect();
        self.project_state_with_repository(
            &self.privilege_scope()?,
            events,
            rewrites,
            &repository_events,
        )
    }

    fn project_state_with_repository(
        &self,
        scope: &Arc<PrivilegeScope>,
        events: &[Event],
        rewrites: &crate::rewrite::RewriteMap,
        repository_events: &[Event],
    ) -> Result<crate::state::ChangeState> {
        self.project_state_with_landings(
            scope,
            events,
            rewrites,
            repository_events,
            &crate::landing::Landings::from_events(repository_events),
        )
    }

    /// `project_state_with_repository` with the landings of
    /// `repository_events` already gathered.
    fn project_state_with_landings(
        &self,
        scope: &Arc<PrivilegeScope>,
        events: &[Event],
        rewrites: &crate::rewrite::RewriteMap,
        repository_events: &[Event],
        landings: &crate::landing::Landings,
    ) -> Result<crate::state::ChangeState> {
        let shared = if rewrites.is_empty() {
            crate::state::empty_rewrites()
        } else {
            Arc::new(rewrites.clone())
        };
        self.project_state_with_shared_rewrites(scope, events, &shared, repository_events, landings)
    }

    fn project_state_with_shared_rewrites(
        &self,
        scope: &Arc<PrivilegeScope>,
        events: &[Event],
        rewrites: &Arc<crate::rewrite::RewriteMap>,
        repository_events: &[Event],
        landings: &crate::landing::Landings,
    ) -> Result<crate::state::ChangeState> {
        let reduce = crate::perf::phase("reduce");
        crate::perf::count("changes_reduced", 1);
        let change_id = events.first().map(|event| event.change_id.clone());
        let derived = change_id
            .as_deref()
            .map(|change_id| landings.derived_events(change_id))
            .unwrap_or_default();
        let joined;
        let events = if derived.is_empty() {
            events
        } else {
            joined = crate::landing::with_derived(events, derived);
            joined.as_slice()
        };
        let full_repo_events;
        let reduction_repo_events = if events
            .iter()
            .any(|event| matches!(event.payload, Payload::VerificationBaseReused { .. }))
        {
            let cwd = self
                .operator_policy_path
                .as_deref()
                .and_then(Path::parent)
                .and_then(Path::parent)
                .context("base-pass replay needs the retained Git object store")?;
            full_repo_events = self.repository_events()?;
            crate::base_pass::validate_events(cwd, events, &full_repo_events, scope)?;
            full_repo_events.as_slice()
        } else {
            repository_events
        };
        let mut state = crate::state::reduce_following_with_shared_rewrites(
            events,
            rewrites,
            reduction_repo_events,
        )?;
        state.review_clearance = self.review_clearance;
        state.budget_suspensions =
            crate::gate_suspension::recorded(reduction_repo_events, &self.repository_id);
        state.privilege_scope = Some(Arc::clone(scope));
        if let Some(git_dir) = self.review_context_git_dir() {
            state.review_context = crate::review_context::load(git_dir, &state, None);
        }
        if let Some(change_id) = change_id.as_deref() {
            state.lands_with = landings.partners(change_id);
            state.cross_repo_lands_with = landings.cross_repo_partners(change_id);
            state.pending_landing = landings.pending(change_id).map(str::to_string);
        }
        state.apply_privilege_scope(Arc::clone(scope), events);
        crate::replica::localize_change(&self.repository_id, events, &mut state);
        drop(reduce);
        let _round_trip = crate::perf::phase("round_trip");
        let mut round_trip = std::mem::take(&mut state.round_trip);
        round_trip.join(
            &state,
            reduction_repo_events,
            &crate::custody::Custody::at(&self.root),
        );
        state.round_trip = round_trip;
        Ok(state)
    }

    /// One change's state from one read of the ledger: its import batches,
    /// repository events and scope each read once.
    pub fn state(&self, change_id: &str) -> Result<crate::state::ChangeState> {
        let read = self.read()?;
        read.scope()?;
        read.state(change_id)
    }

    /// One change's state, reduced once per process while it shares reads:
    /// every input of the reduction is then a shared read, so a later reader
    /// of the same change would reduce the same events to the same state.
    fn shared_state(
        &self,
        change_id: &str,
        reduce: impl FnOnce() -> Result<crate::state::ChangeState>,
    ) -> Result<crate::state::ChangeState> {
        if !self.shares_reads() {
            return reduce();
        }
        if let Some(held) = self.held_state(change_id) {
            crate::perf::cache("change_states", true);
            return Ok(held.as_ref().clone());
        }
        crate::perf::cache("change_states", false);
        let state = Arc::new(reduce()?);
        shared::with(&self.root, |memo| {
            memo.change_states
                .insert(change_id.to_string(), Arc::clone(&state))
        });
        Ok(Arc::unwrap_or_clone(state))
    }

    /// A change's state as the process already holds it: from the ledger's
    /// readable states once read, else from an earlier read of the change.
    /// A change forgotten since the readable states were held is not served
    /// from them: its entry there is the one the forgetting made stale.
    fn held_state(&self, change_id: &str) -> Option<HeldState> {
        if !self.shares_reads() {
            return None;
        }
        shared::with(&self.root, |memo| {
            if let Some((states, _)) = &memo.states {
                if !memo.stale.contains(change_id) && states.contains_key(change_id) {
                    return Some(HeldState::InMap(Arc::clone(states), change_id.to_string()));
                }
            }
            memo.change_states
                .get(change_id)
                .map(|state| HeldState::Alone(Arc::clone(state)))
        })
    }

    /// The writers held for a change while this handle shares reads.
    fn held_writers(&self, change_id: &str) -> Option<Vec<SessionWriter>> {
        if !self.shares_reads() {
            return None;
        }
        let held = shared::with(&self.root, |memo| {
            memo.change_writers.get(change_id).cloned()
        });
        crate::perf::cache("change_writers", held.is_some());
        held
    }

    /// Hold a change's writers while this handle shares reads.
    fn hold_writers(&self, change_id: &str, writers: impl FnOnce() -> Vec<SessionWriter>) {
        if !self.shares_reads() {
            return;
        }
        let writers = writers();
        shared::with(&self.root, |memo| {
            memo.change_writers.insert(change_id.to_string(), writers)
        });
    }

    /// What the receiver permits, derived from the ledger as it stands.
    ///
    /// The scope is a value the caller holds for one read, never state kept on
    /// the store: an import, an append or a replica change made through any
    /// handle in the process changes what the next derivation answers, and a
    /// scope kept past that would judge events by permissions that no longer
    /// hold. A reader of several changes reads them through one `read`, or
    /// derives the scope once and passes it to `project_state_in`; a reader
    /// that writes between reads derives a fresh one for each.
    pub fn privilege_scope(&self) -> Result<Arc<PrivilegeScope>> {
        self.shared_or(
            "scope",
            |memo| &mut memo.scope,
            || Ok(Arc::new(PrivilegeScope::for_store(self)?)),
        )
    }

    /// `privilege_scope` judging import batches a read already holds.
    fn privilege_scope_over(&self, batches: &[ImportBatch]) -> Result<Arc<PrivilegeScope>> {
        self.shared_or(
            "scope",
            |memo| &mut memo.scope,
            || Ok(Arc::new(PrivilegeScope::for_batches(self, batches)?)),
        )
    }

    /// Whether this handle shares the process's reads of its ledger.
    fn shares_reads(&self) -> bool {
        shared::enabled()
    }

    /// A shared value when this handle shares reads and one is held, else the
    /// value `read` gives, held for later reads when it succeeds.
    fn shared_or<T: Clone>(
        &self,
        name: &'static str,
        held: impl Fn(&mut shared::Memo) -> &mut Option<T>,
        read: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        if !self.shares_reads() {
            return read();
        }
        if let Some(value) = shared::with(&self.root, |memo| held(memo).clone()) {
            crate::perf::cache(name, true);
            return Ok(value);
        }
        crate::perf::cache(name, false);
        let value = read()?;
        // A read that ran while the memo was unlocked holds the same files.
        shared::with(&self.root, |memo| *held(memo) = Some(value.clone()));
        Ok(value)
    }

    /// The replica events `read` gives, read once when this handle shares reads.
    pub(crate) fn shared_replica_events(
        &self,
        read: impl FnOnce() -> Result<Vec<crate::replica::ReplicaEvent>>,
    ) -> Result<Vec<crate::replica::ReplicaEvent>> {
        self.shared_or("replica_events", |memo| &mut memo.replica_events, read)
    }

    /// The published import batches, read once when this handle shares reads.
    pub(crate) fn import_batches(&self) -> Result<Vec<ImportBatch>> {
        self.shared_or(
            "import_batches",
            |memo| &mut memo.import_batches,
            || import_batches(&self.root),
        )
    }

    /// Open one read of the ledger as it stands.
    pub fn read(&self) -> Result<LedgerRead<'_>> {
        Ok(LedgerRead {
            store: self,
            batches: self.import_batches()?,
            scope: Default::default(),
            rewrites: Default::default(),
            repository_events: Default::default(),
            landings: Default::default(),
            closed_cache: Default::default(),
        })
    }

    pub(crate) fn review_context_git_dir(&self) -> Option<&Path> {
        self.operator_policy_path
            .as_deref()
            .and_then(Path::parent)
            .and_then(Path::parent)
            .filter(|directory| directory.join("HEAD").is_file())
    }

    /// Readable changes for an aggregate view. A per-change failure is named
    /// on stderr; failures reading the shared ledger or rewrite map refuse
    /// the observation because they cannot be attributed to one change.
    ///
    /// The scope is derived once for the whole view, so the cost of an
    /// aggregate read does not multiply by the number of changes.
    pub fn readable_states(&self) -> Result<BTreeMap<String, crate::state::ChangeState>> {
        Ok(self.readable_states_shared()?.as_ref().clone())
    }

    /// Print per-change unreadable warnings at most once per store until
    /// invalidated when read sharing is active.
    fn report_warnings_once(&self, warnings: &[String]) {
        if warnings.is_empty() {
            return;
        }
        let should_print = if self.shares_reads() {
            shared::with(&self.root, |memo| {
                if memo.warnings_reported {
                    false
                } else {
                    memo.warnings_reported = true;
                    true
                }
            })
        } else {
            true
        };
        if should_print {
            for warning in warnings {
                eprintln!("{warning}");
            }
        }
    }

    /// `readable_states`, shared with every other reader in the process
    /// rather than copied.
    pub fn readable_states_shared(
        &self,
    ) -> Result<Arc<BTreeMap<String, crate::state::ChangeState>>> {
        if self.shares_reads() {
            self.refresh_stale_states()?;
        }
        let (states, warnings) = self.shared_or(
            "states",
            |memo| &mut memo.states,
            || {
                let (states, warnings) = self.read_states()?;
                Ok((Arc::new(states), Arc::new(warnings)))
            },
        )?;
        self.report_warnings_once(&warnings);
        Ok(states)
    }

    /// Reduce again each change forgotten since the readable states were held,
    /// and put it back in place; a change gone from the ledger leaves them.
    fn refresh_stale_states(&self) -> Result<()> {
        let taken = shared::with(&self.root, |memo| {
            if memo.stale.is_empty() {
                return None;
            }
            let stale = std::mem::take(&mut memo.stale);
            memo.warnings_reported = false;
            Some((memo.states.take()?, stale))
        });
        let Some(((mut states, mut warnings), stale)) = taken else {
            return Ok(());
        };
        let read = self.read()?;
        read.rewrites()?;
        let present: BTreeSet<String> = read.change_ids()?.into_iter().collect();
        let held = Arc::make_mut(&mut states);
        let notes = Arc::make_mut(&mut warnings);
        for change_id in stale {
            let warning = format!("warning: unreadable change {change_id}:");
            notes.retain(|note| !note.starts_with(&warning));
            held.remove(&change_id);
            if !present.contains(&change_id) {
                continue;
            }
            match read.reduce(&change_id) {
                Ok(state) => {
                    held.insert(change_id, state);
                }
                Err(error) => notes.push(format!("{warning} {error:#}")),
            }
        }
        shared::with(&self.root, |memo| memo.states = Some((states, warnings)));
        Ok(())
    }

    /// Load orientation-ready change states along with any per-change
    /// unreadable warnings. When `claim_warnings` is true, marks the store's
    /// warnings as reported in the shared memo so later callers in the same
    /// process do not print them to stderr before the caller renders them.
    fn load_orientation_states_shared(&self, claim_warnings: bool) -> Result<ReadableStates> {
        if self.shares_reads() {
            if let Some((states, warnings)) = shared::with(&self.root, |memo| {
                let hit = memo.orientation_states.clone();
                if hit.is_some() && claim_warnings {
                    memo.warnings_reported = true;
                }
                hit
            }) {
                crate::perf::cache("states", true);
                return Ok((states, warnings));
            }
            // If full states are already loaded cleanly in this process, reuse
            // them directly without reading the summary index.
            self.refresh_stale_states()?;
            if let Some((states, warnings)) = shared::with(&self.root, |memo| {
                let hit = memo.states.clone();
                if hit.is_some() && claim_warnings {
                    memo.warnings_reported = true;
                }
                hit
            }) {
                crate::perf::cache("states", true);
                return Ok((states, warnings));
            }
        }
        let (states, warnings) = self.read_orientation_states()?;
        let shared_states = Arc::new(states);
        let shared_warnings = Arc::new(warnings);
        if self.shares_reads() {
            crate::perf::cache("states", false);
            shared::with(&self.root, |memo| {
                memo.orientation_states =
                    Some((Arc::clone(&shared_states), Arc::clone(&shared_warnings)));
                if claim_warnings {
                    memo.warnings_reported = true;
                }
            });
        }
        Ok((shared_states, shared_warnings))
    }

    /// Orientation-ready change states along with per-change unreadable
    /// warnings, suppressing direct stderr emission so aggregate views can
    /// fold or prefix warnings themselves.
    pub(crate) fn readable_orientation_states_with_warnings_shared(
        &self,
    ) -> Result<ReadableStates> {
        self.load_orientation_states_shared(true)
    }

    /// Orientation-ready change states: full `ChangeState` for every open or
    /// uncacheable change, and compact validated summaries from
    /// `.git/arc/cache/closed-summary-v1.json` for closed changes. Kept
    /// separate from full `states` in the process memo so full-history readers
    /// never observe summary-trimmed closed states.
    pub(crate) fn readable_orientation_states_shared(
        &self,
    ) -> Result<Arc<BTreeMap<String, crate::state::ChangeState>>> {
        let (states, warnings) = self.load_orientation_states_shared(false)?;
        self.report_warnings_once(&warnings);
        Ok(states)
    }

    /// Whether the process holds clean shared orientation or full states.
    pub(crate) fn has_clean_shared_orientation_states(&self) -> bool {
        if !self.shares_reads() {
            return false;
        }
        shared::with(&self.root, |memo| {
            memo.orientation_states
                .as_ref()
                .is_some_and(|(_, warnings)| warnings.is_empty())
                || memo
                    .states
                    .as_ref()
                    .is_some_and(|(_, warnings)| warnings.is_empty())
        })
    }

    /// Repository events for read-only orientation projections (`open_deferrals`,
    /// `gate_suspension::in_force_on`), reusing the validated
    /// `repo-inputs-v1.json` cache when present.
    pub(crate) fn orientation_repository_events(&self) -> Result<Arc<Vec<Event>>> {
        if self.shares_reads() {
            if let Some(held) = shared::with(&self.root, |memo| {
                memo.orientation_repository_events
                    .clone()
                    .or_else(|| memo.repository_events.clone())
            }) {
                crate::perf::cache("repository_events", true);
                return Ok(held);
            }
        }
        self.repository_events()
    }

    /// Session writers of repository-scoped events for `catchup` session
    /// recency ranking, reusing compacted writers from `repo-inputs-v1.json`
    /// when present.
    pub(crate) fn orientation_repository_writers(&self) -> Result<Vec<SessionWriter>> {
        if self.shares_reads() {
            if let Some(held) = shared::with(&self.root, |memo| {
                memo.orientation_repository_writers.clone()
            }) {
                return Ok(held);
            }
        }
        Ok(SessionWriter::of(&self.repository_events()?))
    }

    /// Every readable change's orientation-ready state, using the validated
    /// repository-inputs cache and packed closed-summary cache for closed
    /// changes.
    pub(crate) fn read_orientation_states(
        &self,
    ) -> Result<(BTreeMap<String, crate::state::ChangeState>, Vec<String>)> {
        self.read_orientation_states_inner(true)
    }

    /// Read orientation-ready states using existing validated caches without
    /// writing or modifying any cache files on disk.
    pub(crate) fn read_orientation_states_readonly(
        &self,
    ) -> Result<(BTreeMap<String, crate::state::ChangeState>, Vec<String>)> {
        self.read_orientation_states_inner(false)
    }

    fn read_orientation_states_inner(
        &self,
        persist: bool,
    ) -> Result<(BTreeMap<String, crate::state::ChangeState>, Vec<String>)> {
        // Parse `closed-summary-v1.json` in parallel with `repo-inputs-v1.json`
        // so the two independent cache files overlap rather than serialize.
        let (cached_read, preloaded_summary) = std::thread::scope(|scope| {
            let summary_handle = scope.spawn(|| closed_cache::preload_summary_index(self));
            let cached_read = closed_cache::try_open_cached_read(self);
            let preloaded_summary = summary_handle.join().unwrap_or(None);
            (cached_read, preloaded_summary)
        });
        let (read, repo_inputs_hit) = match cached_read {
            Some(read) => (read, true),
            None => (self.read()?, false),
        };
        read.rewrites()?;
        let change_ids = read.change_ids()?;
        let read_states =
            closed_cache::read_orientation_states(&read, &change_ids, preloaded_summary, persist);
        if persist && !repo_inputs_hit {
            closed_cache::write_repo_inputs(&read);
        }
        let mut states = BTreeMap::new();
        let mut warnings = Vec::new();
        for (change_id, state) in change_ids.into_iter().zip(read_states) {
            match state {
                Ok(state) => {
                    states.insert(change_id, state);
                }
                Err(error) => {
                    warnings.push(format!("warning: unreadable change {change_id}: {error:#}"))
                }
            }
        }
        Ok((states, warnings))
    }

    /// Whether any change in this ledger records `branch` as its change branch.
    /// Uses orientation states when reading so closed changes do not incur full
    /// deserialization or per-change clones.
    pub(crate) fn has_recorded_branch(&self, branch: &str) -> Result<bool> {
        let (states, warnings) = if self.shares_reads() {
            let shared = self.readable_orientation_states_shared()?;
            let clean = self.has_clean_shared_orientation_states();
            if !clean {
                bail!("unreadable change in ledger");
            }
            return Ok(shared.values().any(|state| state.branch == branch));
        } else {
            self.read_orientation_states()?
        };
        if !warnings.is_empty() {
            bail!("unreadable change in ledger");
        }
        Ok(states.values().any(|state| state.branch == branch))
    }

    /// Every readable change's state, and a warning naming each unreadable one.
    pub(crate) fn read_states(
        &self,
    ) -> Result<(BTreeMap<String, crate::state::ChangeState>, Vec<String>)> {
        let read = self.read()?;
        read.rewrites()?;
        let mut states = BTreeMap::new();
        let mut warnings = Vec::new();
        let change_ids = read.change_ids()?;
        let read_states = read.states_held_once(&change_ids);
        for (change_id, state) in change_ids.into_iter().zip(read_states) {
            match state {
                Ok(state) => {
                    states.insert(change_id, state);
                }
                Err(error) => {
                    warnings.push(format!("warning: unreadable change {change_id}: {error:#}"))
                }
            }
        }
        Ok((states, warnings))
    }

    /// Every change's state in the ledger, failing on the first unreadable
    /// change. Reuses the process's shared map when already loaded with no
    /// unreadable changes; otherwise reduces changes in parallel.
    pub(crate) fn all_states_shared(&self) -> Result<AllStates> {
        if self.shares_reads() {
            self.refresh_stale_states()?;
            if let Some((states, warnings)) = shared::with(&self.root, |memo| memo.states.clone()) {
                if warnings.is_empty() {
                    crate::perf::cache("states", true);
                    return Ok(AllStates::Shared(states));
                }
            }
        }
        let read = self.read()?;
        read.rewrites()?;
        let change_ids = read.change_ids()?;
        let read_states = read.states_held_once(&change_ids);
        if self.shares_reads() {
            let mut map = BTreeMap::new();
            for (change_id, state) in change_ids.into_iter().zip(read_states) {
                let state = state.with_context(|| format!("cannot read change {change_id}"))?;
                map.insert(change_id, state);
            }
            let shared_map = Arc::new(map);
            let warnings = Arc::new(Vec::new());
            shared::with(&self.root, |memo| {
                memo.states = Some((Arc::clone(&shared_map), warnings));
            });
            crate::perf::cache("states", false);
            Ok(AllStates::Shared(shared_map))
        } else {
            let mut changes = Vec::with_capacity(change_ids.len());
            for (change_id, state) in change_ids.into_iter().zip(read_states) {
                changes.push(state.with_context(|| format!("cannot read change {change_id}"))?);
            }
            Ok(AllStates::Owned(changes))
        }
    }

    /// Every active rewrite this repository admits, flattened into one
    /// old-to-fate mapping. For readers that hold events already and still
    /// need the repository's own terms.
    pub fn rewrites(&self) -> Result<crate::rewrite::RewriteMap> {
        crate::rewrite::RewriteMap::load(self)
            .context("cannot read the recorded history rewrites; `arc doctor` reports which")
    }

    /// Whether this ledger holds `change_id`, in its own event files or in an
    /// import batch. An absent change is an answer here, where `load_events`
    /// refuses one.
    pub fn holds_change(&self, change_id: &str) -> Result<bool> {
        ids::validate_id_component(change_id)?;
        // Absence is the one answer that is not an error: a directory that
        // cannot be examined, or a link standing where one should be, is a
        // ledger that cannot be read. Both the change's directory and the
        // events directory beneath it are examined without following links.
        let events = self.events_dir(change_id);
        let mut present = true;
        for dir in [self.changes_dir().join(change_id), events] {
            match fs::symlink_metadata(&dir) {
                Ok(found) if found.is_dir() => {}
                Ok(_) => bail!("{} is not a directory of this ledger", dir.display()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    present = false;
                    break;
                }
                Err(error) => {
                    return Err(error).with_context(|| format!("cannot read {}", dir.display()))
                }
            }
        }
        if present {
            return Ok(true);
        }
        Ok(self
            .import_batches()?
            .iter()
            .any(|batch| batch.change_id == change_id))
    }

    /// All events of one change in ID order, preserving imported identities.
    pub fn load_events(&self, change_id: &str) -> Result<Vec<Event>> {
        self.load_events_in(change_id, &self.import_batches()?)
    }

    /// A change's events with those its completed landings derive for it,
    /// in ID order: the history a reader of its closure or debt reduces.
    pub fn load_events_with_landings(&self, change_id: &str) -> Result<Vec<Event>> {
        Ok(crate::landing::joined(
            &self.load_events(change_id)?,
            &self.repository_events()?,
        ))
    }

    /// `load_events` over import batches the caller already holds.
    pub fn load_events_in(&self, change_id: &str, batches: &[ImportBatch]) -> Result<Vec<Event>> {
        Ok(self.change_events(change_id, batches)?.as_ref().clone())
    }

    /// One change's typed events in ID order, as `typed_events` makes them
    /// from `raw_events_in`, typed once per process while it shares reads.
    fn change_events(&self, change_id: &str, batches: &[ImportBatch]) -> Result<Arc<Vec<Event>>> {
        if self.shares_reads() {
            if let Some(held) = shared::with(&self.root, |memo| {
                memo.change_events.get(change_id).cloned()
            }) {
                crate::perf::cache("change_events", true);
                return Ok(held);
            }
            crate::perf::cache("change_events", false);
        }
        let events = Arc::new(match self.typed_event_files(change_id, batches) {
            Some(events) => events,
            None => typed_events(self.raw_events_in(change_id, batches)?)?,
        });
        if self.shares_reads() {
            shared::with(&self.root, |memo| {
                memo.change_events
                    .insert(change_id.to_string(), Arc::clone(&events))
            });
        }
        Ok(events)
    }

    /// A change's typed events parsed straight from its event files, without
    /// the JSON tree a raw read builds. `None` when the change has imported
    /// events, or any file fails to read, parse or belong to the change: the
    /// raw read then answers, with its errors.
    fn typed_event_files(&self, change_id: &str, batches: &[ImportBatch]) -> Option<Vec<Event>> {
        if batches.iter().any(|batch| batch.change_id == change_id)
            || ids::validate_id_component(change_id).is_err()
        {
            return None;
        }
        let _phase = crate::perf::phase("enumerate");
        let entries = event_entries(&self.events_dir(change_id)).ok()?;
        crate::perf::ledger("change", "enumerations", 1);
        let mut events = Vec::new();
        for entry in entries {
            crate::perf::ledger("change", "entries", 1);
            let entry = entry.ok()?;
            if !entry.file_type().ok()?.is_file() {
                continue;
            }
            let name = entry.file_name();
            let Some(event_id) = name.to_str()?.strip_suffix(".json") else {
                continue;
            };
            ids::validate_id_component(event_id).ok()?;
            let bytes = shared::file(&entry.path()).ok()?;
            let event: Event = {
                let _phase = crate::perf::phase("decode");
                crate::perf::ledger("change", "decoded", 1);
                serde_json::from_slice(&bytes).ok()?
            };
            if event.change_id != change_id {
                return None;
            }
            events.push((event_id.to_string(), event));
        }
        events.sort_by(|a, b| a.0.cmp(&b.0));
        crate::perf::ledger("change", "typed", events.len() as u64);
        if let Some((id, _)) = events
            .iter()
            .find(|(_, event)| matches!(event.payload, Payload::ChangeOpened { .. }))
        {
            OPENING_IDS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert((self.root.clone(), change_id.to_string()), id.clone());
        }
        Some(
            events
                .into_iter()
                .map(|(_, event)| event)
                .filter(|event| !matches!(event.payload, Payload::Unknown))
                .collect(),
        )
    }

    /// Raw JSON events of one change. Export deliberately bypasses the
    /// typed Event enum so future event types and fields survive intact.
    pub fn raw_events(&self, change_id: &str) -> Result<Vec<(String, serde_json::Value)>> {
        self.raw_events_unseen(change_id, &BTreeSet::new())
    }

    /// `raw_events` over import batches the caller already holds.
    pub fn raw_events_in(
        &self,
        change_id: &str,
        batches: &[ImportBatch],
    ) -> Result<Vec<(String, serde_json::Value)>> {
        let (events, directory_present) = self.event_files_unseen(change_id, &BTreeSet::new())?;
        self.finish_raw_events(
            change_id,
            events,
            directory_present,
            batches,
            &BTreeSet::new(),
        )
    }

    /// Read only raw events whose IDs the caller has not already observed.
    /// Follow mode uses this to rescan directory entries without reparsing the
    /// complete ledger on every poll.
    pub fn raw_events_unseen(
        &self,
        change_id: &str,
        seen: &BTreeSet<String>,
    ) -> Result<Vec<(String, serde_json::Value)>> {
        let (events, directory_present) = self.event_files_unseen(change_id, seen)?;
        self.finish_raw_events(
            change_id,
            events,
            directory_present,
            &self.import_batches()?,
            seen,
        )
    }

    /// The change's event files not in `seen`, and whether its directory
    /// exists.
    fn event_files_unseen(
        &self,
        change_id: &str,
        seen: &BTreeSet<String>,
    ) -> Result<(Vec<(String, serde_json::Value)>, bool)> {
        if !seen.is_empty() || !self.shares_reads() {
            return self.read_event_files(change_id, seen);
        }
        if let Some(held) =
            shared::with(&self.root, |memo| memo.change_files.get(change_id).cloned())
        {
            crate::perf::cache("change_files", true);
            return Ok(held);
        }
        crate::perf::cache("change_files", false);
        let read = self.read_event_files(change_id, seen)?;
        shared::with(&self.root, |memo| {
            memo.change_files
                .insert(change_id.to_string(), read.clone())
        });
        Ok(read)
    }

    fn read_event_files(
        &self,
        change_id: &str,
        seen: &BTreeSet<String>,
    ) -> Result<(Vec<(String, serde_json::Value)>, bool)> {
        ids::validate_id_component(change_id)?;
        let _phase = crate::perf::phase("enumerate");
        let dir = self.events_dir(change_id);
        let entries = match event_entries(&dir) {
            Ok(entries) => Some(entries),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                return Err(error).with_context(|| format!("cannot read {}", dir.display()))
            }
        };
        if entries.is_some() {
            crate::perf::ledger("change", "enumerations", 1);
        }
        let mut events = Vec::new();
        for entry in entries.into_iter().flatten() {
            crate::perf::ledger("change", "entries", 1);
            let entry = entry?;
            if !entry.file_type()?.is_file() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(event_id) = name.strip_suffix(".json") else {
                continue;
            };
            ids::validate_id_component(event_id)?;
            if seen.contains(event_id) {
                continue;
            }
            let value = event_file_value(&entry.path())?;
            events.push((event_id.to_string(), value));
        }
        Ok((events, dir.is_dir()))
    }

    /// Merge the batches' events into one change's file events, then check and
    /// order the result.
    fn finish_raw_events(
        &self,
        change_id: &str,
        mut events: Vec<(String, serde_json::Value)>,
        directory_present: bool,
        batches: &[ImportBatch],
        seen: &BTreeSet<String>,
    ) -> Result<Vec<(String, serde_json::Value)>> {
        let mut found = directory_present;
        for batch in batches {
            if batch.change_id == change_id {
                found = true;
                merge_raw(&mut events, batch.events.iter().cloned(), seen)?;
            }
        }
        if !found {
            bail!("unknown change {change_id:?}");
        }
        for (id, value) in &events {
            if value["change_id"].as_str() != Some(change_id) {
                bail!("event {id} belongs to another change");
            }
        }
        events.sort_by(|a, b| a.0.cmp(&b.0));
        if let Some((id, _)) = events
            .iter()
            .find(|(_, value)| value["event_type"] == "change-opened")
        {
            OPENING_IDS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert((self.root.clone(), change_id.to_string()), id.clone());
        }
        Ok(events)
    }

    /// Unseen raw JSON events from every change, globally ordered by event ID.
    /// This avoids decoding the typed Event enum so readers can forward unknown
    /// imported fields and event types.
    pub fn raw_events_all_unseen(
        &self,
        seen: &BTreeSet<String>,
    ) -> Result<Vec<(String, serde_json::Value)>> {
        let mut events = Vec::new();
        for change_id in self.list_change_ids()? {
            events.extend(self.raw_events_unseen(&change_id, seen)?);
        }
        // Repository-scoped events are part of this repository's history, and
        // an unscoped stream that omitted them would make them write-only.
        events.extend(self.raw_repository_events_unseen(seen)?);
        events.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(events)
    }

    /// Resolve one raw event by exact event ID across repository and/or change
    /// event files and import batches without replaying or reducing any change.
    pub fn find_raw_event_by_id(
        &self,
        event_id: &str,
        change_id: Option<&str>,
        repository_only: bool,
    ) -> Result<EventLookup> {
        ids::validate_id_component(event_id)?;
        if let Some(cid) = change_id {
            ids::validate_id_component(cid)?;
        }

        let mut matches: BTreeMap<EventScope, serde_json::Value> = BTreeMap::new();
        let mut errors: Vec<String> = Vec::new();

        let inspect_file = |path: PathBuf,
                            scope: EventScope,
                            matches: &mut BTreeMap<EventScope, serde_json::Value>,
                            errors: &mut Vec<String>| {
            let bytes = match fs::read(&path) {
                Ok(bytes) => bytes,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
                Err(error) => {
                    errors.push(format!(
                        "{}: cannot read {}: {error}",
                        scope.label(),
                        path.display()
                    ));
                    return;
                }
            };
            let value: serde_json::Value = match serde_json::from_slice(&bytes) {
                Ok(value) => value,
                Err(error) => {
                    errors.push(format!(
                        "{}: malformed event file {}: {error}",
                        scope.label(),
                        path.display()
                    ));
                    return;
                }
            };
            if let Err(reason) = validate_raw_event_record(&scope, event_id, &value) {
                errors.push(format!(
                    "{}: malformed event file {}: {reason}",
                    scope.label(),
                    path.display()
                ));
                return;
            }
            matches.insert(scope, value);
        };

        let inspect_batch = |scope: EventScope,
                             value: serde_json::Value,
                             matches: &mut BTreeMap<EventScope, serde_json::Value>,
                             errors: &mut Vec<String>| {
            if let Err(reason) = validate_raw_event_record(&scope, event_id, &value) {
                errors.push(format!(
                    "{}: malformed imported event {event_id}: {reason}",
                    scope.label()
                ));
                return;
            }
            if let Some(existing) = matches.get(&scope) {
                if existing != &value {
                    errors.push(format!(
                        "{}: event {event_id} has conflicting stored contents",
                        scope.label()
                    ));
                }
            } else {
                matches.insert(scope, value);
            }
        };

        let filename = format!("{event_id}.json");
        let searched = if repository_only {
            inspect_file(
                self.repository_events_dir().join(&filename),
                EventScope::Repository,
                &mut matches,
                &mut errors,
            );
            match self.import_batches() {
                Ok(batches) => {
                    for batch in batches {
                        for value in batch.repository_events {
                            if value.get("event_id").and_then(serde_json::Value::as_str)
                                == Some(event_id)
                            {
                                inspect_batch(
                                    EventScope::Repository,
                                    value,
                                    &mut matches,
                                    &mut errors,
                                );
                            }
                        }
                    }
                }
                Err(error) => errors.push(format!("imports: {error:#}")),
            }
            "repository events".to_string()
        } else if let Some(cid) = change_id {
            let scope = EventScope::Change(cid.to_string());
            inspect_file(
                self.events_dir(cid).join(&filename),
                scope.clone(),
                &mut matches,
                &mut errors,
            );
            match self.import_batches() {
                Ok(batches) => {
                    for batch in batches {
                        if batch.change_id != cid {
                            continue;
                        }
                        for value in batch.events {
                            if value.get("event_id").and_then(serde_json::Value::as_str)
                                == Some(event_id)
                            {
                                inspect_batch(scope.clone(), value, &mut matches, &mut errors);
                            }
                        }
                    }
                }
                Err(error) => errors.push(format!("imports: {error:#}")),
            }
            format!("change {cid}")
        } else {
            inspect_file(
                self.repository_events_dir().join(&filename),
                EventScope::Repository,
                &mut matches,
                &mut errors,
            );
            match self.change_dir_ids(&self.changes_dir()) {
                Ok(change_ids) => {
                    for cid in change_ids {
                        inspect_file(
                            self.events_dir(&cid).join(&filename),
                            EventScope::Change(cid),
                            &mut matches,
                            &mut errors,
                        );
                    }
                }
                Err(error) => errors.push(format!("changes: {error:#}")),
            }
            match self.import_batches() {
                Ok(batches) => {
                    for batch in batches {
                        for value in batch.repository_events {
                            if value.get("event_id").and_then(serde_json::Value::as_str)
                                == Some(event_id)
                            {
                                inspect_batch(
                                    EventScope::Repository,
                                    value,
                                    &mut matches,
                                    &mut errors,
                                );
                            }
                        }
                        for value in batch.events {
                            if value.get("event_id").and_then(serde_json::Value::as_str)
                                == Some(event_id)
                            {
                                inspect_batch(
                                    EventScope::Change(batch.change_id.clone()),
                                    value,
                                    &mut matches,
                                    &mut errors,
                                );
                            }
                        }
                    }
                }
                Err(error) => errors.push(format!("imports: {error:#}")),
            }
            "repository and change events".to_string()
        };

        if !errors.is_empty() {
            Ok(EventLookup::Unreadable { errors })
        } else if matches.len() > 1 {
            Ok(EventLookup::Ambiguous {
                matches: matches.into_keys().collect(),
            })
        } else if let Some((scope, event)) = matches.into_iter().next() {
            Ok(EventLookup::Found(RawEventRecord {
                scope,
                event_id: event_id.to_string(),
                event,
            }))
        } else {
            Ok(EventLookup::Missing { searched })
        }
    }

    /// Every repository event file, readable or not, as (id, bytes). Doctor
    /// walks this rather than the parsed listing: one unreadable file must not
    /// hide the state of every other, which is the whole point of the report.
    pub fn repository_event_files(&self) -> Result<Vec<(String, Vec<u8>)>> {
        let _phase = crate::perf::phase("enumerate");
        let dir = self.repository_events_dir();
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => Some(entries),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                return Err(error).with_context(|| format!("cannot read {}", dir.display()))
            }
        };
        if entries.is_some() {
            crate::perf::ledger("repository", "enumerations", 1);
        }
        let mut files = Vec::new();
        for entry in entries.into_iter().flatten() {
            crate::perf::ledger("repository", "entries", 1);
            let name = entry?.file_name().to_string_lossy().into_owned();
            let Some(event_id) = name.strip_suffix(".json") else {
                continue;
            };
            files.push((
                event_id.to_string(),
                read_ledger_file(&dir.join(&name))?.to_vec(),
            ));
        }
        for batch in self.import_batches()? {
            for value in batch.repository_events {
                let id = value["event_id"]
                    .as_str()
                    .context("imported repository event has no ID")?;
                if !files.iter().any(|(existing, _)| existing == id) {
                    files.push((id.to_string(), serde_json::to_vec(&value)?));
                }
            }
        }
        files.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(files)
    }

    /// Repository-scoped raw events not already seen, in ID order.
    pub fn raw_repository_events_unseen(
        &self,
        seen: &BTreeSet<String>,
    ) -> Result<Vec<(String, serde_json::Value)>> {
        let mut events = self.repository_event_files_unseen(seen)?;
        for batch in self.import_batches()? {
            merge_raw(&mut events, batch.repository_events, seen)?;
        }
        events.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(events)
    }

    /// `raw_repository_events_unseen` over import batches the caller already
    /// holds.
    pub fn raw_repository_events_in(
        &self,
        batches: &[ImportBatch],
    ) -> Result<Vec<(String, serde_json::Value)>> {
        let seen = BTreeSet::new();
        let mut events = self.repository_event_files_unseen(&seen)?;
        for batch in batches {
            merge_raw(&mut events, batch.repository_events.iter().cloned(), &seen)?;
        }
        events.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(events)
    }

    /// The IDs of the event files one change holds, named by file without
    /// reading any of them. A file `raw_events` would reject is listed too, so
    /// the answer is a superset of the IDs a read returns.
    pub fn event_file_ids(&self, change_id: &str) -> Result<BTreeSet<String>> {
        ids::validate_id_component(change_id)?;
        event_file_stems(&self.events_dir(change_id))
    }

    /// `event_file_ids` for the repository-scoped events.
    pub fn repository_event_file_ids(&self) -> Result<BTreeSet<String>> {
        event_file_stems(&self.repository_events_dir())
    }

    fn repository_event_files_unseen(
        &self,
        seen: &BTreeSet<String>,
    ) -> Result<Vec<(String, serde_json::Value)>> {
        if seen.is_empty() {
            return self.shared_or(
                "repository_files",
                |memo| &mut memo.repository_files,
                || self.read_repository_event_files(seen),
            );
        }
        self.read_repository_event_files(seen)
    }

    fn read_repository_event_files(
        &self,
        seen: &BTreeSet<String>,
    ) -> Result<Vec<(String, serde_json::Value)>> {
        let pending = {
            let _phase = crate::perf::phase("enumerate");
            let dir = self.repository_events_dir();
            let entries = match fs::read_dir(&dir) {
                Ok(entries) => Some(entries),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => {
                    return Err(error).with_context(|| format!("cannot read {}", dir.display()))
                }
            };
            crate::perf::count("repository_materializations", 1);
            if entries.is_some() {
                crate::perf::ledger("repository", "enumerations", 1);
            }
            let mut pending = Vec::new();
            for entry in entries.into_iter().flatten() {
                crate::perf::ledger("repository", "entries", 1);
                let name = entry?.file_name().to_string_lossy().into_owned();
                let Some(event_id) = name.strip_suffix(".json") else {
                    continue;
                };
                if seen.contains(event_id) {
                    continue;
                }
                pending.push((event_id.to_string(), dir.join(&name)));
            }
            pending
        };
        const FILES_PER_THREAD: usize = 64;
        let workers = std::thread::available_parallelism()
            .map_or(1, |count| count.get())
            .min(8)
            .min(pending.len() / FILES_PER_THREAD);
        if workers <= 1 || std::env::var_os(READ_COUNTS_VAR).is_some() {
            let mut events = Vec::with_capacity(pending.len());
            for (event_id, path) in pending {
                let value = event_file_value(&path)?;
                events.push((event_id, value));
            }
            return Ok(events);
        }
        let share = shared::enabled();
        let chunk_size = pending.len().div_ceil(workers);
        let mut chunks: Vec<Vec<(String, PathBuf)>> = Vec::with_capacity(workers);
        let mut iter = pending.into_iter();
        loop {
            let chunk: Vec<_> = iter.by_ref().take(chunk_size).collect();
            if chunk.is_empty() {
                break;
            }
            chunks.push(chunk);
        }
        type ChunkOut = Result<(
            Vec<(String, serde_json::Value)>,
            Vec<(PathBuf, Arc<Vec<u8>>)>,
            u64,
            u64,
        )>;
        let mut outputs: Vec<ChunkOut> = Vec::with_capacity(chunks.len());
        std::thread::scope(|scope| {
            let handles: Vec<_> = chunks
                .into_iter()
                .map(|chunk| {
                    scope.spawn(move || -> ChunkOut {
                        let mut decoded = Vec::with_capacity(chunk.len());
                        let mut cached = if share {
                            Vec::with_capacity(chunk.len())
                        } else {
                            Vec::new()
                        };
                        let mut total_bytes = 0u64;
                        let mut count = 0u64;
                        for (event_id, path) in chunk {
                            let bytes = {
                                let _phase = crate::perf::phase("read");
                                fs::read(&path)?
                            };
                            total_bytes += bytes.len() as u64;
                            count += 1;
                            let value: serde_json::Value = {
                                let _phase = crate::perf::phase("decode");
                                serde_json::from_slice(&bytes).with_context(|| {
                                    format!("malformed event file {}", path.display())
                                })?
                            };
                            if share {
                                cached.push((path, Arc::new(bytes)));
                            }
                            decoded.push((event_id, value));
                        }
                        Ok((decoded, cached, count, total_bytes))
                    })
                })
                .collect();
            for handle in handles {
                outputs.push(handle.join().expect("repository read worker panicked"));
            }
        });
        let mut events = Vec::new();
        let mut to_cache = Vec::new();
        let mut opened = 0u64;
        let mut total_bytes = 0u64;
        for part in outputs {
            let (decoded, cached, count, bytes) = part?;
            events.extend(decoded);
            to_cache.extend(cached);
            opened += count;
            total_bytes += bytes;
        }
        if opened > 0 {
            crate::perf::ledger("repository", "opens", opened);
            crate::perf::ledger("repository", "opened", opened);
            crate::perf::ledger("repository", "bytes", total_bytes);
            crate::perf::ledger("repository", "decoded", opened);
        }
        if !to_cache.is_empty() {
            shared::cache_files(to_cache);
        }
        Ok(events)
    }

    /// Read an event without creating the store. Import uses this during
    /// its validate-and-plan phase so conflicts and dry-runs write nothing.
    pub fn raw_event_at(root: &Path, change_id: &str, event_id: &str) -> Result<Option<Vec<u8>>> {
        ids::validate_id_component(change_id)?;
        ids::validate_id_component(event_id)?;
        let path = root
            .join("changes")
            .join(change_id)
            .join("events")
            .join(format!("{event_id}.json"));
        match fs::read(&path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                for batch in import_batches(root)? {
                    if batch.change_id == change_id {
                        if let Some(value) = batch
                            .events
                            .iter()
                            .find(|value| value["event_id"].as_str() == Some(event_id))
                        {
                            return Ok(Some(serde_json::to_vec(value)?));
                        }
                    }
                }
                Ok(None)
            }
            Err(e) => Err(e).with_context(|| format!("cannot read {}", path.display())),
        }
    }

    /// Return the local repository ID when the store already exists,
    /// without creating it for a dry-run.
    pub fn repository_id_at(root: &Path) -> Result<Option<String>> {
        let path = root.join("config.json");
        match fs::read(&path) {
            Ok(bytes) => {
                let cfg: StoreConfig = serde_json::from_slice(&bytes)
                    .with_context(|| format!("malformed {}", path.display()))?;
                ensure_readable_format(cfg.schema_version, &path)?;
                Ok(Some(cfg.repository_id))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("cannot read {}", path.display())),
        }
    }

    /// Whether a repository event can be written: absent, or present with
    /// byte-identical content. Checked for every event before the first is
    /// written, so a contradiction cannot leave a partial import behind.
    pub fn repository_event_conflicts(&self, event_id: &str, bytes: &[u8]) -> Result<bool> {
        ids::validate_id_component(event_id)?;
        let incoming: serde_json::Value = serde_json::from_slice(bytes)?;
        Ok(self
            .raw_repository_events_unseen(&BTreeSet::new())?
            .iter()
            .any(|(id, existing)| id == event_id && !same_repository_event(existing, &incoming)))
    }

    #[cfg(test)]
    pub fn publish_import(&self, batch: &ImportBatch) -> Result<()> {
        self.publish_import_with_budget_adoption(batch, false)
    }

    pub(crate) fn publish_import_with_budget_adoption(
        &self,
        batch: &ImportBatch,
        adopt_budgets: bool,
    ) -> Result<()> {
        self.refuse_read_only()?;
        let _ledger = self.lock_event_ids()?;
        #[cfg(debug_assertions)]
        crate::import_authorization::test_rendezvous("format")?;
        let _format = self.lock_format()?;
        let policy_path = self
            .operator_policy_path
            .clone()
            .unwrap_or_else(|| self.root.join("operator-policy.toml"));
        let _publication = crate::policy::lock_publication(&policy_path)?;
        let current = crate::policy::replica_at(&policy_path)?;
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
        if let Some(receipt) = &batch.authorization {
            if crate::import_authorization::policy_digest(&current)? != receipt.policy_sha256 {
                return Err(crate::import_authorization::Refusal(
                    "authorization configuration moved before publication: operator replica policy"
                        .into(),
                )
                .into());
            }
            crate::import_authorization::validate_receipt_events(receipt, &values)?;
        } else if !current.publishers.is_empty()
            || crate::replica::status(self)?.project_id.is_some()
        {
            return Err(crate::import_authorization::Refusal("authorization configuration moved before publication: publishing enrollment required".into()).into());
        }
        crate::import_authorization::validate_import_identities(self, &values)?;
        if let Some(newest) = values
            .iter()
            .map(|(_, event)| {
                event["event_id"]
                    .as_str()
                    .context("imported event has no ID")
            })
            .collect::<Result<Vec<_>>>()?
            .into_iter()
            .max()
        {
            self.advance_event_id(newest)?;
        }
        let dir = self.root.join("imports");
        create_private_dir_all(&dir).map_err(|error| crate::model::OperationFailure {
            published: false,
            message: format!("batch directory preparation failed: {error:#}"),
        })?;
        let path = dir.join(format!("{}.json", ids::new_identifier()));
        // Written out first, so running out of room for the batch is found
        // before the format rises.
        let staged = crate::replica::StagedRecord::write(&path, &serde_json::to_vec_pretty(batch)?)
            .context("import admission publication failed; nothing was published")?;
        type Needs = fn(&serde_json::Value) -> bool;
        let semantics: [(u32, Needs); 9] = [
            (9, has_budget_semantics),
            (10, has_base_pass_semantics),
            (11, has_concurrent_semantics),
            (12, has_work_semantics),
            (13, has_suspension_semantics),
            (14, has_review_round_semantics),
            (15, has_cross_repo_lands_with_semantics),
            (16, has_final_round_max_lines_semantics),
            (17, has_budget_mode_semantics),
        ];
        let format = semantics
            .into_iter()
            .filter(|(_, needs)| {
                batch
                    .events
                    .iter()
                    .chain(&batch.repository_events)
                    .any(needs)
            })
            .map(|(introduced_in, _)| introduced_in)
            .chain([7])
            .chain(adopt_budgets.then_some(9))
            .max()
            .unwrap_or(7);
        self.publish_at_format_locked(format, || staged.publish())
            .context(
                "import admission publication failed; inspect the published batch before retrying",
            )
    }

    /// Raise the store format to `introduced_in`, then run `publish`. The
    /// format rises first so that no older binary reads a record it cannot
    /// interpret, and returns to what it was when `publish` reports that it
    /// published nothing. A process killed between the two leaves the higher
    /// format with no record that needs it, which only keeps older binaries
    /// out; publishing again completes it.
    fn publish_at_format_locked(
        &self,
        introduced_in: u32,
        publish: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let config = self.root.join("config.json");
        // Held on disk from here, so putting it back needs no room.
        let earlier = match fs::read(&config) {
            Ok(bytes)
                if serde_json::from_slice::<StoreConfig>(&bytes)
                    .is_ok_and(|config| config.schema_version < introduced_in) =>
            {
                let earlier = crate::replica::StagedRecord::write(&config, &bytes)?;
                Some(earlier.with_present_permissions()?)
            }
            _ => None,
        };
        let raised = self.stamp_format_locked(introduced_in);
        let stamped = raised.is_ok();
        raised.and_then(|()| publish()).map_err(|error| {
            let published = stamped
                && error
                    .downcast_ref::<crate::model::OperationFailure>()
                    .is_none_or(|failure| failure.published);
            match earlier
                .filter(|_| !published)
                .map(|earlier| earlier.replace())
            {
                Some(Err(restore)) => {
                    error.context(format!("the store format stays raised: {restore:#}"))
                }
                _ => error,
            }
        })
    }

    /// Write a repository-scoped event verbatim, as import does for a change.
    /// Idempotent: a rewrite already recorded here is the same fact.
    #[cfg(test)]
    pub fn append_raw_repository_event(&self, event_id: &str, bytes: &[u8]) -> Result<bool> {
        self.refuse_read_only()?;
        let _ledger = self.lock_event_ids()?;
        ids::validate_id_component(event_id)?;
        let value = serde_json::from_slice::<serde_json::Value>(bytes).ok();
        self.stamp_format_for_value(value.as_ref())?;
        let dir = self.repository_events_dir();
        create_private_dir_all(&dir)?;
        let path = dir.join(format!("{event_id}.json"));
        if path.exists() {
            // Same ID, different bytes is a contradiction, not a duplicate:
            // accepting it would keep the local mapping while reporting the
            // bundle imported, and every later resolution would use history
            // the bundle disagrees with.
            let existing: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
            let incoming: serde_json::Value = serde_json::from_slice(bytes)?;
            if !same_repository_event(&existing, &incoming) {
                bail!(
                    "repository event {event_id} already exists here with different content; \
                     nothing was imported"
                );
            }
            return Ok(false);
        }
        self.advance_event_id(event_id)?;
        write_exclusive(&path, bytes)
            .with_context(|| format!("repository event {event_id} already exists during import"))?;
        Ok(true)
    }

    #[cfg(test)]
    pub fn append_raw_event(&self, change_id: &str, event_id: &str, bytes: &[u8]) -> Result<()> {
        self.refuse_read_only()?;
        let _ledger = self.lock_event_ids()?;
        ids::validate_id_component(change_id)?;
        ids::validate_id_component(event_id)?;
        // Import writes bytes rather than a typed payload, but the store it
        // writes into is the same one an older build may reopen. A bundle
        // carrying an integration event must stamp the format exactly as a
        // locally recorded one does.
        let value = serde_json::from_slice::<serde_json::Value>(bytes).ok();
        self.stamp_format_for_value(value.as_ref())?;
        let dir = self.events_dir(change_id);
        create_private_dir_all(&dir)?;
        let path = dir.join(format!("{event_id}.json"));
        self.advance_event_id(event_id)?;
        write_exclusive(&path, bytes).with_context(|| format!("cannot import event {event_id}"))
    }
}

/// The fields of a `history-rewritten` event that record what the recording
/// repository found when it compared the commits.
pub const SIGNATURE_ONLY_FIELD: &str = "signature_only";
pub const ROLE_ADDITIONS_FIELD: &str = "role_additions";
pub const JUDGEMENT_FIELDS: [&str; 2] = [SIGNATURE_ONLY_FIELD, ROLE_ADDITIONS_FIELD];

/// Whether two copies of one repository event are the same fact.
///
/// The judgements of [`JUDGEMENT_FIELDS`] are the receiver's own: an import
/// replaces the sender's with ones made against the objects it holds, so the
/// copy it holds and the copy a bundle carries are one event when they agree
/// on everything else.
fn same_repository_event(existing: &serde_json::Value, incoming: &serde_json::Value) -> bool {
    let bare = |value: &serde_json::Value| {
        let mut value = value.clone();
        if let Some(object) = value.as_object_mut() {
            for field in JUDGEMENT_FIELDS {
                object.remove(field);
            }
        }
        value
    };
    bare(existing) == bare(incoming)
}

#[cfg(test)]
fn authorization_has_external_verdict(
    authorization: &serde_json::Map<String, serde_json::Value>,
) -> bool {
    authorization
        .get("external_verdict")
        .is_some_and(|external| !external.is_null())
}

fn authorization_has_no_verdict(
    authorization: &serde_json::Map<String, serde_json::Value>,
) -> bool {
    authorization
        .get("verdict_event_id")
        .is_none_or(serde_json::Value::is_null)
}

/// Whether this build may read a store at all.
///
/// A store written by a newer arc may hold event types this build would skip
/// as unknown — and skipping a lifecycle event means reading a closed change
/// as open, then closing it a second way. Refusing is the only honest answer,
/// and it has to hold on every path that opens a store, not just the one that
/// creates it.
fn payload_uses_final_round_max_lines(payload: &Payload) -> bool {
    match payload {
        Payload::ChangeOpened {
            final_round_max_lines,
            milestone_final_round_max_lines,
            review_rounds_unlimited,
            ..
        } => {
            final_round_max_lines.is_some()
                || milestone_final_round_max_lines.is_some()
                || *review_rounds_unlimited
        }
        Payload::BriefRecorded { plan_source, .. } => plan_source
            .as_ref()
            .is_some_and(|plan| plan.final_round_max_lines.is_some()),
        Payload::ReviewRoundsSet { .. } => true,
        _ => false,
    }
}

fn has_budget_mode_semantics(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(map) => map.iter().any(|(key, value)| {
            (key == "verdict" && value == "advisory-overrun")
                || (matches!(key.as_str(), "budget_mode" | "effective_mode")
                    && matches!(value.as_str(), Some("advisory" | "hard")))
                || (key == "budget_acceptance_basis" && value == "advisory-overrun")
                || has_budget_mode_semantics(value)
        }),
        serde_json::Value::Array(values) => values.iter().any(has_budget_mode_semantics),
        _ => false,
    }
}

fn has_final_round_max_lines_semantics(value: &serde_json::Value) -> bool {
    if value.get("event_type").and_then(serde_json::Value::as_str) == Some("review-rounds-set") {
        return true;
    }
    match value {
        serde_json::Value::Object(map) => map.iter().any(|(key, value)| {
            (matches!(
                key.as_str(),
                "final_round_max_lines" | "milestone_final_round_max_lines"
            ) && !value.is_null())
                || (key == "review_rounds_unlimited" && value == &serde_json::Value::Bool(true))
                || has_final_round_max_lines_semantics(value)
        }),
        serde_json::Value::Array(values) => values.iter().any(has_final_round_max_lines_semantics),
        _ => false,
    }
}

fn payload_uses_cross_repo_lands_with(payload: &Payload) -> bool {
    matches!(
        payload,
        Payload::CrossRepoLandsWithDeclared { .. } | Payload::CrossRepoLandsWithWithdrawn { .. }
    )
}

fn has_cross_repo_lands_with_semantics(value: &serde_json::Value) -> bool {
    matches!(
        value.get("event_type").and_then(serde_json::Value::as_str),
        Some("cross-repo-lands-with-declared" | "cross-repo-lands-with-withdrawn")
    )
}

fn payload_uses_review_rounds(payload: &Payload) -> bool {
    let has_tag = |tags: &[crate::model::FindingTag]| !tags.is_empty();
    let has_basis = |basis: &crate::model::AuthorizationBasis| {
        basis.reviewed_with_findings.is_some() || basis.replayed_approval.is_some()
    };
    match payload {
        Payload::ChangeOpened {
            review_rounds,
            milestone_review_rounds,
            ..
        } => review_rounds.is_some() || milestone_review_rounds.is_some(),
        Payload::BriefRecorded { plan_source, .. } => plan_source
            .as_ref()
            .is_some_and(|plan| plan.review_rounds.is_some()),
        Payload::PatchsetAdded {
            replayed_identical_from,
            ..
        } => replayed_identical_from.is_some(),
        Payload::FindingAdded { tags, .. } | Payload::AuditFindingAdded { tags, .. } => {
            has_tag(tags)
        }
        Payload::VerdictRecorded {
            findings,
            dispositions,
            ..
        }
        | Payload::AuditVerdictRecorded {
            findings,
            dispositions,
            ..
        } => {
            findings.iter().any(|finding| has_tag(&finding.tags))
                || dispositions.iter().any(|disposition| {
                    disposition.status == crate::model::DispositionStatus::Deferred
                })
        }
        Payload::DispositionRecorded { status, .. }
        | Payload::AuditDispositionRecorded { status, .. }
        | Payload::PostIntegrationDispositionRecorded { status, .. } => {
            *status == crate::model::DispositionStatus::Deferred
        }
        Payload::ChangeIntegrated { authorization, .. } => {
            authorization.as_ref().is_some_and(has_basis)
        }
        Payload::ChangeProvisionallyIntegrated { authorization, .. } => has_basis(authorization),
        Payload::LandingCompleted { members, .. } => members
            .iter()
            .any(|member| has_basis(&member.authorization)),
        _ => false,
    }
}

fn has_review_round_semantics(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(map) => map.iter().any(|(key, value)| {
            (matches!(
                key.as_str(),
                "review_rounds"
                    | "milestone_review_rounds"
                    | "replayed_identical_from"
                    | "reviewed_with_findings"
                    | "replayed_approval"
                    | "deferral"
            ) && !value.is_null())
                || (key == "status" && value == "deferred")
                || (key == "missing" && value == "findings-deferred")
                || (key == "tags"
                    && value
                        .as_array()
                        .is_some_and(|tags| tags.iter().any(|tag| tag == "data-safety")))
                || has_review_round_semantics(value)
        }),
        serde_json::Value::Array(values) => values.iter().any(has_review_round_semantics),
        _ => false,
    }
}

fn has_work_semantics(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(map) => map.iter().any(|(key, value)| {
            (key == "work_copied"
                && value == true
                && map.get("work_identity").is_some_and(|v| !v.is_null()))
                || (key == "work_reference" && !value.is_null())
                || (key == "verdict" && value == "excused")
                || has_work_semantics(value)
        }),
        serde_json::Value::Array(values) => values.iter().any(has_work_semantics),
        _ => false,
    }
}

/// A suspension event, or a receipt whose recorded verdict rests on one.
fn has_suspension_semantics(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(map) => {
            matches!(
                map.get("event_type").and_then(|value| value.as_str()),
                Some("gate-budgets-suspended" | "gate-budgets-resumed")
            ) || map.iter().any(|(key, value)| {
                (key == "verdict" && value == "suspended") || has_suspension_semantics(value)
            })
        }
        serde_json::Value::Array(values) => values.iter().any(has_suspension_semantics),
        _ => false,
    }
}

fn has_concurrent_semantics(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(map) => {
            (map.get("event_type").and_then(|value| value.as_str())
                == Some("verification-run-started")
                && map.get("mode").and_then(|value| value.as_str()) == Some("declared"))
                || map.iter().any(|(key, value)| {
                    (matches!(key.as_str(), "concurrent_batch" | "concurrent_acceptance")
                        && !value.is_null())
                        || (key == "concurrent" && value == true)
                        || has_concurrent_semantics(value)
                })
        }
        serde_json::Value::Array(values) => values.iter().any(has_concurrent_semantics),
        _ => false,
    }
}

fn has_base_pass_semantics(value: &serde_json::Value) -> bool {
    matches!(
        value["event_type"].as_str(),
        Some("gate-baseline-recorded" | "verification-base-reused")
    )
}

fn has_budget_semantics(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(map) => {
            map.get("event_type").and_then(|v| v.as_str()) == Some("gate-budget-raised")
                || map.iter().any(|(key, value)| {
                    matches!(
                        key.as_str(),
                        "budget_at_run"
                            | "budget_rules"
                            | "budget_ms"
                            | "budget_accepted"
                            | "budget_raise_ids"
                    ) && !value.is_null()
                        || has_budget_semantics(value)
                })
        }
        serde_json::Value::Array(values) => values.iter().any(has_budget_semantics),
        _ => false,
    }
}

fn ensure_readable_format(schema_version: u32, path: &Path) -> Result<()> {
    ensure_readable_format_at(schema_version, crate::model::STORE_FORMAT)
        .with_context(|| format!("{} was written by a newer arc", path.display()))
}

/// Whether a build that understands store format `understood` may read a
/// store stamped `schema_version`.
fn ensure_readable_format_at(schema_version: u32, understood: u32) -> Result<()> {
    if schema_version > understood {
        bail!(
            "store format {schema_version}, this build understands {understood}; upgrade arc \
             rather than reading it with this build"
        );
    }
    Ok(())
}

fn create_private_dir(path: &Path) -> Result<()> {
    if path.is_dir() {
        return Ok(());
    }
    create_private_dir_all(path)
}

#[cfg(target_os = "linux")]
fn exchange_event_dirs(staging: &Path, live: &Path) -> Result<()> {
    let from = std::ffi::CString::new(staging.as_os_str().as_encoded_bytes())?;
    let to = std::ffi::CString::new(live.as_os_str().as_encoded_bytes())?;
    // SAFETY: both NUL-terminated paths remain valid throughout the syscall.
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_EXCHANGE,
        )
    };
    if result != 0 {
        return Err(std::io::Error::last_os_error())
            .context("atomic event directory exchange failed");
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn exchange_event_dirs(_: &Path, _: &Path) -> Result<()> {
    bail!("atomic event directory exchange requires Linux")
}

/// Local, non-authoritative derived read cache for closed `ChangeState` values
/// under `<ledger>/cache/closed-states/<change_id>.json`.
///
/// Every entry is validated against `CACHE_VERSION`, the read's repository
/// context (repository ID, clearance mode, privilege scope, admitted rewrites,
/// matching import batches, derived landing events, and review-ladder absence),
/// and the exact sorted event-directory listing (filenames, sizes, inodes, and
/// timestamps, with a racy-timestamp SHA-256 content fallback).
///
/// All reads and writes are strictly best-effort and atomic (temp file +
/// rename). Any missing, corrupt, symlinked, stale, or unwritable cache path
/// silently falls back to full event replay without error or diagnostics.
mod closed_cache {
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
        if ids::validate_id_component(change_id).is_err() || !read.closed_cache.dir_safe(read.store)
        {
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
        if ids::validate_id_component(change_id).is_err()
            || !path_chain_without_symlinks(&store.root)
        {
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
                    if !feed_scanned_file(
                        &mut hasher,
                        "operator-policy",
                        policy_path,
                        &scanned,
                        mode,
                    ) {
                        return None;
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    hasher.update([0u8]);
                }
                Err(_) => return None,
            }
        }

        let (re_present, re_files) =
            scan_json_dir_with_paths(&store.repository_events_dir(), "repo")?;
        hasher.update([u8::from(re_present)]);
        hasher.update((re_files.len() as u64).to_le_bytes());
        for (key, path, file) in &re_files {
            if !feed_scanned_file(&mut hasher, key, path, file, mode) {
                return None;
            }
        }

        let (imp_present, imp_files) =
            scan_json_dir_with_paths(&store.root.join("imports"), "imp")?;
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
        let actual_digest =
            compute_repo_inputs_digest(store, &cached.imported_change_ids, &mut mode)?;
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
                        if let Some(entry) =
                            build_summary_entry(read, change_id, &state, write_cutoff)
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
}

fn create_private_dir_all(path: &Path) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .with_context(|| format!("cannot create {}", path.display()))
}

#[cfg(test)]
thread_local! {
    /// Makes the directory sync that completes `write_exclusive` fail on this
    /// thread, after the file is already visible.
    static FAIL_DIRECTORY_SYNC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Make the directory sync that completes a publication fail on this thread,
/// after the published file is already visible.
#[cfg(test)]
pub(crate) fn fail_directory_sync(fail: bool) {
    FAIL_DIRECTORY_SYNC.set(fail);
}

#[cfg(test)]
impl Store {
    /// A writable store at `root` for repository `repo`, with no policy.
    pub(crate) fn for_tests(root: &Path) -> Store {
        Store {
            operator_policy_path: None,
            root: root.to_path_buf(),
            repository_id: "repo".into(),
            require_declared_actor: false,
            require_declared_actor_sources: Vec::new(),
            review_clearance: Default::default(),
            read_only: false,
        }
    }
}

/// Durably publishes a new file by fsyncing its contents, hard-linking it into
/// place, and fsyncing the containing directory.
fn write_exclusive(path: &Path, bytes: &[u8]) -> Result<()> {
    forget_shared_reads(Some(path));
    let file_name = path
        .file_name()
        .context("exclusive-write path has no file name")?
        .to_string_lossy();
    let temporary =
        path.with_file_name(format!(".{file_name}.{}.tmp", crate::ids::new_identifier()));

    let publish = (|| -> Result<()> {
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .with_context(|| format!("cannot create {}", temporary.display()))?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);

        // A same-directory hard link atomically publishes the fully written
        // inode while preserving create-new collision behavior. Temporary
        // names do not end in .json, so readers ignore a file left by a crash.
        fs::hard_link(&temporary, path).map_err(|error| {
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                anyhow::anyhow!("{} already exists", path.display())
            } else {
                anyhow::Error::new(error).context(format!("cannot create {}", path.display()))
            }
        })?;
        let dir = path
            .parent()
            .context("exclusive-write path has no parent directory")?;
        let directory =
            File::open(dir).with_context(|| format!("cannot fsync {}", dir.display()))?;
        #[cfg(test)]
        if FAIL_DIRECTORY_SYNC.get() {
            bail!("injected failure syncing {}", dir.display());
        }
        directory
            .sync_all()
            .with_context(|| format!("cannot fsync {}", dir.display()))?;
        Ok(())
    })();
    let _ = fs::remove_file(&temporary);
    if publish.is_ok() {
        crate::feed::ledger_written(path);
    }
    publish
}

#[cfg(test)]
mod tests {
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
        let published: serde_json::Value =
            serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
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
                    serde_json::from_slice(&fs::read(dir.path().join("config.json")).unwrap())
                        .unwrap();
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
                    serde_json::from_slice(&fs::read(dir.path().join("config.json")).unwrap())
                        .unwrap();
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
                    serde_json::from_slice(&fs::read(dir.path().join("config.json")).unwrap())
                        .unwrap();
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
        let still_open = serde_json::json!([{"finding_id": "f-1", "status": "still-open", "supersedes": ["d-1"]}]);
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
                    serde_json::from_slice(&fs::read(dir.path().join("config.json")).unwrap())
                        .unwrap();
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
                    serde_json::from_slice(&fs::read(dir.path().join("config.json")).unwrap())
                        .unwrap();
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
        assert!(
            serde_json::from_slice::<serde_json::Value>(&fs::read(&cache_file).unwrap()).is_ok()
        );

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
}

#[cfg(test)]
mod budget_format_tests {
    use super::*;

    /// Claim: batch adoption and imported batch fields fence readers and stale
    /// writers through format 10. Rejects a pre-batch binary accepting receipts
    /// or authorization whose safety depends on measured concurrency.
    #[test]
    fn concurrency_adoption_fences_pre_batch_readers_and_importers() {
        for imported in [false, true] {
            let root = tempfile::tempdir().unwrap();
            fs::write(
                root.path().join("config.json"),
                serde_json::to_vec(&StoreConfig {
                    schema_version: 10,
                    repository_id: "fixture".into(),
                    created_at: chrono::Utc::now(),
                })
                .unwrap(),
            )
            .unwrap();
            let store = Store::open_at(root.path()).unwrap().unwrap();
            let stale = Store::open_at(root.path()).unwrap().unwrap();
            if imported {
                store.stamp_format_for_value(Some(&serde_json::json!({"authorization": {"gates": {"a": {"concurrent": true}}}}))).unwrap();
            } else {
                store.adopt_concurrency().unwrap();
            }
            let _lock = stale.lock_format().unwrap();
            let config: StoreConfig =
                serde_json::from_slice(&fs::read(root.path().join("config.json")).unwrap())
                    .unwrap();
            assert_eq!(config.schema_version, 11);
            assert!(ensure_readable_format_at(config.schema_version, 10).is_err());
            assert!(ensure_readable_format_at(config.schema_version, 11).is_ok());
        }
    }

    /// Claim: base-pass adoption fences all pre-S6 readers, including a writer
    /// opened before adoption when it rechecks its format under the write lock.
    /// Rejects reusing format 9 with executables that do not understand base passes.
    #[test]
    fn base_pass_adoption_fences_budget_aware_and_stale_readers() {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join("config.json"),
            serde_json::to_vec(&StoreConfig {
                schema_version: 9,
                repository_id: "fixture".into(),
                created_at: chrono::Utc::now(),
            })
            .unwrap(),
        )
        .unwrap();
        let store = Store::open_at(root.path()).unwrap().unwrap();
        let stale = Store::open_at(root.path()).unwrap().unwrap();
        store.adopt_base_passes().unwrap();
        let _lock = stale.lock_format().unwrap();
        let config: StoreConfig =
            serde_json::from_slice(&fs::read(root.path().join("config.json")).unwrap()).unwrap();
        assert_eq!(config.schema_version, 10);
        assert!(ensure_readable_format_at(config.schema_version, 9).is_err());
        assert!(ensure_readable_format_at(config.schema_version, 10).is_ok());
    }

    /// Claim: adopting budgets fences every reader through format 8, while a
    /// budget-free ledger keeps its format. Rejects adoption that an executable
    /// ignoring budget keys can still open and authorize.
    #[test]
    fn budget_adoption_fences_older_readers_only_when_needed() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::discover(dir.path());
        assert!(store.is_err());
        for budgeted in [false, true] {
            let root = dir.path().join(if budgeted { "budgeted" } else { "plain" });
            fs::create_dir(&root).unwrap();
            fs::write(
                root.join("config.json"),
                serde_json::to_vec(&StoreConfig {
                    schema_version: 1,
                    repository_id: "fixture".into(),
                    created_at: chrono::Utc::now(),
                })
                .unwrap(),
            )
            .unwrap();
            let store = Store::open_at(&root).unwrap().unwrap();
            if budgeted {
                store.adopt_budgets().unwrap();
            }
            let config: StoreConfig =
                serde_json::from_slice(&fs::read(root.join("config.json")).unwrap()).unwrap();
            assert_eq!(config.schema_version, if budgeted { 9 } else { 1 });
            assert_eq!(
                ensure_readable_format_at(config.schema_version, 8).is_err(),
                budgeted
            );
        }
    }

    /// Claim: budget-mode (`advisory`/`hard`) and `advisory-overrun` receipts
    /// stamp store format 17 locally and on import, fencing format <= 16
    /// readers, while legacy-only receipts keep their prior format and closed-
    /// change caching round-trips the typed fields intact.
    #[test]
    fn budget_mode_adoption_fences_format_16_readers_and_preserves_closed_cache() {
        use crate::gate_budget::{
            BudgetAcceptanceBasis, BudgetJudgement, BudgetMode, BudgetVerdict,
        };

        // 1. Typed payload & imported JSON stamping for advisory-overrun, advisory, and hard.
        for case in [
            "typed-advisory-overrun",
            "typed-hard",
            "import-advisory-overrun",
            "import-budget-mode-advisory",
            "import-budget-mode-hard",
            "import-batch-advisory",
            "legacy-within-budget",
        ] {
            let root = tempfile::tempdir().unwrap();
            fs::write(
                root.path().join("config.json"),
                serde_json::to_vec(&StoreConfig {
                    schema_version: 16,
                    repository_id: "fixture".into(),
                    created_at: chrono::Utc::now(),
                })
                .unwrap(),
            )
            .unwrap();
            let store = Store::open_at(root.path()).unwrap().unwrap();
            let expect_17 = case != "legacy-within-budget";
            match case {
                "typed-advisory-overrun" => {
                    let event: Event = serde_json::from_value(serde_json::json!({
                        "schema_version": crate::model::SCHEMA_VERSION,
                        "event_id": "01J00000000000000000000001",
                        "repository_id": "fixture",
                        "change_id": "chg",
                        "actor": "tester",
                        "created_at": "2026-10-01T00:00:00Z",
                        "event_type": "verification-recorded",
                        "gate": "unit",
                        "revision": "a".repeat(40),
                        "tree": "b".repeat(40),
                        "tested_tree": "b".repeat(40),
                        "command": "true",
                        "result": "pass",
                        "exit_code": 0,
                        "attested": false,
                        "worktree_dirty": false,
                        "tree_moved": false,
                        "timed_out": false,
                        "hostname": "host",
                        "run_ms": 12000,
                        "budget_at_run": BudgetJudgement {
                            excuse: None,
                            suspension: None,
                            raise_allowance_ms: None,
                            raise_budget_max_ms: None,
                            budget_mode: Some(BudgetMode::Advisory),
                            budget_acceptance_basis: Some(
                                BudgetAcceptanceBasis::AdvisoryOverrun,
                            ),
                            verdict: BudgetVerdict::AdvisoryOverrun,
                            budget_ms: Some(10_000),
                            run_ms: Some(12_000),
                            excess_ms: Some(2_000),
                            sources: Vec::new(),
                        }
                    }))
                    .unwrap();
                    store.stamp_format_for(&event.payload).unwrap();
                }
                "typed-hard" => {
                    let event: Event = serde_json::from_value(serde_json::json!({
                        "schema_version": crate::model::SCHEMA_VERSION,
                        "event_id": "01J00000000000000000000001",
                        "repository_id": "fixture",
                        "change_id": "chg",
                        "actor": "tester",
                        "created_at": "2026-10-01T00:00:00Z",
                        "event_type": "verification-recorded",
                        "gate": "unit",
                        "revision": "a".repeat(40),
                        "tree": "b".repeat(40),
                        "tested_tree": "b".repeat(40),
                        "command": "true",
                        "result": "pass",
                        "exit_code": 0,
                        "attested": false,
                        "worktree_dirty": false,
                        "tree_moved": false,
                        "timed_out": false,
                        "hostname": "host",
                        "run_ms": 9000,
                        "budget_at_run": BudgetJudgement {
                            excuse: None,
                            suspension: None,
                            raise_allowance_ms: None,
                            raise_budget_max_ms: None,
                            budget_mode: Some(BudgetMode::Hard),
                            budget_acceptance_basis: Some(BudgetAcceptanceBasis::WithinBudget),
                            verdict: BudgetVerdict::WithinBudget,
                            budget_ms: Some(10_000),
                            run_ms: Some(9_000),
                            excess_ms: Some(0),
                            sources: Vec::new(),
                        }
                    }))
                    .unwrap();
                    store.stamp_format_for(&event.payload).unwrap();
                }
                "import-advisory-overrun" => {
                    store
                        .stamp_format_for_value(Some(&serde_json::json!({
                            "event_type": "verification-recorded",
                            "budget_at_run": { "verdict": "advisory-overrun" }
                        })))
                        .unwrap();
                }
                "import-budget-mode-advisory" => {
                    store
                        .stamp_format_for_value(Some(&serde_json::json!({
                            "event_type": "change-integrated",
                            "authorization": { "gates": { "unit": { "budget_mode": "advisory" } } }
                        })))
                        .unwrap();
                }
                "import-budget-mode-hard" => {
                    store
                        .stamp_format_for_value(Some(&serde_json::json!({
                            "event_type": "change-integrated",
                            "authorization": { "gates": { "unit": { "budget_mode": "hard" } } }
                        })))
                        .unwrap();
                }
                "import-batch-advisory" => {
                    let batch = ImportBatch {
                        schema: "arc-import-batch/1".into(),
                        change_id: "chg-1".into(),
                        events: vec![serde_json::json!({
                            "schema_version": crate::model::SCHEMA_VERSION,
                            "event_id": "01J00000000000000000000001",
                            "repository_id": "foreign",
                            "change_id": "chg-1",
                            "actor": "tester",
                            "created_at": "2026-10-01T00:00:00Z",
                            "event_type": "verification-recorded",
                            "budget_at_run": {
                                "verdict": "advisory-overrun",
                                "budget_mode": "advisory",
                                "budget_acceptance_basis": "advisory-overrun"
                            }
                        })],
                        repository_events: Vec::new(),
                        authorization: None,
                    };
                    store.publish_import(&batch).unwrap();
                }
                "legacy-within-budget" => {
                    store
                        .stamp_format_for_value(Some(&serde_json::json!({
                            "event_type": "verification-recorded",
                            "budget_at_run": { "verdict": "within-budget", "budget_ms": 10000 }
                        })))
                        .unwrap();
                }
                _ => unreachable!(),
            }
            let config: StoreConfig =
                serde_json::from_slice(&fs::read(root.path().join("config.json")).unwrap())
                    .unwrap();
            assert_eq!(
                config.schema_version,
                if expect_17 { 17 } else { 16 },
                "{case}"
            );
            assert_eq!(
                ensure_readable_format_at(config.schema_version, 16).is_err(),
                expect_17,
                "{case}"
            );
            assert!(ensure_readable_format_at(config.schema_version, 17).is_ok());
        }

        // 2. Closed-change cache round-trips BudgetJudgement with AdvisoryOverrun + mode + basis.
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("config.json"),
            serde_json::to_vec(&StoreConfig {
                schema_version: 1,
                repository_id: "cache-repo".into(),
                created_at: chrono::Utc::now(),
            })
            .unwrap(),
        )
        .unwrap();
        let store = Store::open_at(dir.path()).unwrap().unwrap();
        let change_id = "closed-advisory-1";
        let events_dir = dir.path().join("changes").join(change_id).join("events");
        fs::create_dir_all(&events_dir).unwrap();
        let mut seq = 1u32;
        let mut write_ev = |payload: serde_json::Value| {
            let id = format!("01J0000000000000000000{:04}", seq);
            seq += 1;
            let mut obj = serde_json::json!({
                "schema_version": crate::model::SCHEMA_VERSION,
                "event_id": id,
                "repository_id": "cache-repo",
                "change_id": change_id,
                "actor": "tester",
                "created_at": "2026-10-01T00:00:00Z",
            });
            obj.as_object_mut()
                .unwrap()
                .extend(payload.as_object().unwrap().clone());
            fs::write(
                events_dir.join(format!("{id}.json")),
                serde_json::to_vec(&obj).unwrap(),
            )
            .unwrap();
        };
        write_ev(serde_json::json!({
            "event_type": "change-opened",
            "slug": "closed-advisory",
            "title": "Closed Advisory",
            "profile": "local",
            "target_branch": "master",
            "branch": "arc/closed-advisory",
            "base": "a".repeat(40),
            "blocked_by": [],
            "tags": []
        }));
        write_ev(serde_json::json!({
            "event_type": "verification-recorded",
            "gate": "unit",
            "revision": "a".repeat(40),
            "tree": "b".repeat(40),
            "tested_tree": "b".repeat(40),
            "command": "true",
            "result": "pass",
            "exit_code": 0,
            "attested": false,
            "worktree_dirty": false,
            "tree_moved": false,
            "timed_out": false,
            "hostname": "host",
            "run_ms": 12000,
            "budget_at_run": {
                "verdict": "advisory-overrun",
                "budget_mode": "advisory",
                "budget_acceptance_basis": "advisory-overrun",
                "budget_ms": 10000,
                "run_ms": 12000,
                "excess_ms": 2000,
                "sources": []
            }
        }));
        write_ev(serde_json::json!({
            "event_type": "change-closed",
            "outcome": "abandoned"
        }));
        let cold = store.state(change_id).unwrap();
        let warm = store.state(change_id).unwrap();
        let cold_b = cold.verifications[0]
            .timing
            .budget_at_run
            .as_deref()
            .unwrap();
        let warm_b = warm.verifications[0]
            .timing
            .budget_at_run
            .as_deref()
            .unwrap();
        assert_eq!(cold_b, warm_b);
        assert_eq!(warm_b.verdict, BudgetVerdict::AdvisoryOverrun);
        assert_eq!(warm_b.budget_mode, Some(BudgetMode::Advisory));
        assert_eq!(
            warm_b.budget_acceptance_basis,
            Some(BudgetAcceptanceBasis::AdvisoryOverrun)
        );
    }

    #[test]
    fn closed_cache_round_trips_gate_budget_authorizations_and_normalized_mode() {
        use crate::gate_budget::{BudgetAcceptanceBasis, BudgetMode, BudgetSurface};
        let dir = tempfile::tempdir().unwrap();
        let store = Store::for_tests(dir.path());
        let change_id = "chg-cache-auth";
        let repo_id = store.repository_id.clone();
        let dir_ev = store.root.join("changes").join(change_id).join("events");
        std::fs::create_dir_all(&dir_ev).unwrap();
        let mut seq = 1_u32;
        let mut write_ev = |payload: serde_json::Value| {
            let id = format!("01ARZ3NDEKTSV4RRFFQ69G5F{seq:02}");
            seq += 1;
            let mut obj = serde_json::json!({
                "schema_version": 17,
                "event_id": id,
                "repository_id": repo_id,
                "change_id": change_id,
                "actor": "tester",
                "created_at": format!("2026-12-13T00:00:{seq:02}Z"),
            });
            for (k, v) in payload.as_object().unwrap() {
                obj.as_object_mut().unwrap().insert(k.clone(), v.clone());
            }
            std::fs::write(
                dir_ev.join(format!("{id}.json")),
                serde_json::to_vec(&obj).unwrap(),
            )
            .unwrap();
        };
        write_ev(serde_json::json!({
            "event_type": "change-opened",
            "slug": "cache-auth",
            "title": "cache auth",
            "profile": "local",
            "branch": "arc/cache-auth",
            "target_branch": "master",
            "base": "a".repeat(40),
            "blocked_by": [],
            "tags": []
        }));
        write_ev(serde_json::json!({
            "event_type": "change-integrated",
            "integrated_commit": "a".repeat(40),
            "source_patchset_id": "ps-1",
            "source_head": "a".repeat(40),
            "target_branch": "master",
            "target_before": "a".repeat(40),
            "authorization": {
                "verdict_event_id": "v1",
                "gate_evidence": { "unit": "ev1" },
                "gate_budget_authorizations": {
                    "unit": {
                        "budget_mode": "advisory",
                        "effective_mode": "advisory",
                        "surface": "integration",
                        "budget_mode_sources": [{ "mode": "advisory", "source": "target" }],
                        "budget_acceptance_basis": "advisory-overrun",
                        "effective_budget_ms": 10000,
                        "run_ms": 12000,
                        "excess_ms": 2000,
                        "busy_host_explained": false
                    }
                },
                "prerequisites": [],
                "blocking_findings": [],
                "holds": [],
                "gates": {
                    "unit": {
                        "budget_ms": 10000,
                        "budget_mode": "advisory",
                        "budget_mode_sources": [{ "mode": "advisory", "source": "target" }],
                        "command": "true",
                        "declared_by": ["target"]
                    }
                },
                "policy": {
                    "forbid_self_approval": false,
                    "require_declared_actor": false,
                    "provenance_git_identity": "tester"
                }
            }
        }));
        let cold = store.state(change_id).unwrap();
        let warm = store.state(change_id).unwrap();
        let cold_auth = cold
            .closure
            .as_ref()
            .unwrap()
            .authorization
            .as_ref()
            .unwrap();
        let warm_auth = warm
            .closure
            .as_ref()
            .unwrap()
            .authorization
            .as_ref()
            .unwrap();
        assert_eq!(cold_auth, warm_auth);
        let unit = &warm_auth.gate_budget_authorizations["unit"];
        assert_eq!(unit.budget_mode, BudgetMode::Advisory);
        assert_eq!(unit.effective_mode, BudgetMode::Advisory);
        assert_eq!(unit.surface, BudgetSurface::Integration);
        assert_eq!(
            unit.budget_acceptance_basis,
            BudgetAcceptanceBasis::AdvisoryOverrun
        );
        assert_eq!(unit.effective_budget_ms, Some(10_000));
        assert_eq!(unit.run_ms, Some(12_000));
        assert_eq!(unit.excess_ms, Some(2_000));
        assert_eq!(
            warm_auth.gates["unit"].budget_mode,
            Some(BudgetMode::Advisory)
        );
    }

    #[test]
    fn stamp_format_for_base_pass_payloads_requires_format_ten() {
        let zero = "0".repeat(40);
        let dummy_digest = format!("sha256:{}", "a".repeat(64));
        let baseline = crate::base_pass::Baseline {
            project_id: "repo".into(),
            repository_id: "repo".into(),
            target: "master".into(),
            revision: zero.clone(),
            tree: zero.clone(),
            profile: "local".into(),
            completion: crate::base_pass::Completion {
                event_id: "01J00000000000000000000003".into(),
                repository_id: "repo".into(),
                digest: dummy_digest.clone(),
                event_type: "change-integrated".into(),
                target: "master".into(),
                revision: zero.clone(),
                gate_evidence: BTreeMap::new(),
            },
            gates: BTreeMap::new(),
        };
        let reuse = crate::base_pass::Reuse {
            baseline_event_id: "01J00000000000000000000004".into(),
            baseline_digest: dummy_digest,
            gate: "unit".into(),
            revision: zero.clone(),
            tree: zero.clone(),
            against_target: None,
            changed_paths: Vec::new(),
            algorithm: "arc-base-paths/1".into(),
            target_revision: zero.clone(),
        };
        let payloads = [
            (
                "gate-baseline-recorded",
                Payload::GateBaselineRecorded {
                    baseline: Box::new(baseline),
                },
            ),
            (
                "verification-base-reused",
                Payload::VerificationBaseReused {
                    run_id: "01J00000000000000000000005".into(),
                    gate: "unit".into(),
                    revision: zero.clone(),
                    tree: zero,
                    witness: Box::new(reuse),
                },
            ),
        ];
        for (label, payload) in payloads {
            let root = tempfile::tempdir().unwrap();
            fs::write(
                root.path().join("config.json"),
                serde_json::to_vec(&StoreConfig {
                    schema_version: 9,
                    repository_id: "repo".into(),
                    created_at: chrono::Utc::now(),
                })
                .unwrap(),
            )
            .unwrap();
            let store = Store::open_at(root.path()).unwrap().unwrap();
            store.stamp_format_for(&payload).unwrap();
            let config: StoreConfig =
                serde_json::from_slice(&fs::read(root.path().join("config.json")).unwrap())
                    .unwrap();
            assert_eq!(config.schema_version, 10, "{label}");
            assert!(
                ensure_readable_format_at(config.schema_version, 9).is_err(),
                "{label} must fence format-9 readers"
            );
        }
    }

    #[test]
    fn warm_repo_inputs_reads_verification_base_reused_without_unreadable_warning() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        let run_git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .current_dir(repo)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap().trim().to_string()
        };
        run_git(&["init", "-b", "master"]);
        run_git(&["config", "user.name", "Tester"]);
        run_git(&["config", "user.email", "tester@example.com"]);
        fs::create_dir_all(repo.join(".arc")).unwrap();
        fs::write(
            repo.join(".arc/gates.toml"),
            "[selection]\nbase_passes = true\ninert = ['**/*.md']\n[gates.unit]\ncommand = 'true'\npaths = ['src/']\nevents = ['integration']\n",
        )
        .unwrap();
        run_git(&["add", ".arc/gates.toml"]);
        run_git(&["commit", "-m", "init gates"]);
        let base_commit = run_git(&["rev-parse", "HEAD"]);
        let base_tree = run_git(&["rev-parse", "HEAD^{tree}"]);

        fs::write(repo.join("notes.md"), "doc only\n").unwrap();
        run_git(&["add", "notes.md"]);
        run_git(&["commit", "-m", "docs change"]);
        let head_commit = run_git(&["rev-parse", "HEAD"]);
        let head_tree = run_git(&["rev-parse", "HEAD^{tree}"]);

        let gates = crate::gates::load_at(repo, &base_commit).unwrap();
        let gate = &gates.gates["unit"];
        let declaration = crate::gates::declaration_value(gate);
        let identity = crate::gates::declaration_identity(gate);

        let now = chrono::Utc::now();
        let make_id = |seq: u64| {
            ulid::Ulid::from_parts(1_700_000_000_000 + seq * 1000, seq as u128).to_string()
        };
        let run_id = make_id(1);
        let exec_id = make_id(2);
        let completion_id = make_id(3);
        let baseline_id = make_id(4);
        let opened_id = make_id(5);
        let change_run_id = make_id(6);
        let reuse_id = make_id(7);

        let baseline = crate::base_pass::Baseline {
            project_id: "repo".into(),
            repository_id: "repo".into(),
            target: "master".into(),
            revision: base_commit.clone(),
            tree: base_tree.clone(),
            profile: "local".into(),
            completion: crate::base_pass::Completion {
                event_id: completion_id,
                repository_id: "repo".into(),
                digest: format!("sha256:{}", "a".repeat(64)),
                event_type: "change-integrated".into(),
                target: "master".into(),
                revision: base_commit.clone(),
                gate_evidence: BTreeMap::from([("unit".into(), exec_id.clone())]),
            },
            gates: BTreeMap::from([(
                "unit".into(),
                crate::base_pass::Entry {
                    declaration,
                    identity: identity.clone(),
                    authorized_identity: identity.clone(),
                    budget_ms: None,
                    execution: crate::base_pass::Execution {
                        event_id: exec_id,
                        digest: format!("sha256:{}", "b".repeat(64)),
                        repository_id: "repo".into(),
                        change_id: "prior-chg".into(),
                        created_at: now,
                        gate: Some("unit".into()),
                        run_id: Some(run_id.clone()),
                        revision: base_commit.clone(),
                        tree: Some(base_tree.clone()),
                        tested_tree: Some(base_tree),
                        declaration: Some(identity),
                        command: "true".into(),
                        timeout_seconds: None,
                        result: crate::model::VerifyResult::Pass,
                        exit_code: Some(0),
                        attested: false,
                        worktree_dirty: Some(false),
                        tree_moved: false,
                        timed_out: false,
                        environment: None,
                        hostname: "host".into(),
                        timing: crate::verification_timing::VerificationTiming {
                            run_ms: Some(10),
                            ..Default::default()
                        },
                    },
                    run: crate::base_pass::Run {
                        event_id: run_id.clone(),
                        digest: format!("sha256:{}", "c".repeat(64)),
                        repository_id: "repo".into(),
                        change_id: "prior-chg".into(),
                        revision: base_commit.clone(),
                        profile: Some("local".into()),
                        event: crate::model::GateEvent::Integration,
                        gate: crate::model::VerificationRunGate {
                            name: "unit".into(),
                            command: "true".into(),
                            timeout_seconds: None,
                        },
                    },
                },
            )]),
        };
        let witness = crate::base_pass::Reuse {
            baseline_event_id: baseline_id.clone(),
            baseline_digest: crate::base_pass::digest(&baseline),
            gate: "unit".into(),
            revision: head_commit.clone(),
            tree: head_tree.clone(),
            against_target: None,
            changed_paths: vec!["notes.md".into()],
            algorithm: "arc-base-paths/1".into(),
            target_revision: base_commit.clone(),
        };

        let store_root = repo.join(".git").join("arc");
        let change_id = "base-reuse-a1b2c3";
        let repo_events_dir = store_root.join("repository").join("events");
        let change_events_dir = store_root.join("changes").join(change_id).join("events");
        fs::create_dir_all(&repo_events_dir).unwrap();
        fs::create_dir_all(&change_events_dir).unwrap();
        fs::write(
            store_root.join("config.json"),
            serde_json::to_vec(&StoreConfig {
                schema_version: 10,
                repository_id: "repo".into(),
                created_at: now,
            })
            .unwrap(),
        )
        .unwrap();

        let make_event = |event_id: String, scope: &str, payload: Payload| Event {
            schema_version: crate::model::SCHEMA_VERSION,
            event_id,
            repository_id: "repo".into(),
            change_id: scope.into(),
            actor: "tester".into(),
            actor_source: Some(ActorSource::Flag),
            operator: None,
            on_behalf_of: None,
            model: None,
            model_provenance: Default::default(),
            harness: None,
            session: None,
            session_link: None,
            session_resolution: None,
            session_resolution_reason: None,
            invocation_id: None,
            invocation_elapsed_ms: None,
            invocation_gated_ms: None,
            created_at: now,
            payload,
        };

        let baseline_event = make_event(
            baseline_id.clone(),
            Store::REPOSITORY_SCOPE,
            Payload::GateBaselineRecorded {
                baseline: Box::new(baseline),
            },
        );
        fs::write(
            repo_events_dir.join(format!("{baseline_id}.json")),
            serde_json::to_vec(&baseline_event).unwrap(),
        )
        .unwrap();

        let opened_payload: Payload = serde_json::from_value(serde_json::json!({
            "event_type": "change-opened",
            "slug": "base-reuse",
            "title": "Base reuse",
            "profile": "local",
            "target_branch": "master",
            "branch": "arc/base-reuse",
            "base": base_commit,
            "blocked_by": [],
            "tags": []
        }))
        .unwrap();
        let opened_event = make_event(opened_id.clone(), change_id, opened_payload);
        fs::write(
            change_events_dir.join(format!("{opened_id}.json")),
            serde_json::to_vec(&opened_event).unwrap(),
        )
        .unwrap();

        let run_started_event = make_event(
            change_run_id.clone(),
            change_id,
            Payload::VerificationRunStarted {
                profile: Some("local".into()),
                event: crate::model::GateEvent::Integration,
                revision: head_commit.clone(),
                mode: crate::model::VerificationRunMode::Declared,
                skip_green: false,
                gates: vec![crate::model::VerificationRunGate {
                    name: "unit".into(),
                    command: "true".into(),
                    timeout_seconds: None,
                }],
            },
        );
        fs::write(
            change_events_dir.join(format!("{change_run_id}.json")),
            serde_json::to_vec(&run_started_event).unwrap(),
        )
        .unwrap();

        let reuse_event = make_event(
            reuse_id.clone(),
            change_id,
            Payload::VerificationBaseReused {
                run_id: change_run_id,
                gate: "unit".into(),
                revision: head_commit,
                tree: head_tree,
                witness: Box::new(witness),
            },
        );
        fs::write(
            change_events_dir.join(format!("{reuse_id}.json")),
            serde_json::to_vec(&reuse_event).unwrap(),
        )
        .unwrap();

        let store = Store::open_at(&store_root).unwrap().unwrap();
        let (cold, cold_skipped) = store.read_orientation_states().unwrap();
        assert!(cold_skipped.is_empty(), "cold skipped: {cold_skipped:?}");
        assert_eq!(cold[change_id].verifications.len(), 1);
        let repo_inputs_path = store_root.join("cache").join("repo-inputs-v1.json");
        assert!(repo_inputs_path.is_file());
        let repo_inputs: serde_json::Value =
            serde_json::from_slice(&fs::read(&repo_inputs_path).unwrap()).unwrap();
        assert_eq!(repo_inputs["has_gate_baselines"], serde_json::json!(true));

        let (warm, warm_skipped) = store.read_orientation_states().unwrap();
        assert!(warm_skipped.is_empty(), "warm skipped: {warm_skipped:?}");
        assert_eq!(warm[change_id].verifications.len(), 1);
    }
}
