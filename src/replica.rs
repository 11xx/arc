//! Explicit identity and integration authority for file-paired Arc stores.
//!
//! Replica events describe a logical project and its members. The store's
//! repository ID remains the identity of the event-recording store, while
//! checkout paths and journal locations remain local facts.

use crate::commands::Ctx;
use crate::ids;
use crate::model::{Event, Payload};
use crate::store::Store;
use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

const EVENT_SCHEMA: &str = "arc-replica-event/3";
const BUNDLE_SCHEMA: &str = "arc-replica-bundle/3";
const IMPORT_SCHEMA: &str = "arc-replica-import/3";
pub const INTEGRATION_AUTHORITY_EXIT_CODE: i32 = 17;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
pub struct ReplicaIdentity {
    pub name: String,
    pub repository_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ReplicaEvent {
    pub schema: String,
    pub event_id: String,
    pub project_id: String,
    pub repository_id: String,
    pub actor: ReplicaIdentity,
    pub recorded_by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// What the harness's own store said about `session` when the event was
    /// written, whether detection supplied the session or the caller declared
    /// it. Absent when the event names no harness and session, and on events
    /// written without store verdicts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_resolution: Option<crate::model::SessionResolution>,
    /// Why the store did not corroborate `session`, as one bounded line.
    /// Present beside an `uncorroborated` or `unresolved` verdict.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_resolution_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(flatten)]
    pub model_provenance: crate::model::ModelProvenance,
    pub created_at: DateTime<Utc>,
    pub payload: ReplicaPayload,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "event_type", rename_all = "kebab-case", deny_unknown_fields)]
pub enum ReplicaPayload {
    Initialized,
    Paired {
        peer: ReplicaIdentity,
    },
    AuthorityOffered {
        offer_id: String,
        to: ReplicaIdentity,
        parent_event_id: String,
    },
    AuthorityAcquired {
        offer_id: String,
    },
    AuthorityReclaimed {
        offer_id: String,
        reason: String,
    },
    AuthorityReclaimRequested {
        offer_id: String,
        reason: String,
    },
    AuthorityReturnConfirmed {
        offer_id: String,
        request_id: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplicaBundle {
    pub schema: String,
    pub project_id: String,
    pub source_replica_id: String,
    pub events: Vec<ReplicaEvent>,
    pub events_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportBatch {
    schema: String,
    source_replica_id: String,
    bundle_sha256: String,
    imported_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    authorization: Option<crate::import_authorization::ImportAuthorization>,
    events: Vec<ReplicaEvent>,
}

#[derive(Debug, Serialize)]
pub struct ReplicaId {
    pub schema: &'static str,
    pub repository_id: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReplicaStatus {
    pub schema: &'static str,
    pub repository_id: String,
    pub project_id: Option<String>,
    pub local: Option<ReplicaIdentity>,
    pub peers: Vec<ReplicaIdentity>,
    pub authority: Option<AuthorityStatus>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AuthorityStatus {
    pub holder: Option<ReplicaIdentity>,
    pub offer_in_flight: Option<AuthorityOffer>,
    pub reclaim_request: Option<AuthorityReclaim>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AuthorityOffer {
    pub offer_id: String,
    pub from: ReplicaIdentity,
    pub to: ReplicaIdentity,
}

#[derive(Debug, Clone, Serialize)]
pub struct AuthorityReclaim {
    pub offer_id: String,
    pub from: ReplicaIdentity,
    pub reason: String,
}

#[derive(Debug, Clone)]
pub struct ClaimContest {
    pub local_replica: String,
    pub local_actor: String,
    pub incoming_replica: String,
    pub incoming_actor: String,
}

impl ClaimContest {
    pub fn render(&self, change_id: &str) -> String {
        format!(
            "claim contest on change {change_id}: replica {} holds a live local claim by {}; \
             incoming replica {} holds a live claim by {}",
            self.local_replica, self.local_actor, self.incoming_replica, self.incoming_actor
        )
    }
}

#[derive(Debug, Clone)]
struct ReplicaSnapshot {
    project_id: String,
    local: ReplicaIdentity,
    members: BTreeMap<String, ReplicaIdentity>,
    authority: AuthorityStatus,
    authority_event_id: String,
}

/// The lock that serializes authority checks and transitions in one store.
/// Every replica write takes it, so while a process holds it the store's
/// replica state moves only by that process's own writes.
pub struct ReplicaLock {
    file: File,
    root: PathBuf,
}

impl Drop for ReplicaLock {
    fn drop(&mut self) {
        held::release(&self.root);
        let _ = self.file.unlock();
    }
}

/// The replica events of each store whose replica-state lock this process
/// holds, read at most once under the lock. A ledger write the process makes
/// beneath that store forgets them, and releasing the lock drops them.
mod held {
    use super::ReplicaEvent;
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use std::sync::{Mutex, PoisonError};

    /// A held store maps to its events once they are read.
    static HELD: Mutex<BTreeMap<PathBuf, Option<Vec<ReplicaEvent>>>> = Mutex::new(BTreeMap::new());

    fn with<T>(use_held: impl FnOnce(&mut BTreeMap<PathBuf, Option<Vec<ReplicaEvent>>>) -> T) -> T {
        use_held(&mut HELD.lock().unwrap_or_else(PoisonError::into_inner))
    }

    pub(super) fn acquire(root: &Path) {
        with(|held| held.insert(root.to_path_buf(), None));
    }

    pub(super) fn release(root: &Path) {
        with(|held| held.remove(root));
    }

    pub(super) fn forget(write_path: Option<&Path>) {
        with(|held| {
            for (root, events) in held {
                if write_path.is_none_or(|path| path.starts_with(root)) {
                    *events = None;
                }
            }
        });
    }

    /// The events `read` gives, held while the lock is: `None` when this
    /// process does not hold the store's lock.
    pub(super) fn events(
        root: &Path,
        read: impl FnOnce() -> anyhow::Result<Vec<ReplicaEvent>>,
    ) -> Option<anyhow::Result<Vec<ReplicaEvent>>> {
        let known = with(|held| held.get(root).cloned())?;
        crate::perf::cache("replica_events", known.is_some());
        if let Some(events) = known {
            return Some(Ok(events));
        }
        let events = match read() {
            Ok(events) => events,
            Err(error) => return Some(Err(error)),
        };
        with(|held| {
            if let Some(slot) = held.get_mut(root) {
                *slot = Some(events.clone());
            }
        });
        Some(Ok(events))
    }
}

/// Forget held replica reads affected by a write, or all of them for a refresh.
pub(crate) fn forget_held_events(write_path: Option<&Path>) {
    held::forget(write_path);
}

/// Serialize every operation whose result depends on local replica state.
///
/// An integration holds this lock across its whole target-lock wait and
/// merge, so a waiter gets the target lock's budget: a shorter one gives up on
/// a sibling integration that is still inside its own.
pub fn lock(store: &Store) -> Result<ReplicaLock> {
    let lock_dir = store.root.join("locks");
    create_private_dir_all(&lock_dir)?;
    let path = lock_dir.join("replica-state.lock");
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .with_context(|| format!("cannot open replica-state lock {}", path.display()))?;
    crate::store::wait_for_lock(
        &file,
        &path,
        "replica-state",
        crate::store::TARGET_LOCK_TIMEOUT,
        crate::store::LockMode::Exclusive,
    )?;
    held::acquire(&store.root);
    Ok(ReplicaLock {
        file,
        root: store.root.clone(),
    })
}

pub fn id(store: &Store) -> ReplicaId {
    ReplicaId {
        schema: "arc-replica-id/1",
        repository_id: store.repository_id.clone(),
    }
}

/// Read the complete local replica view, including events imported from peers.
pub fn status(store: &Store) -> Result<ReplicaStatus> {
    let events = load_events(store)?;
    let snapshot = snapshot(&events, &store.repository_id)?;
    Ok(status_from_snapshot(store, snapshot))
}

fn status_from_snapshot(store: &Store, snapshot: Option<ReplicaSnapshot>) -> ReplicaStatus {
    match snapshot {
        Some(snapshot) => ReplicaStatus {
            schema: "arc-replica/2",
            repository_id: store.repository_id.clone(),
            project_id: Some(snapshot.project_id),
            peers: snapshot
                .members
                .values()
                .filter(|member| member.repository_id != store.repository_id)
                .cloned()
                .collect(),
            local: Some(snapshot.local),
            authority: Some(snapshot.authority),
        },
        None => ReplicaStatus {
            schema: "arc-replica/2",
            repository_id: store.repository_id.clone(),
            project_id: None,
            local: None,
            peers: Vec::new(),
            authority: None,
        },
    }
}

/// Render the same authority facts used by the JSON status surfaces.
pub fn render_status(status: &ReplicaStatus) {
    let Some(local) = &status.local else {
        println!("replica: unpaired (repository {})", status.repository_id);
        return;
    };
    println!(
        "replica: {} (repository {}, project {})",
        local.name,
        local.repository_id,
        status.project_id.as_deref().unwrap_or("unknown")
    );
    if status.peers.is_empty() {
        println!("  peers: none");
    } else {
        println!(
            "  peers: {}",
            status
                .peers
                .iter()
                .map(|peer| format!("{} ({})", peer.name, peer.repository_id))
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    let Some(authority) = &status.authority else {
        println!("  integration authority: none");
        return;
    };
    if let Some(holder) = &authority.holder {
        println!("  integration authority: held by {}", holder.name);
    } else if let Some(offer) = &authority.offer_in_flight {
        println!(
            "  integration authority: offer in flight from {} to {} ({})",
            offer.from.name, offer.to.name, offer.offer_id
        );
    } else {
        println!("  integration authority: none");
    }
    if let Some(reclaim) = &authority.reclaim_request {
        println!(
            "  reclaim requested: {} for offer {} ({})",
            reclaim.reason, reclaim.offer_id, reclaim.from.name
        );
    }
}

/// Clear foreign checkout bindings from the operational state projection.
/// The originating event remains intact for provenance and export.
pub fn localize_change(
    local_repository_id: &str,
    events: &[Event],
    state: &mut crate::state::ChangeState,
) {
    if let Some(event) = events.iter().rev().find(|event| {
        event.repository_id == local_repository_id
            && matches!(event.payload, Payload::ChangeCheckoutBound { .. })
    }) {
        if let Payload::ChangeCheckoutBound {
            branch,
            worktree,
            worktree_created,
            worktree_owner_token,
            checkout_host,
        } = &event.payload
        {
            if branch == &state.branch {
                state.worktree = Some(worktree.clone());
                state.worktree_created = *worktree_created;
                state.worktree_owner_token = worktree_owner_token.clone();
                state.checkout_host = checkout_host.clone();
                return;
            }
        }
    }
    if let Some(event) = events
        .iter()
        .find(|event| matches!(event.payload, Payload::ChangeOpened { .. }))
    {
        if event.repository_id == local_repository_id {
            if let Payload::ChangeOpened {
                worktree,
                worktree_created,
                worktree_owner_token,
                checkout_host,
                ..
            } = &event.payload
            {
                state.worktree = worktree.clone();
                state.worktree_created = *worktree_created;
                state.worktree_owner_token = worktree_owner_token.clone();
                state.checkout_host = checkout_host.clone();
                return;
            }
        }
    }
    state.worktree = None;
    state.worktree_created = false;
    state.worktree_owner_token = None;
    state.checkout_host = None;
}

pub fn init(ctx: &Ctx, store: &Store, name: &str) -> Result<()> {
    ids::validate_slug(name).context("replica name must use [a-z0-9-]")?;
    ctx.ensure_declared_actor(store)?;
    let _lock = lock(store)?;
    if !load_events(store)?.is_empty() {
        bail!("this store already belongs to a replica project; import its pairing record");
    }
    let project_id = ids::new_identifier();
    let identity = ReplicaIdentity {
        name: name.to_string(),
        repository_id: store.repository_id.clone(),
    };
    let mut event = make_event(
        ctx,
        store,
        &project_id,
        identity,
        ReplicaPayload::Initialized,
    );
    write_local_event(store, &mut event)?;
    println!("replica: {name}");
    println!("project: {project_id}");
    println!("integration authority: held by {name}");
    Ok(())
}

pub fn pair(ctx: &Ctx, store: &Store, name: &str, repository_id: &str) -> Result<()> {
    ids::validate_slug(name).context("replica name must use [a-z0-9-]")?;
    ids::validate_id_component(repository_id).context("invalid peer repository ID")?;
    ctx.ensure_declared_actor(store)?;
    let _lock = lock(store)?;
    let events = load_events(store)?;
    let current = snapshot(&events, &store.repository_id)?
        .context("initialize the first replica before pairing another store")?;
    if repository_id == store.repository_id {
        bail!("a store cannot pair with itself");
    }
    match current.members.get(repository_id) {
        Some(existing) if existing.name == name => {
            println!("already paired: {name} ({repository_id})");
            return Ok(());
        }
        Some(existing) => bail!(
            "repository {repository_id} is already paired as {:?}",
            existing.name
        ),
        None => {}
    }
    if let Some(existing) = current.members.values().find(|member| member.name == name) {
        bail!(
            "replica name {name:?} is already assigned to repository {}",
            existing.repository_id
        );
    }
    let mut event = make_event(
        ctx,
        store,
        &current.project_id,
        current.local,
        ReplicaPayload::Paired {
            peer: ReplicaIdentity {
                name: name.to_string(),
                repository_id: repository_id.to_string(),
            },
        },
    );
    write_local_event(store, &mut event)?;
    println!("paired: {name} ({repository_id})");
    println!("export the pairing record with `arc replica export`");
    Ok(())
}

pub fn export(store: &Store, output: &str) -> Result<()> {
    let events = load_events(store)?;
    let state = snapshot(&events, &store.repository_id)?
        .context("this store has no replica project to export")?;
    let mut events = events;
    events.sort_by(|left, right| left.event_id.cmp(&right.event_id));
    let mut bundle = ReplicaBundle {
        schema: BUNDLE_SCHEMA.to_string(),
        project_id: state.project_id,
        source_replica_id: store.repository_id.clone(),
        events,
        events_sha256: String::new(),
    };
    bundle.events_sha256 = events_digest(&bundle.events)?;
    let bytes = serde_json::to_vec_pretty(&bundle)?;
    if output == "-" {
        use std::io::Write as _;
        std::io::stdout().write_all(&bytes)?;
        eprintln!("events: {}", bundle.events.len());
        eprintln!("sha256: {}", bundle_digest(&bundle)?);
    } else {
        fs::write(output, &bytes)
            .with_context(|| format!("cannot write replica bundle {output}"))?;
        println!("events: {}", bundle.events.len());
        println!("sha256: {}", bundle_digest(&bundle)?);
        println!("output: {output}");
    }
    Ok(())
}

pub fn import(
    ctx: &Ctx,
    store: &Store,
    input: &str,
    dry_run: bool,
    publisher: Option<&str>,
    received_sha256: Option<&str>,
) -> Result<crate::import_authorization::ImportResult> {
    let bytes = if input == "-" {
        use std::io::Read as _;
        let mut bytes = Vec::new();
        std::io::stdin().read_to_end(&mut bytes)?;
        bytes
    } else {
        fs::read(input).with_context(|| format!("cannot read replica bundle {input}"))?
    };
    crate::import_authorization::verify_received_digest(&bytes, received_sha256)?;
    let bundle = parse_bundle(&bytes)?;
    let digest = bundle_digest(&bundle)?;
    let import_path = imports_dir(store).join(format!("{digest}.json"));
    let operator_path = crate::policy::operator_path(&ctx.cwd)?;
    let initial_declarations = crate::policy::load_with_operator_path(&ctx.cwd, &operator_path)?;
    let initial_policy = initial_declarations.replica;
    let known = load_events(store)?;
    let known_by_id = event_map(&known)?;
    let receipt_exists = import_path.is_file();
    let mut added = Vec::new();
    for event in &bundle.events {
        match known_by_id.get(&event.event_id) {
            Some(existing) if existing == event => {}
            Some(_) => bail!(
                "replica event {} conflicts with the local event; nothing was imported",
                event.event_id
            ),
            None => added.push(event.clone()),
        }
    }
    let mut candidate = known.clone();
    candidate.extend(added.iter().cloned());
    let before = snapshot(&known, &store.repository_id)?;
    let mut after = snapshot(&candidate, &store.repository_id)?;
    let admission_events: Vec<_> = added
        .iter()
        .map(|event| Ok(("replica".into(), serde_json::to_value(event)?)))
        .collect::<Result<_>>()?;
    let authorize = |policy: &crate::import_authorization::ReplicaPolicy| {
        crate::import_authorization::plan_import(
            policy,
            &operator_path,
            crate::import_authorization::ImportRequest {
                bytes: &bytes,
                principal: publisher,
                received_sha256,
                source_replica_id: Some(&bundle.source_replica_id),
                project_id: Some(&bundle.project_id),
                receiver_id: &store.repository_id,
                receiver_project: before.as_ref().map(|state| state.project_id.as_str()),
                events: &admission_events,
                closure: None,
            },
        )
    };
    let authorization = authorize(&initial_policy)?;
    if before
        .as_ref()
        .is_some_and(|state| state.project_id != bundle.project_id)
    {
        bail!("replica bundle belongs to a different logical project; nothing was imported");
    }
    if !after
        .as_ref()
        .is_some_and(|state| state.members.contains_key(&bundle.source_replica_id))
    {
        bail!("replica bundle source is not a member of its project; nothing was imported");
    }

    let local = after
        .as_ref()
        .and_then(|state| state.members.get(&store.repository_id))
        .cloned()
        .context("replica bundle does not name this local repository")?;
    let _lock = if dry_run { None } else { Some(lock(store)?) };
    let _ledger = if dry_run {
        None
    } else {
        Some(store.lock_event_ids()?)
    };
    let _publication = if dry_run {
        None
    } else {
        Some(crate::policy::lock_publication(&operator_path)?)
    };
    if !dry_run {
        let current_declarations =
            crate::policy::load_with_operator_path(&ctx.cwd, &operator_path)?;
        let current_policy = current_declarations.replica;
        let changed_input = if current_policy != initial_policy {
            Some("operator replica policy")
        } else if current_declarations.policy.require_declared_actor
            != initial_declarations.policy.require_declared_actor
        {
            Some("policy.require_declared_actor")
        } else {
            None
        };
        if let Some(changed_input) = changed_input {
            return Err(crate::import_authorization::Refusal(format!(
                "authorization configuration moved before publication: {changed_input}"
            ))
            .into());
        }
        if load_events(store)? != known {
            bail!("replica history moved before publication; retry import");
        }
        authorize(&current_policy)?;
    }
    let accepted_offer = after.as_ref().and_then(|state| {
        state
            .authority
            .offer_in_flight
            .as_ref()
            .filter(|offer| offer.to.repository_id == store.repository_id)
            .map(|offer| offer.offer_id.clone())
    });
    let mut acquired = None;
    if let Some(offer_id) = accepted_offer {
        let already_acquired = candidate.iter().any(|event| {
            matches!(
                &event.payload,
                ReplicaPayload::AuthorityAcquired { offer_id: existing }
                    if existing == &offer_id
            )
        });
        if !already_acquired {
            let project_id = after
                .as_ref()
                .map(|state| state.project_id.as_str())
                .context("replica project disappeared during import planning")?;
            let mut event = make_event(
                ctx,
                store,
                project_id,
                local.clone(),
                ReplicaPayload::AuthorityAcquired { offer_id },
            );
            event = preview_event(&event, &candidate)?;
            candidate.push(event.clone());
            added.push(event);
            acquired = Some(true);
            after = snapshot(&candidate, &store.repository_id)?;
        }
    }
    if dry_run {
        print_import_report(
            &bundle,
            &digest,
            &added,
            receipt_exists,
            after.as_ref(),
            true,
        );
        return Ok(crate::model::OperationResult {
            exit_code: 0,
            published: false,
            output: crate::import_authorization::ImportSummary {
                custody: None,
                introduced_event_ids: if receipt_exists {
                    Vec::new()
                } else {
                    added.iter().map(|event| event.event_id.clone()).collect()
                },
                authorization: authorization.clone(),
            },
        });
    }
    ctx.ensure_declared_actor(store)?;
    if receipt_exists {
        println!("source replica: {}", bundle.source_replica_id);
        println!("bundle sha256: {digest}");
        println!("events: 0 imported (receipt already recorded); no changes");
        return Ok(crate::model::OperationResult {
            exit_code: 0,
            published: false,
            output: crate::import_authorization::ImportSummary {
                custody: None,
                introduced_event_ids: if receipt_exists {
                    Vec::new()
                } else {
                    added.iter().map(|event| event.event_id.clone()).collect()
                },
                authorization: authorization.clone(),
            },
        });
    }
    if let Some(newest) = bundle
        .events
        .iter()
        .map(|event| event.event_id.as_str())
        .max()
    {
        store.advance_event_id(newest)?;
    }
    if acquired.is_some() {
        let event = added.last_mut().context("local acquisition disappeared")?;
        let preview = event.event_id.clone();
        event.event_id = store.issue_event_id()?.to_string();
        candidate.retain(|event| event.event_id != preview);
        candidate.push(event.clone());
        after = snapshot(&candidate, &store.repository_id)?;
    }
    let batch = ImportBatch {
        schema: IMPORT_SCHEMA.to_string(),
        source_replica_id: bundle.source_replica_id.clone(),
        bundle_sha256: digest.clone(),
        imported_at: Utc::now(),
        authorization: authorization.clone(),
        events: added.clone(),
    };
    let mut batch_bytes = serde_json::to_vec_pretty(&batch)?;
    batch_bytes.push(b'\n');
    create_private_dir_all(
        import_path
            .parent()
            .context("replica import has no parent")?,
    )?;
    write_exclusive(&import_path, &batch_bytes)
        .with_context(|| format!("replica import admission {digest} publication failed"))?;
    print_import_report(&bundle, &digest, &added, false, after.as_ref(), false);
    if acquired.is_some() {
        println!("integration authority: acquired by {}", local.name);
    }
    Ok(crate::model::OperationResult {
        exit_code: 0,
        published: true,
        output: crate::import_authorization::ImportSummary {
            custody: None,
            introduced_event_ids: added.iter().map(|event| event.event_id.clone()).collect(),
            authorization,
        },
    })
}

fn print_import_report(
    bundle: &ReplicaBundle,
    digest: &str,
    added: &[ReplicaEvent],
    receipt_exists: bool,
    after: Option<&ReplicaSnapshot>,
    dry_run: bool,
) {
    println!("source replica: {}", bundle.source_replica_id);
    println!("bundle sha256: {digest}");
    if dry_run {
        println!("dry-run: would import {} event(s)", added.len());
    } else {
        println!("events: {} imported", added.len());
    }
    if receipt_exists {
        println!("receipt: already recorded");
    } else if dry_run {
        println!("receipt: would record source replica and bundle digest");
    } else {
        println!("receipt: recorded");
    }
    if let Some(state) = after {
        if let Some(holder) = &state.authority.holder {
            println!("integration authority: held by {}", holder.name);
        } else if let Some(offer) = &state.authority.offer_in_flight {
            println!(
                "integration authority: offer in flight to {}",
                offer.to.name
            );
        }
    }
}

pub fn offer(ctx: &Ctx, store: &Store, recipient: &str) -> Result<()> {
    ctx.ensure_declared_actor(store)?;
    let _lock = lock(store)?;
    let events = load_events(store)?;
    let current = snapshot(&events, &store.repository_id)?
        .context("initialize or import a pairing record before offering authority")?;
    let to = current
        .members
        .values()
        .find(|member| member.name == recipient)
        .cloned()
        .with_context(|| format!("replica {recipient:?} is not paired with this project"))?;
    if to.repository_id == store.repository_id {
        bail!("a replica cannot offer integration authority to itself");
    }
    let Some(holder) = &current.authority.holder else {
        bail!("integration authority is not held locally; it cannot be offered");
    };
    if holder.repository_id != store.repository_id {
        bail!(
            "integration authority is held by {}; this replica cannot offer it",
            holder.name
        );
    }
    let parent_event_id = active_grant(&events, &current.project_id, &store.repository_id)?;
    let mut event = make_event(
        ctx,
        store,
        &current.project_id,
        current.local,
        ReplicaPayload::AuthorityOffered {
            offer_id: String::new(),
            to: to.clone(),
            parent_event_id,
        },
    );
    write_local_event(store, &mut event)?;
    println!("authority offer: {}", event.event_id);
    println!("from: {}", holder.name);
    println!("to: {}", to.name);
    println!("integration authority: none; offer in flight");
    println!("export the offer with `arc replica export`");
    Ok(())
}

pub fn reclaim(ctx: &Ctx, store: &Store, reason: &str) -> Result<()> {
    if reason.trim().is_empty() {
        bail!("a reason is required to reclaim integration authority");
    }
    ctx.ensure_declared_actor(store)?;
    let _lock = lock(store)?;
    let events = load_events(store)?;
    let current =
        snapshot(&events, &store.repository_id)?.context("this store has no replica project")?;
    let offer_id = current
        .authority
        .offer_in_flight
        .as_ref()
        .filter(|offer| offer.from.repository_id == store.repository_id)
        .map(|offer| offer.offer_id.clone())
        .or_else(|| {
            // An offer in flight from another replica already moved the grant
            // on, so its previous holder has nothing left to return.
            if current.authority.offer_in_flight.is_some() {
                return None;
            }
            events.iter().find_map(|event| match &event.payload {
                ReplicaPayload::AuthorityAcquired { offer_id }
                    if event.event_id == current.authority_event_id =>
                {
                    Some(offer_id.clone())
                }
                _ => None,
            })
        })
        .context("this replica has no active authority offer to reclaim")?;
    let offer = events
        .iter()
        .find_map(|event| match &event.payload {
            ReplicaPayload::AuthorityOffered {
                offer_id: id, to, ..
            } if id == &offer_id && event.actor.repository_id == store.repository_id => {
                Some(AuthorityOffer {
                    offer_id: id.clone(),
                    from: event.actor.clone(),
                    to: to.clone(),
                })
            }
            _ => None,
        })
        .context("this replica has no active authority offer to reclaim")?;
    if events.iter().any(|event| {
        matches!(&event.payload,
        ReplicaPayload::AuthorityReclaimRequested { offer_id: id, .. } if id == &offer_id)
    }) {
        bail!("authority return has already been requested for offer {offer_id}");
    }
    let mut event = make_event(
        ctx,
        store,
        &current.project_id,
        current.local,
        ReplicaPayload::AuthorityReclaimRequested {
            offer_id: offer.offer_id.clone(),
            reason: reason.to_string(),
        },
    );
    write_local_event(store, &mut event)?;
    println!("authority return requested for offer: {}", offer.offer_id);
    println!("reason: {reason}");
    println!(
        "integration authority: blocked until {} confirms return",
        offer.to.name
    );
    println!("export the request with `arc replica export`");
    Ok(())
}

pub fn confirm_return(ctx: &Ctx, store: &Store) -> Result<()> {
    ctx.ensure_declared_actor(store)?;
    let _lock = lock(store)?;
    let events = load_events(store)?;
    let current =
        snapshot(&events, &store.repository_id)?.context("this store has no replica project")?;
    if current
        .authority
        .holder
        .as_ref()
        .is_none_or(|holder| holder.repository_id != store.repository_id)
    {
        if current
            .authority
            .offer_in_flight
            .as_ref()
            .is_some_and(|offer| offer.from.repository_id == store.repository_id)
        {
            bail!("no current applicable return request; authority was forwarded");
        }
        bail!("no current applicable return request; this replica does not hold authority");
    }
    let offer_id = events
        .iter()
        .find_map(|event| match &event.payload {
            ReplicaPayload::AuthorityAcquired { offer_id }
                if event.event_id == current.authority_event_id =>
            {
                Some(offer_id.clone())
            }
            _ => None,
        })
        .context("no current applicable return request for this authority grant")?;
    let request = events
        .iter()
        .find(|event| {
            matches!(&event.payload,
        ReplicaPayload::AuthorityReclaimRequested { offer_id: requested, .. }
            if requested == &offer_id)
        })
        .context("no current applicable return request for this authority grant")?;
    let mut event = make_event(
        ctx,
        store,
        &current.project_id,
        current.local,
        ReplicaPayload::AuthorityReturnConfirmed {
            offer_id: offer_id.clone(),
            request_id: request.event_id.clone(),
        },
    );
    let mut candidate = events;
    candidate.push(preview_event(&event, &candidate)?);
    snapshot(&candidate, &store.repository_id)?;
    write_local_event(store, &mut event)?;
    println!("authority return confirmed for offer: {offer_id}");
    println!("integration authority: blocked here; export the confirmation to the origin");
    Ok(())
}

/// Return an integration refusal when a paired local store lacks authority.
pub fn integration_refusal(store: &Store) -> Result<Option<String>> {
    let status = status(store)?;
    let Some(local) = status.local else {
        return Ok(None);
    };
    let Some(authority) = status.authority else {
        return Ok(None);
    };
    if authority
        .holder
        .as_ref()
        .is_some_and(|holder| holder.repository_id == store.repository_id)
    {
        return Ok(None);
    }
    let refusal = if let Some(holder) = authority.holder {
        format!(
            "replica {} does not hold integration authority; holder is {}",
            local.name, holder.name
        )
    } else if let Some(offer) = authority.offer_in_flight {
        format!(
            "replica {} does not hold integration authority; offer is in flight from {} to {}",
            local.name, offer.from.name, offer.to.name
        )
    } else {
        format!("replica {} does not hold integration authority", local.name)
    };
    Ok(Some(refusal))
}

/// Detect a live local claim competing with a newly imported peer claim.
pub fn live_claim_contest(
    store: &Store,
    change_id: &str,
    incoming_events: &[Event],
    repository: &[Event],
    new_event_ids: &BTreeSet<String>,
    rewrites: &crate::rewrite::RewriteMap,
) -> Result<Option<ClaimContest>> {
    if !store
        .list_change_ids()?
        .iter()
        .any(|existing| existing == change_id)
    {
        return Ok(None);
    }
    let replica_status = status(store)?;
    let Some(local_replica) = replica_status.local else {
        return Ok(None);
    };
    if replica_status.peers.is_empty() {
        return Ok(None);
    }
    let local_events = store.load_events(change_id)?;
    let local_state = store.state(change_id)?;
    let Some(local_claim) = local_state.claim.as_ref() else {
        return Ok(None);
    };
    if !crate::state::claim_timing_at(local_claim, Utc::now()).active {
        return Ok(None);
    }
    let local_claim_is_local = local_events.iter().any(|event| {
        event.repository_id == store.repository_id
            && matches!(
                &event.payload,
                Payload::ClaimSet { claim_id, .. } if claim_id == &local_claim.claim_id
            )
    });
    if !local_claim_is_local {
        return Ok(None);
    }

    let mut incoming_events = incoming_events.to_vec();
    incoming_events.sort_by(|left, right| left.event_id.cmp(&right.event_id));
    let incoming_state =
        crate::state::reduce_with_repository(&incoming_events, rewrites, repository)?;
    let Some(incoming_claim) = incoming_state.claim.as_ref() else {
        return Ok(None);
    };
    if !crate::state::claim_timing_at(incoming_claim, Utc::now()).active
        || incoming_claim.claim_id == local_claim.claim_id
    {
        return Ok(None);
    }
    let incoming_claim_event = incoming_events.iter().rev().find(|event| {
        new_event_ids.contains(&event.event_id)
            && matches!(
                &event.payload,
                Payload::ClaimSet { claim_id, .. } if claim_id == &incoming_claim.claim_id
            )
    });
    let Some(incoming_claim_event) = incoming_claim_event else {
        return Ok(None);
    };
    if incoming_claim_event.repository_id == store.repository_id {
        return Ok(None);
    }
    let incoming_replica = replica_status
        .peers
        .iter()
        .find(|peer| peer.repository_id == incoming_claim_event.repository_id)
        .map(|peer| peer.name.clone())
        .unwrap_or_else(|| incoming_claim_event.repository_id.clone());
    Ok(Some(ClaimContest {
        local_replica: local_replica.name,
        local_actor: local_claim.owner.actor.clone(),
        incoming_replica,
        incoming_actor: incoming_claim.owner.actor.clone(),
    }))
}

fn make_event(
    ctx: &Ctx,
    store: &Store,
    project_id: &str,
    actor: ReplicaIdentity,
    payload: ReplicaPayload,
) -> ReplicaEvent {
    let attribution = ctx.resolve_model();
    ctx.announce_model_unavailable(&attribution);
    let (session_resolution, session_resolution_reason) =
        if ctx.harness.is_some() && ctx.session.is_some() {
            (
                attribution
                    .session_verdict
                    .as_ref()
                    .map(crate::model::SessionVerdict::resolution),
                attribution
                    .session_verdict
                    .as_ref()
                    .and_then(crate::model::SessionVerdict::reason)
                    .map(str::to_string),
            )
        } else {
            (None, None)
        };
    ReplicaEvent {
        schema: EVENT_SCHEMA.to_string(),
        event_id: String::new(),
        project_id: project_id.to_string(),
        repository_id: store.repository_id.clone(),
        actor,
        recorded_by: ctx.actor.clone(),
        harness: ctx.harness.clone(),
        session: ctx.session.clone(),
        session_resolution,
        session_resolution_reason,
        model: attribution.model,
        model_provenance: attribution.provenance,
        created_at: Utc::now(),
        payload,
    }
}

fn preview_event(event: &ReplicaEvent, history: &[ReplicaEvent]) -> Result<ReplicaEvent> {
    let floor = history
        .iter()
        .map(|event| event.event_id.as_str())
        .max()
        .context("replica preview has no prior history")?
        .parse::<ulid::Ulid>()?;
    let mut preview = event.clone();
    preview.event_id = ids::after_floor(ulid::Ulid::new(), floor)
        .context("no event ID remains for replica planning")?
        .to_string();
    Ok(preview)
}

fn active_grant(events: &[ReplicaEvent], project_id: &str, repository_id: &str) -> Result<String> {
    let state = snapshot(events, repository_id)?.context("this store has no replica project")?;
    if state.project_id != project_id {
        bail!("replica project ID does not match the active authority state");
    }
    if state.local.repository_id != repository_id {
        bail!("local replica identity does not match the store repository ID");
    }
    if state
        .authority
        .holder
        .as_ref()
        .is_none_or(|holder| holder.repository_id != repository_id)
    {
        bail!("this replica does not hold integration authority");
    }
    Ok(state.authority_event_id)
}

fn snapshot(events: &[ReplicaEvent], local_repository_id: &str) -> Result<Option<ReplicaSnapshot>> {
    if events.is_empty() {
        return Ok(None);
    }
    let mut by_id = BTreeMap::new();
    for event in events {
        validate_event(event)?;
        match by_id.insert(event.event_id.as_str(), event) {
            Some(existing) if existing != event => {
                bail!("replica event {} has conflicting contents", event.event_id)
            }
            Some(_) => bail!("replica event {} is duplicated", event.event_id),
            None => {}
        }
    }
    let projects = events
        .iter()
        .map(|event| event.project_id.as_str())
        .collect::<BTreeSet<_>>();
    if projects.len() != 1 {
        bail!("replica store contains events from different logical projects");
    }
    let project_id = events[0].project_id.clone();
    let initialized = events
        .iter()
        .filter(|event| matches!(event.payload, ReplicaPayload::Initialized))
        .collect::<Vec<_>>();
    let [initial] = initialized.as_slice() else {
        bail!("replica project must have exactly one initial identity event");
    };
    let mut members = BTreeMap::<String, ReplicaIdentity>::new();
    add_member(&mut members, initial.actor.clone())?;
    for event in events {
        if let ReplicaPayload::Paired { peer } = &event.payload {
            add_member(&mut members, event.actor.clone())?;
            add_member(&mut members, peer.clone())?;
        }
    }
    let mut reachable = BTreeSet::from([initial.actor.repository_id.clone()]);
    loop {
        let before = reachable.len();
        for event in events {
            if let ReplicaPayload::Paired { peer } = &event.payload {
                if reachable.contains(&event.actor.repository_id) {
                    reachable.insert(peer.repository_id.clone());
                }
            }
        }
        if reachable.len() == before {
            break;
        }
    }
    if reachable.len() != members.len() {
        bail!("replica pairing records include a member not paired from the initial replica");
    }
    for event in events {
        match &event.payload {
            ReplicaPayload::Initialized | ReplicaPayload::Paired { .. } => {}
            ReplicaPayload::AuthorityOffered { to, .. } => {
                if members.get(&event.actor.repository_id) != Some(&event.actor) {
                    bail!(
                        "authority offer {} is authored by an unknown replica",
                        event.event_id
                    );
                }
                if members.get(&to.repository_id) != Some(to) {
                    bail!(
                        "authority offer {} names an unpaired recipient",
                        event.event_id
                    );
                }
            }
            ReplicaPayload::AuthorityAcquired { .. }
            | ReplicaPayload::AuthorityReclaimed { .. }
            | ReplicaPayload::AuthorityReclaimRequested { .. }
            | ReplicaPayload::AuthorityReturnConfirmed { .. } => {
                if members.get(&event.actor.repository_id) != Some(&event.actor) {
                    bail!(
                        "authority event {} is authored by an unknown replica",
                        event.event_id
                    );
                }
            }
        }
    }
    if members.get(&initial.actor.repository_id) != Some(&initial.actor) {
        bail!("initial replica identity conflicts with a pairing record");
    }
    let local = members.get(local_repository_id).cloned();
    let local = local.context("this repository is not named in the replica pairing record")?;
    let (authority, authority_event_id) = authority_state(events, initial, &members)?;
    Ok(Some(ReplicaSnapshot {
        project_id,
        local,
        members,
        authority,
        authority_event_id,
    }))
}

fn add_member(
    members: &mut BTreeMap<String, ReplicaIdentity>,
    identity: ReplicaIdentity,
) -> Result<()> {
    validate_identity(&identity)?;
    if let Some(existing) = members.get(&identity.repository_id) {
        if existing != &identity {
            bail!(
                "repository {} has conflicting replica names {:?} and {:?}",
                identity.repository_id,
                existing.name,
                identity.name
            );
        }
        return Ok(());
    }
    if let Some(existing) = members
        .values()
        .find(|existing| existing.name == identity.name)
    {
        bail!(
            "replica name {:?} is assigned to repositories {} and {}",
            identity.name,
            existing.repository_id,
            identity.repository_id
        );
    }
    members.insert(identity.repository_id.clone(), identity);
    Ok(())
}

fn authority_state(
    events: &[ReplicaEvent],
    initial: &ReplicaEvent,
    members: &BTreeMap<String, ReplicaIdentity>,
) -> Result<(AuthorityStatus, String)> {
    let offers = events
        .iter()
        .filter_map(|event| match &event.payload {
            ReplicaPayload::AuthorityOffered { offer_id, .. } => Some((offer_id.as_str(), event)),
            _ => None,
        })
        .collect::<BTreeMap<_, _>>();
    if offers.len()
        != events
            .iter()
            .filter(|event| matches!(event.payload, ReplicaPayload::AuthorityOffered { .. }))
            .count()
    {
        bail!("replica project contains duplicate authority offer IDs");
    }
    let mut acquires = BTreeMap::<&str, &ReplicaEvent>::new();
    let mut requests = BTreeMap::<&str, &ReplicaEvent>::new();
    let mut confirmations = BTreeMap::<&str, &ReplicaEvent>::new();
    for event in events {
        match &event.payload {
            ReplicaPayload::AuthorityAcquired { offer_id } => {
                let offer = offers.get(offer_id.as_str()).with_context(|| {
                    format!("authority acquisition names missing offer {offer_id}")
                })?;
                let to = match &offer.payload {
                    ReplicaPayload::AuthorityOffered { to, .. } => to,
                    _ => unreachable!("offers contains only authority offer events"),
                };
                if to.repository_id != event.actor.repository_id {
                    bail!("authority offer {offer_id} was acquired by an unnamed replica");
                }
                if acquires.insert(offer_id, event).is_some() {
                    bail!("authority offer {offer_id} was acquired more than once");
                }
            }
            ReplicaPayload::AuthorityReclaimRequested { offer_id, reason } => {
                let offer = offers
                    .get(offer_id.as_str())
                    .with_context(|| format!("authority reclaim names missing offer {offer_id}"))?;
                if event.actor.repository_id != offer.actor.repository_id {
                    bail!("authority offer {offer_id} was reclaimed by a non-offering replica");
                }
                if reason.trim().is_empty() {
                    bail!("authority offer {offer_id} has a reclaim without a reason");
                }
                if requests.insert(offer_id, event).is_some() {
                    bail!("authority offer {offer_id} has more than one reclaim request");
                }
            }
            ReplicaPayload::AuthorityReturnConfirmed {
                offer_id,
                request_id,
            } => {
                let offer = offers.get(offer_id.as_str()).with_context(|| {
                    format!("authority confirmation names missing offer {offer_id}")
                })?;
                let to = match &offer.payload {
                    ReplicaPayload::AuthorityOffered { to, .. } => to,
                    _ => unreachable!(),
                };
                if event.actor.repository_id != to.repository_id {
                    bail!("authority offer {offer_id} was confirmed by a non-recipient replica");
                }
                if confirmations.insert(offer_id, event).is_some() {
                    bail!("authority offer {offer_id} has more than one return confirmation");
                }
                let request = requests.get(offer_id.as_str());
                if request.is_some_and(|request| request.event_id != *request_id) {
                    bail!("authority offer {offer_id} confirmation names a different request");
                }
            }
            _ => {}
        }
    }
    for (offer_id, confirmation) in &confirmations {
        let ReplicaPayload::AuthorityReturnConfirmed { request_id, .. } = &confirmation.payload
        else {
            unreachable!()
        };
        if requests
            .get(offer_id)
            .is_none_or(|request| request.event_id != *request_id)
        {
            bail!("authority offer {offer_id} confirmation names a missing request");
        }
    }
    let mut offers_by_parent = BTreeMap::<&str, &ReplicaEvent>::new();
    for event in offers.values() {
        let (payload_id, parent_id) = match &event.payload {
            ReplicaPayload::AuthorityOffered {
                offer_id,
                parent_event_id,
                ..
            } => (offer_id, parent_event_id),
            _ => unreachable!("offers contains only authority offer events"),
        };
        if offers_by_parent
            .insert(parent_id.as_str(), *event)
            .is_some()
        {
            bail!("replica project contains competing offers from one authority state");
        }
        if payload_id != &event.event_id {
            bail!("authority offer ID does not match its event ID");
        }
    }
    for offer_id in confirmations.keys() {
        if acquires
            .get(offer_id)
            .is_some_and(|acquired| offers_by_parent.contains_key(acquired.event_id.as_str()))
        {
            bail!("authority offer {offer_id} was forwarded; its recipient cannot confirm return");
        }
    }
    let mut grants = BTreeMap::<String, String>::new();
    grants.insert(
        initial.event_id.clone(),
        initial.actor.repository_id.clone(),
    );
    let mut pending = offers.clone();
    let mut offer_grants = BTreeMap::<String, String>::new();
    loop {
        let ready = pending
            .iter()
            .filter_map(|(offer_id, event)| {
                let parent_id = match &event.payload {
                    ReplicaPayload::AuthorityOffered {
                        parent_event_id, ..
                    } => parent_event_id.as_str(),
                    _ => unreachable!("pending contains only authority offer events"),
                };
                grants
                    .get(parent_id)
                    .map(|holder| ((*offer_id).to_string(), *event, holder.clone()))
            })
            .collect::<Vec<_>>();
        if ready.is_empty() {
            break;
        }
        for (offer_id, event, holder_id) in ready {
            if event.actor.repository_id != holder_id {
                bail!("authority offer {offer_id} was not made by its holder");
            }
            if let ReplicaPayload::AuthorityOffered {
                parent_event_id, ..
            } = &event.payload
            {
                offer_grants.insert(offer_id.clone(), parent_event_id.clone());
            }
            pending.remove(offer_id.as_str());
            if let Some(acquired) = acquires.get(offer_id.as_str()) {
                grants.insert(
                    acquired.event_id.clone(),
                    acquired.actor.repository_id.clone(),
                );
            }
            if let Some(confirmed) = confirmations.get(offer_id.as_str()) {
                grants.insert(
                    confirmed.event_id.clone(),
                    event.actor.repository_id.clone(),
                );
            }
        }
    }
    if let Some((offer_id, _)) = pending.iter().next() {
        bail!("authority offer {offer_id} names an unknown authority event");
    }
    for event in events {
        match &event.payload {
            ReplicaPayload::AuthorityAcquired { offer_id }
            | ReplicaPayload::AuthorityReclaimRequested { offer_id, .. }
            | ReplicaPayload::AuthorityReturnConfirmed { offer_id, .. }
                if !offer_grants.contains_key(offer_id) =>
            {
                bail!("authority event names an unreachable offer {offer_id}");
            }
            _ => {}
        }
    }
    let mut holder_id = initial.actor.repository_id.clone();
    let mut grant_id = initial.event_id.clone();
    let mut reclaim_request = None;
    let mut visited = BTreeSet::new();
    loop {
        if !visited.insert(grant_id.clone()) {
            bail!("replica authority history contains a cycle");
        }
        let Some(offer) = offers_by_parent.get(grant_id.as_str()) else {
            return Ok((
                AuthorityStatus {
                    holder: members.get(&holder_id).cloned(),
                    offer_in_flight: None,
                    reclaim_request,
                },
                grant_id,
            ));
        };
        let offer_id = match &offer.payload {
            ReplicaPayload::AuthorityOffered { offer_id, .. } => offer_id,
            _ => unreachable!("offers_by_parent contains only authority offers"),
        };
        reclaim_request = requests.get(offer_id.as_str()).map(|request| {
            let reason = match &request.payload {
                ReplicaPayload::AuthorityReclaimRequested { reason, .. } => reason.clone(),
                _ => unreachable!("requests contains only reclaim request events"),
            };
            AuthorityReclaim {
                offer_id: offer_id.clone(),
                from: offer.actor.clone(),
                reason,
            }
        });
        if let Some(confirmed) = confirmations.get(offer_id.as_str()) {
            reclaim_request = None;
            holder_id = offer.actor.repository_id.clone();
            grant_id = confirmed.event_id.clone();
            continue;
        }
        if let Some(acquired) = acquires.get(offer_id.as_str()) {
            holder_id = acquired.actor.repository_id.clone();
            grant_id = acquired.event_id.clone();
            continue;
        }
        let to = match &offer.payload {
            ReplicaPayload::AuthorityOffered { to, .. } => to.clone(),
            _ => unreachable!("offers_by_parent contains only authority offers"),
        };
        return Ok((
            AuthorityStatus {
                holder: None,
                offer_in_flight: Some(AuthorityOffer {
                    offer_id: offer_id.clone(),
                    from: offer.actor.clone(),
                    to,
                }),
                reclaim_request,
            },
            grant_id,
        ));
    }
}

fn validate_event(event: &ReplicaEvent) -> Result<()> {
    if event.schema != EVENT_SCHEMA
        && event.schema != "arc-replica-event/1"
        && event.schema != "arc-replica-event/2"
    {
        bail!("unsupported replica event schema {:?}", event.schema);
    }
    if matches!(&event.payload, ReplicaPayload::AuthorityReclaimed { .. }) {
        bail!("legacy authority reclaim cannot prove recipient relinquishment; this replica history requires explicit migration");
    }
    if event.schema == "arc-replica-event/1"
        && matches!(
            &event.payload,
            ReplicaPayload::AuthorityReclaimRequested { .. }
                | ReplicaPayload::AuthorityReturnConfirmed { .. }
        )
    {
        bail!("confirmed return requires replica event/2");
    }
    ids::validate_id_component(&event.event_id)?;
    ids::validate_id_component(&event.project_id)?;
    ids::validate_id_component(&event.repository_id)?;
    validate_identity(&event.actor)?;
    if event.repository_id != event.actor.repository_id {
        bail!(
            "replica event {} has a mismatched repository identity",
            event.event_id
        );
    }
    match &event.payload {
        ReplicaPayload::Initialized => {}
        ReplicaPayload::Paired { peer } => validate_identity(peer)?,
        ReplicaPayload::AuthorityOffered {
            offer_id,
            to,
            parent_event_id,
        } => {
            ids::validate_id_component(offer_id)?;
            ids::validate_id_component(parent_event_id)?;
            validate_identity(to)?;
            if to.repository_id == event.actor.repository_id {
                bail!("authority offer {} names its own replica", event.event_id);
            }
        }
        ReplicaPayload::AuthorityAcquired { offer_id } => ids::validate_id_component(offer_id)?,
        ReplicaPayload::AuthorityReclaimed { .. } => unreachable!(),
        ReplicaPayload::AuthorityReclaimRequested { offer_id, reason } => {
            ids::validate_id_component(offer_id)?;
            if reason.trim().is_empty() {
                bail!("authority reclaim request reason cannot be empty");
            }
        }
        ReplicaPayload::AuthorityReturnConfirmed {
            offer_id,
            request_id,
        } => {
            ids::validate_id_component(offer_id)?;
            ids::validate_id_component(request_id)?;
        }
    }
    Ok(())
}

pub(crate) fn validate_identity(identity: &ReplicaIdentity) -> Result<()> {
    ids::validate_slug(&identity.name).context("replica names must use [a-z0-9-]")?;
    ids::validate_id_component(&identity.repository_id).context("invalid replica repository ID")?;
    Ok(())
}

fn parse_bundle(bytes: &[u8]) -> Result<ReplicaBundle> {
    let bundle: ReplicaBundle =
        serde_json::from_slice(bytes).context("malformed replica bundle")?;
    if bundle.schema != BUNDLE_SCHEMA && bundle.schema != "arc-replica-bundle/2" {
        bail!("unsupported replica bundle schema {:?}", bundle.schema);
    }
    ids::validate_id_component(&bundle.project_id)?;
    ids::validate_id_component(&bundle.source_replica_id)?;
    for event in &bundle.events {
        validate_event(event)?;
        if event.project_id != bundle.project_id {
            bail!("replica bundle carries an event from another project");
        }
    }
    if events_digest(&bundle.events)? != bundle.events_sha256 {
        bail!("replica bundle event checksum does not match");
    }
    let map = event_map(&bundle.events)?;
    if map.len() != bundle.events.len() {
        bail!("replica bundle carries duplicate event IDs");
    }
    Ok(bundle)
}

fn event_map(events: &[ReplicaEvent]) -> Result<BTreeMap<String, ReplicaEvent>> {
    let mut out = BTreeMap::new();
    for event in events {
        validate_event(event)?;
        if let Some(existing) = out.get(&event.event_id) {
            if existing != event {
                bail!("replica event {} has conflicting contents", event.event_id);
            }
            bail!("replica event {} appears more than once", event.event_id);
        }
        out.insert(event.event_id.clone(), event.clone());
    }
    Ok(out)
}

fn events_digest(events: &[ReplicaEvent]) -> Result<String> {
    let mut hasher = Sha256::new();
    for event in events {
        hasher.update(serde_json::to_vec(event)?);
        hasher.update(b"\n");
    }
    Ok(hex::encode(hasher.finalize()))
}

fn bundle_digest(bundle: &ReplicaBundle) -> Result<String> {
    Ok(hex::encode(Sha256::digest(serde_json::to_vec(bundle)?)))
}

/// The store's replica events. They are read once while this process holds
/// the store's replica-state lock, since no other process can then change
/// them, or while it shares its ledger reads; otherwise each call reads them
/// afresh.
pub(crate) fn load_events(store: &Store) -> Result<Vec<ReplicaEvent>> {
    if let Some(events) = held::events(&store.root, || read_events(store)) {
        return events;
    }
    store.shared_replica_events(|| read_events(store))
}

fn read_events(store: &Store) -> Result<Vec<ReplicaEvent>> {
    crate::perf::count("replica_materializations", 1);
    let root = replica_root(store);
    let mut events = BTreeMap::<String, ReplicaEvent>::new();
    let event_dir = root.join("events");
    if event_dir.is_dir() {
        for path in json_files(&event_dir)? {
            let event: ReplicaEvent = serde_json::from_slice(&fs::read(&path)?)
                .with_context(|| format!("malformed replica event {}", path.display()))?;
            insert_event(&mut events, event)?;
        }
    }
    let imported_dir = root.join("imports");
    if imported_dir.is_dir() {
        for path in json_files(&imported_dir)? {
            let batch: ImportBatch = serde_json::from_slice(&fs::read(&path)?)
                .with_context(|| format!("malformed replica import receipt {}", path.display()))?;
            if batch.schema != IMPORT_SCHEMA
                && batch.schema != "arc-replica-import/1"
                && batch.schema != "arc-replica-import/2"
            {
                bail!(
                    "unsupported replica import receipt schema in {}",
                    path.display()
                );
            }
            ids::validate_id_component(&batch.source_replica_id)?;
            if path.file_stem().and_then(|name| name.to_str()) != Some(batch.bundle_sha256.as_str())
            {
                bail!("replica import receipt filename does not match its digest");
            }
            if let Some(receipt) = &batch.authorization {
                let values = batch
                    .events
                    .iter()
                    .map(|event| Ok(("replica".into(), serde_json::to_value(event)?)))
                    .collect::<Result<Vec<_>>>()?;
                crate::import_authorization::validate_receipt_events(receipt, &values)?;
            }
            for event in batch.events {
                insert_event(&mut events, event)?;
            }
        }
    }
    Ok(events.into_values().collect())
}

fn insert_event(events: &mut BTreeMap<String, ReplicaEvent>, event: ReplicaEvent) -> Result<()> {
    validate_event(&event)?;
    if let Some(existing) = events.get(&event.event_id) {
        if existing != &event {
            bail!("replica event {} has conflicting contents", event.event_id);
        }
        bail!("replica event {} is stored more than once", event.event_id);
    }
    events.insert(event.event_id.clone(), event);
    Ok(())
}

fn json_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut paths = fs::read_dir(dir)
        .with_context(|| format!("cannot read replica directory {}", dir.display()))?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    paths.retain(|path| {
        path.extension()
            .is_some_and(|extension| extension == "json")
    });
    paths.sort();
    Ok(paths)
}

fn replica_root(store: &Store) -> PathBuf {
    store.root.join("replicas")
}

fn imports_dir(store: &Store) -> PathBuf {
    replica_root(store).join("imports")
}

fn write_local_event(store: &Store, event: &mut ReplicaEvent) -> Result<()> {
    let _ledger = store.lock_event_ids()?;
    if !event.event_id.is_empty() {
        bail!("local replica event already has an issued identity");
    }
    event.event_id = store.issue_event_id()?.to_string();
    if let ReplicaPayload::AuthorityOffered { offer_id, .. } = &mut event.payload {
        *offer_id = event.event_id.clone();
    }
    let dir = replica_root(store).join("events");
    create_private_dir_all(&dir)?;
    let path = dir.join(format!("{}.json", event.event_id));
    let mut bytes = serde_json::to_vec_pretty(event)?;
    bytes.push(b'\n');
    write_exclusive(&path, &bytes)
        .with_context(|| format!("cannot append replica event {}", event.event_id))
}

fn create_private_dir_all(path: &Path) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .or_else(|error| if path.is_dir() { Ok(()) } else { Err(error) })
        .with_context(|| format!("cannot create replica directory {}", path.display()))
}

/// Publish one complete JSON record without replacing an existing fact.
pub(crate) fn write_exclusive(path: &Path, bytes: &[u8]) -> Result<()> {
    StagedRecord::write(path, bytes)?.publish()
}

/// A complete, synced record beside the path it will be published at. No
/// reader sees it before `publish`, and dropping it leaves nothing behind.
pub(crate) struct StagedRecord {
    path: PathBuf,
    temporary: PathBuf,
}

impl StagedRecord {
    pub(crate) fn write(path: &Path, bytes: &[u8]) -> Result<Self> {
        let file_name = path
            .file_name()
            .context("replica event path has no file name")?
            .to_string_lossy();
        let staged = Self {
            path: path.to_path_buf(),
            temporary: path.with_file_name(format!(".{file_name}.{}.tmp", ids::new_identifier())),
        };
        let write = || -> Result<()> {
            use std::os::unix::fs::OpenOptionsExt;
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&staged.temporary)
                .with_context(|| format!("cannot create {}", staged.temporary.display()))?;
            file.write_all(bytes)?;
            file.sync_all()?;
            Ok(())
        };
        write().map_err(|error| publication_failure(false, error))?;
        Ok(staged)
    }

    pub(crate) fn publish(self) -> Result<()> {
        crate::store::forget_shared_reads(Some(&self.path));
        fs::hard_link(&self.temporary, &self.path)
            .with_context(|| format!("cannot create {}", self.path.display()))
            .map_err(|error| publication_failure(false, error))?;
        let synced = self
            .path
            .parent()
            .context("replica event path has no parent")
            .and_then(|dir| Ok(File::open(dir)?.sync_all()?));
        let _ = fs::remove_file(&self.temporary);
        crate::feed::ledger_written(&self.path);
        synced.map_err(|error| publication_failure(true, error))
    }

    /// Give the record the permissions the file at its path has now.
    pub(crate) fn with_present_permissions(self) -> Result<Self> {
        let present = fs::metadata(&self.path)?.permissions();
        fs::set_permissions(&self.temporary, present)?;
        Ok(self)
    }

    /// Put the record in place of whatever is at its path.
    pub(crate) fn replace(self) -> Result<()> {
        crate::store::forget_shared_reads(Some(&self.path));
        fs::rename(&self.temporary, &self.path)
            .with_context(|| format!("cannot replace {}", self.path.display()))?;
        let dir = self
            .path
            .parent()
            .context("replica event path has no parent")?;
        Ok(File::open(dir)?.sync_all()?)
    }
}

impl Drop for StagedRecord {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.temporary);
    }
}

fn publication_failure(published: bool, error: anyhow::Error) -> anyhow::Error {
    crate::model::OperationFailure {
        published,
        message: format!("{error:#}"),
    }
    .into()
}

pub(crate) fn observed_authority(store: &Store) -> Result<Option<crate::model::AuthorityObserved>> {
    Ok(
        snapshot(&load_events(store)?, &store.repository_id)?.map(|snapshot| {
            crate::model::AuthorityObserved {
                grant_event_id: snapshot.authority_event_id,
                holder_repository_id: snapshot.authority.holder.map(|holder| holder.repository_id),
            }
        }),
    )
}

pub(crate) fn grant_holder(store: &Store, grant: &str) -> Result<Option<String>> {
    Ok(grant_holders(store)?.remove(grant))
}

pub(crate) fn grant_holders(store: &Store) -> Result<BTreeMap<String, String>> {
    let events = load_events(store)?;
    let Some(initial) = events.first() else {
        return Ok(BTreeMap::new());
    };
    snapshot(&events, &initial.actor.repository_id)?;
    let offer = |offer_id: &str| {
        events.iter().find(|event| matches!(&event.payload, ReplicaPayload::AuthorityOffered { offer_id: held, .. } if held == offer_id))
    };
    Ok(events
        .iter()
        .filter_map(|event| {
            let holder = match &event.payload {
                ReplicaPayload::Initialized | ReplicaPayload::AuthorityAcquired { .. } => {
                    Some(event.actor.repository_id.clone())
                }
                ReplicaPayload::AuthorityReturnConfirmed { offer_id, .. } => {
                    offer(offer_id).map(|offer| offer.actor.repository_id.clone())
                }
                _ => None,
            }?;
            Some((event.event_id.clone(), holder))
        })
        .collect())
}

#[cfg(test)]
mod authority_tests {
    use super::*;

    fn event(id: &str, actor: &ReplicaIdentity, payload: ReplicaPayload) -> ReplicaEvent {
        ReplicaEvent {
            schema: EVENT_SCHEMA.to_string(),
            event_id: id.to_string(),
            project_id: "project".to_string(),
            repository_id: actor.repository_id.clone(),
            actor: actor.clone(),
            recorded_by: "operator".to_string(),
            harness: None,
            session: None,
            session_resolution: None,
            session_resolution_reason: None,
            model: None,
            model_provenance: Default::default(),
            created_at: Utc::now(),
            payload,
        }
    }

    fn store_at(root: &Path) -> Store {
        Store {
            operator_policy_path: None,
            root: root.to_path_buf(),
            repository_id: "origin-id".into(),
            require_declared_actor: false,
            require_declared_actor_sources: Vec::new(),
            review_clearance: Default::default(),
            read_only: false,
        }
    }

    /// Claim: under the held replica-state lock the replica events are read
    /// once, a replica write this process makes under it is seen by the next
    /// read, unrelated stores cannot evict it, and releasing the lock ends it.
    /// Rejects a held read invalidated by another store or retained after its own write.
    #[test]
    fn a_read_under_the_held_lock_sees_this_process_write_and_ends_with_it() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_at(dir.path());
        let origin = ReplicaIdentity {
            name: "origin".into(),
            repository_id: "origin-id".into(),
        };
        let initial = event("", &origin, ReplicaPayload::Initialized);
        let lock = lock(&store).unwrap();
        assert!(load_events(&store).unwrap().is_empty());
        write_local_event(&store, &mut initial.clone()).unwrap();
        assert_eq!(load_events(&store).unwrap().len(), 1, "the write is seen");
        let events_dir = replica_root(&store).join("events");
        let written = json_files(&events_dir).unwrap();
        fs::remove_file(&written[0]).unwrap();
        let other_dir = tempfile::tempdir().unwrap();
        let other = store_at(other_dir.path());
        write_local_event(&other, &mut initial.clone()).unwrap();
        assert_eq!(
            load_events(&store).unwrap().len(),
            1,
            "the read is held while the lock is"
        );
        drop(lock);
        assert!(
            load_events(&store).unwrap().is_empty(),
            "releasing the lock ends the held read"
        );
    }

    #[test]
    fn previous_replica_bundle_reads_without_inventing_model_provenance() {
        let origin = ReplicaIdentity {
            name: "origin".into(),
            repository_id: "origin-id".into(),
        };
        let mut legacy = event("initial", &origin, ReplicaPayload::Initialized);
        legacy.schema = "arc-replica-event/2".into();
        legacy.model = Some("legacy-model#low".into());
        let events = vec![legacy];
        let bundle = ReplicaBundle {
            schema: "arc-replica-bundle/2".into(),
            project_id: "project".into(),
            source_replica_id: origin.repository_id,
            events_sha256: events_digest(&events).unwrap(),
            events,
        };
        let bytes = serde_json::to_vec(&bundle).unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains("model_source"));
        let parsed = parse_bundle(&bytes).unwrap();
        assert_eq!(parsed.events[0].model.as_deref(), Some("legacy-model#low"));
        assert_eq!(parsed.events[0].model_provenance, Default::default());
        assert_eq!(parsed.events[0].session_resolution, None);
        assert_eq!(parsed.events[0].session_resolution_reason, None);
        assert_eq!(BUNDLE_SCHEMA, "arc-replica-bundle/3");
    }

    #[test]
    fn forwarded_grant_and_return_confirmation_cannot_coexist() {
        let origin = ReplicaIdentity {
            name: "origin".into(),
            repository_id: "origin-id".into(),
        };
        let peer = ReplicaIdentity {
            name: "peer".into(),
            repository_id: "peer-id".into(),
        };
        let successor = ReplicaIdentity {
            name: "successor".into(),
            repository_id: "successor-id".into(),
        };
        let events = vec![
            event("initial", &origin, ReplicaPayload::Initialized),
            event(
                "pair-peer",
                &origin,
                ReplicaPayload::Paired { peer: peer.clone() },
            ),
            event(
                "pair-successor",
                &origin,
                ReplicaPayload::Paired {
                    peer: successor.clone(),
                },
            ),
            event(
                "first-offer",
                &origin,
                ReplicaPayload::AuthorityOffered {
                    offer_id: "first-offer".into(),
                    to: peer.clone(),
                    parent_event_id: "initial".into(),
                },
            ),
            event(
                "first-acquire",
                &peer,
                ReplicaPayload::AuthorityAcquired {
                    offer_id: "first-offer".into(),
                },
            ),
            event(
                "request",
                &origin,
                ReplicaPayload::AuthorityReclaimRequested {
                    offer_id: "first-offer".into(),
                    reason: "return needed".into(),
                },
            ),
            event(
                "confirmation",
                &peer,
                ReplicaPayload::AuthorityReturnConfirmed {
                    offer_id: "first-offer".into(),
                    request_id: "request".into(),
                },
            ),
        ];
        assert_eq!(
            snapshot(&events, &origin.repository_id)
                .unwrap()
                .unwrap()
                .authority
                .holder
                .unwrap()
                .name,
            "origin"
        );
        let mut conflicting = events;
        conflicting.push(event(
            "forwarded",
            &peer,
            ReplicaPayload::AuthorityOffered {
                offer_id: "forwarded".into(),
                to: successor,
                parent_event_id: "first-acquire".into(),
            },
        ));
        assert!(snapshot(&conflicting, &origin.repository_id)
            .unwrap_err()
            .to_string()
            .contains("forwarded"));
    }

    #[test]
    fn legacy_reclaim_event_is_refused() {
        let origin = ReplicaIdentity {
            name: "origin".into(),
            repository_id: "origin-id".into(),
        };
        let mut reclaimed = event(
            "old-reclaim",
            &origin,
            ReplicaPayload::AuthorityReclaimed {
                offer_id: "offer".into(),
                reason: "lost".into(),
            },
        );
        reclaimed.schema = "arc-replica-event/1".into();
        assert!(validate_event(&reclaimed)
            .unwrap_err()
            .to_string()
            .contains("legacy authority reclaim"));
    }

    #[test]
    fn authority_offer_with_mismatched_offer_id_is_rejected() {
        let origin = ReplicaIdentity {
            name: "origin".into(),
            repository_id: "origin-id".into(),
        };
        let peer = ReplicaIdentity {
            name: "peer".into(),
            repository_id: "peer-id".into(),
        };
        let events = vec![
            event("initial", &origin, ReplicaPayload::Initialized),
            event(
                "pair-peer",
                &origin,
                ReplicaPayload::Paired { peer: peer.clone() },
            ),
            event(
                "offer-event-1",
                &origin,
                ReplicaPayload::AuthorityOffered {
                    offer_id: "different-offer-id".into(),
                    to: peer,
                    parent_event_id: "initial".into(),
                },
            ),
        ];
        let err = snapshot(&events, &origin.repository_id).unwrap_err();
        assert!(
            err.to_string()
                .contains("authority offer ID does not match its event ID"),
            "unexpected error: {err:#}"
        );
    }

    #[test]
    fn reclaim_request_does_not_leak_across_forwarded_authority_grants() {
        let origin = ReplicaIdentity {
            name: "origin".into(),
            repository_id: "origin-id".into(),
        };
        let peer = ReplicaIdentity {
            name: "peer".into(),
            repository_id: "peer-id".into(),
        };
        let successor = ReplicaIdentity {
            name: "successor".into(),
            repository_id: "successor-id".into(),
        };
        let mut events = vec![
            event("initial", &origin, ReplicaPayload::Initialized),
            event(
                "pair-peer",
                &origin,
                ReplicaPayload::Paired { peer: peer.clone() },
            ),
            event(
                "pair-successor",
                &origin,
                ReplicaPayload::Paired {
                    peer: successor.clone(),
                },
            ),
            event(
                "first-offer",
                &origin,
                ReplicaPayload::AuthorityOffered {
                    offer_id: "first-offer".into(),
                    to: peer.clone(),
                    parent_event_id: "initial".into(),
                },
            ),
            event(
                "first-acquire",
                &peer,
                ReplicaPayload::AuthorityAcquired {
                    offer_id: "first-offer".into(),
                },
            ),
            event(
                "first-reclaim",
                &origin,
                ReplicaPayload::AuthorityReclaimRequested {
                    offer_id: "first-offer".into(),
                    reason: "origin wants authority back".into(),
                },
            ),
        ];

        // While peer still holds the first grant, the reclaim request applies.
        let before_forward = snapshot(&events, &peer.repository_id).unwrap().unwrap();
        assert_eq!(
            before_forward
                .authority
                .reclaim_request
                .as_ref()
                .map(|r| r.offer_id.as_str()),
            Some("first-offer")
        );

        // Once peer forwards authority to successor, the superseded offer's
        // reclaim request must not leak onto the in-flight offer.
        events.push(event(
            "second-offer",
            &peer,
            ReplicaPayload::AuthorityOffered {
                offer_id: "second-offer".into(),
                to: successor.clone(),
                parent_event_id: "first-acquire".into(),
            },
        ));
        let in_flight = snapshot(&events, &successor.repository_id)
            .unwrap()
            .unwrap();
        assert!(in_flight.authority.offer_in_flight.is_some());
        assert!(
            in_flight.authority.reclaim_request.is_none(),
            "stale reclaim leaked onto forwarded offer in flight: {:?}",
            in_flight.authority.reclaim_request
        );

        // Nor may it leak once successor acquires the forwarded grant.
        events.push(event(
            "second-acquire",
            &successor,
            ReplicaPayload::AuthorityAcquired {
                offer_id: "second-offer".into(),
            },
        ));
        let acquired = snapshot(&events, &successor.repository_id)
            .unwrap()
            .unwrap();
        assert_eq!(
            acquired.authority.holder.as_ref().map(|h| h.name.as_str()),
            Some("successor")
        );
        assert!(
            acquired.authority.reclaim_request.is_none(),
            "stale reclaim leaked onto forwarded holder: {:?}",
            acquired.authority.reclaim_request
        );
    }
}
