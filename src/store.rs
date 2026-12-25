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

mod append;
mod discovery;
mod event_ids;
mod events;
mod format;
mod intents;
mod shared_reads;
mod states;
pub use format::*;
pub use shared_reads::*;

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
mod shared;

impl Store {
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
mod closed_cache;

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
mod tests;

#[cfg(test)]
mod budget_format_tests;
