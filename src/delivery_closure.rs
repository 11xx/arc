//! Shared read-only dependency-closure planner for change-scoped delivery.
//!
//! Ordinary change delivery transports a single change together with the
//! transitive closure of related changes, repository events, Git objects, and
//! retained custody content required to reconstruct and verify that change's
//! history. Explicit full-repository replication remains a distinct scope.

use crate::bundle::{self, BundleObject, ValidatedBundle};
use crate::custody::Content;
use crate::ids;
use crate::model::{Event, Payload, RelationSubject};
use crate::store::Store;
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Scope declared by a change bundle.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DeliveryScope {
    /// Verified transitive dependency closure of the root change.
    #[default]
    ChangeClosure,
    /// Explicit full-repository replication scope carrying all transportable
    /// repository-scoped events alongside the root change.
    FullRepository,
}

impl DeliveryScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ChangeClosure => "change-closure",
            Self::FullRepository => "full-repository",
        }
    }
}

/// Deterministic, read-only inventory of a planned delivery closure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeliveryInventory {
    pub scope: DeliveryScope,
    pub root_change_id: String,
    pub related_change_ids: Vec<String>,
    pub repository_event_ids: Vec<String>,
}

/// Complete planned export payload derived from a single read-only closure pass.
pub struct ExportClosure {
    pub scope: DeliveryScope,
    pub root_change_id: String,
    /// Exported events of the root change (all events, or suffix after `--since`).
    pub root_exported_events: Vec<Value>,
    pub since: Option<bundle::BundlePrefix>,
    pub events_sha256: String,
    pub repository_id: String,
    /// Transitively required related changes in deterministic `change_id` order.
    pub related_changes: Vec<RelatedChangeExport>,
    /// Verified repository-scoped events in ascending `event_id` order.
    pub repository_events: Vec<Value>,
    /// Deterministic dependency inventory for the delivery.
    pub inventory: DeliveryInventory,
}

/// One transitively required related change inside a planned export closure.
pub struct RelatedChangeExport {
    pub change_id: String,
    pub repository_id: String,
    pub events: Vec<Value>,
    pub events_sha256: String,
    /// Subset of the root closure's repository events relevant to this member
    /// so independent member preflight replays cleanly without leaking
    /// unrelated repository events.
    pub repository_events: Vec<Value>,
}

/// Read-only dependency analysis of an incoming bundle for import and
/// acceptance preflight.
#[derive(Debug, Clone)]
pub struct BundleClosureAnalysis {
    pub root_change_id: String,
    pub required_change_ids: BTreeSet<String>,
    pub required_repository_event_ids: BTreeSet<String>,
    pub cited_revisions: BTreeSet<String>,
    pub closure_branches: BTreeSet<String>,
    pub closure_target_branches: BTreeSet<String>,
}

/// Raw repository event paired with its parsed typed payload (if known).
struct RepoRecord {
    event_id: String,
    value: Value,
    typed: Option<Event>,
}

/// Plan a deterministic, read-only export closure for `change_id`.
///
/// Validates closure completeness, acyclicity, rewrite consistency, and
/// transport portability before any bundle, object list, or custody sidecar is
/// staged or published.
pub fn plan_export(
    store: &Store,
    cwd: &Path,
    change_id: &str,
    since: Option<&str>,
    scope: DeliveryScope,
) -> Result<ExportClosure> {
    ids::validate_id_component(change_id)?;
    let (all_change_ids, reservation, root_raw, raw_repo) = store.read_event_cursor(|| {
        let reservation = store.oldest_event_reservation()?;
        let mut root_raw = store.raw_events(change_id)?;
        let mut raw_repo = store.raw_repository_events_unseen(&BTreeSet::new())?;
        if let Some(reserved) = &reservation {
            root_raw.retain(|(id, _)| id < reserved);
            raw_repo.retain(|(id, _)| id < reserved);
            if root_raw.is_empty() {
                bail!("change {change_id} export waits below provisional reservation {reserved}");
            }
        }
        let all_change_ids: BTreeSet<String> = store.list_change_ids()?.into_iter().collect();
        Ok((all_change_ids, reservation, root_raw, raw_repo))
    })?;
    if root_raw.is_empty() {
        bail!("change {change_id:?} has no events");
    }

    let load_change_raw = |cid: &str| -> Result<Vec<(String, Value)>> {
        let mut raw = store.raw_events(cid)?;
        if let Some(reserved) = &reservation {
            raw.retain(|(id, _)| id < reserved);
        }
        Ok(raw)
    };

    let (root_all_events, root_typed, root_repo_id) = validate_change_raw(change_id, root_raw)?;

    // Build parsed repository records, dropping ledger-local budget suspensions
    // and unfinished landing preparations from every export scope.
    let finished_landings: BTreeSet<String> = raw_repo
        .iter()
        .filter(|(_, value)| {
            matches!(
                value["event_type"].as_str(),
                Some("landing-completed" | "landing-abandoned")
            )
        })
        .filter_map(|(_, value)| value["attempt"].as_str().map(str::to_string))
        .collect();

    let mut repo_records: Vec<RepoRecord> = Vec::with_capacity(raw_repo.len());
    for (event_id, value) in raw_repo {
        let kind = value["event_type"].as_str();
        if matches!(
            kind,
            Some("gate-budgets-suspended" | "gate-budgets-resumed")
        ) {
            continue;
        }
        if kind == Some("landing-prepared")
            && !value["attempt"]
                .as_str()
                .is_some_and(|attempt| finished_landings.contains(attempt))
        {
            continue;
        }
        let typed = bundle::parse_typed_event(&value)?;
        repo_records.push(RepoRecord {
            event_id,
            value,
            typed,
        });
    }
    repo_records.sort_by(|a, b| a.event_id.cmp(&b.event_id));

    let mut change_raw_map: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    let mut change_typed_map: BTreeMap<String, Vec<Event>> = BTreeMap::new();
    let mut change_origin_map: BTreeMap<String, String> = BTreeMap::new();
    change_raw_map.insert(change_id.to_string(), root_all_events.clone());
    change_typed_map.insert(change_id.to_string(), root_typed);
    change_origin_map.insert(change_id.to_string(), root_repo_id.clone());

    let mut held_history_cache: Option<Vec<Event>> = None;
    let closure_result = compute_closure(
        cwd,
        change_id,
        scope,
        &repo_records,
        &mut change_raw_map,
        &mut change_typed_map,
        &mut change_origin_map,
        &|cid| {
            if !all_change_ids.contains(cid) {
                return Ok(None);
            }
            let raw = load_change_raw(cid)?;
            if raw.is_empty() {
                return Ok(None);
            }
            Ok(Some(validate_change_raw(cid, raw)?))
        },
        &mut || {
            if held_history_cache.is_none() {
                held_history_cache = Some(crate::forge_round_trip::held_events(store)?);
            }
            Ok(held_history_cache.as_deref().unwrap_or(&[]).to_vec())
        },
        true,
    )?;

    // Validate portability of every included repository event (e.g. cost facts
    // and run bindings) and rewrite consistency of the selected closure.
    let included_repo_records: Vec<&RepoRecord> = repo_records
        .iter()
        .filter(|rec| {
            closure_result
                .included_repo_ids
                .contains(rec.event_id.as_str())
        })
        .collect();
    for rec in &included_repo_records {
        if matches!(
            rec.value["event_type"].as_str(),
            Some("cost-facts-retained" | "run-bound")
        ) {
            bundle::parse_typed_event(&rec.value)?;
        }
    }

    let included_typed_repo: Vec<&Event> = included_repo_records
        .iter()
        .filter_map(|rec| rec.typed.as_ref())
        .collect();
    if let Err(error) = crate::rewrite::validate_recorded(included_typed_repo.iter().copied()) {
        return Err(crate::rewrite::format_rewrite_error(
            error,
            Some(cwd),
            Some(store),
            &BTreeSet::new(),
        ))
        .context(format!(
            "cannot export {change_id}: required rewrite dependencies contradict or form a cycle"
        ));
    }

    let repository_events: Vec<Value> = included_repo_records
        .iter()
        .map(|rec| rec.value.clone())
        .collect();

    let history_sha256 = bundle::checksum(&root_all_events)?;
    let (root_exported_events, since_prefix) = match since {
        None => (root_all_events.clone(), None),
        Some(prefix_sha256) => {
            let (prefix_event_count, suffix) =
                if prefix_sha256 == history_sha256 && !repository_events.is_empty() {
                    (root_all_events.len(), Vec::new())
                } else {
                    bundle::split_at_prefix(&root_all_events, prefix_sha256)?
                };
            (
                suffix,
                Some(bundle::BundlePrefix {
                    sha256: prefix_sha256.to_string(),
                    event_count: prefix_event_count,
                }),
            )
        }
    };

    let related_ids: Vec<String> = closure_result
        .changes
        .iter()
        .filter(|cid| cid.as_str() != change_id)
        .cloned()
        .collect();

    // Give each related change the exact subset of the root closure's
    // repository events relevant to its own history so independent member
    // preflight during import has everything it needs and nothing unrelated.
    let mut related_changes = Vec::with_capacity(related_ids.len());
    for related_id in &related_ids {
        let events = change_raw_map
            .get(related_id)
            .cloned()
            .with_context(|| format!("missing loaded events for related change {related_id}"))?;
        let origin = change_origin_map
            .get(related_id)
            .cloned()
            .with_context(|| format!("missing origin for related change {related_id}"))?;
        let sha256 = bundle::checksum(&events)?;
        let member_repo_ids = select_member_repository_ids(
            cwd,
            related_id,
            &events,
            change_typed_map
                .get(related_id)
                .map(Vec::as_slice)
                .unwrap_or(&[]),
            &included_repo_records,
        );
        let member_repo_events: Vec<Value> = included_repo_records
            .iter()
            .filter(|rec| member_repo_ids.contains(&rec.event_id))
            .map(|rec| rec.value.clone())
            .collect();
        related_changes.push(RelatedChangeExport {
            change_id: related_id.clone(),
            repository_id: origin,
            events,
            events_sha256: sha256,
            repository_events: member_repo_events,
        });
    }

    let inventory = DeliveryInventory {
        scope,
        root_change_id: change_id.to_string(),
        related_change_ids: related_ids,
        repository_event_ids: included_repo_records
            .iter()
            .map(|rec| rec.event_id.clone())
            .collect(),
    };

    Ok(ExportClosure {
        scope,
        root_change_id: change_id.to_string(),
        root_exported_events,
        since: since_prefix,
        events_sha256: history_sha256,
        repository_id: root_repo_id,
        related_changes,
        repository_events,
        inventory,
    })
}

/// Compute the deterministic, deduplicated Git object list for a planned export
/// closure (covering root exported events, related changes, and closure
/// repository events).
pub fn closure_objects(cwd: &Path, closure: &ExportClosure) -> Result<Vec<BundleObject>> {
    let mut objects: BTreeSet<BundleObject> = bundle::exported_objects(
        cwd,
        &closure.root_change_id,
        &closure.root_exported_events,
        &closure.repository_events,
    )?
    .into_iter()
    .collect();
    for related in &closure.related_changes {
        objects.extend(bundle::exported_objects(
            cwd,
            &related.change_id,
            &related.events,
            &related.repository_events,
        )?);
    }
    Ok(objects.into_iter().collect())
}

/// Compute the retained custody content set referenced by a planned export
/// closure.
pub fn closure_custody(closure: &ExportClosure) -> Result<BTreeSet<Content>> {
    let mut events = Vec::new();
    for value in closure
        .root_exported_events
        .iter()
        .chain(&closure.repository_events)
    {
        if let Some(typed) = bundle::parse_typed_event(value)? {
            events.push(typed);
        }
    }
    for related in &closure.related_changes {
        for value in related.events.iter().chain(&related.repository_events) {
            if let Some(typed) = bundle::parse_typed_event(value)? {
                events.push(typed);
            }
        }
    }
    Ok(crate::custody::referenced(
        events.iter().map(|event| &event.payload),
    ))
}

/// Compute the retained custody content set referenced by a parsed bundle.
pub fn bundle_custody(validated: &ValidatedBundle) -> BTreeSet<Content> {
    let mut repository: Vec<Event> = validated
        .bundle
        .repository_events
        .iter()
        .filter_map(|value| bundle::parse_typed_event(value).ok().flatten())
        .collect();
    repository.extend(
        validated
            .bundle
            .related_events()
            .expect("validated related histories"),
    );
    crate::custody::referenced(
        validated
            .events
            .iter()
            .filter_map(|event| event.typed.as_ref())
            .chain(&repository)
            .map(|event| &event.payload),
    )
}

/// Analyze an incoming validated bundle against the local store (read-only) to
/// establish its exact dependency closure and enforce fail-closed acyclicity
/// and completeness before authorization or publication.
pub fn analyze_bundle(
    cwd: &Path,
    store: Option<&Store>,
    validated: &ValidatedBundle,
) -> Result<BundleClosureAnalysis> {
    let root_id = validated.bundle.change_id.as_str();
    let strict_completeness = validated.bundle.delivery_scope == Some(DeliveryScope::ChangeClosure);

    // Combine change events from the bundle (root + related_changes) with any
    // already-held events in the local store so delta bundles and incremental
    // deliveries resolve against the exact combined history.
    let mut change_raw_map: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    let mut change_typed_map: BTreeMap<String, Vec<Event>> = BTreeMap::new();
    let mut change_origin_map: BTreeMap<String, String> = BTreeMap::new();

    let held_change_ids: BTreeSet<String> = match store {
        Some(store) => store.list_change_ids()?.into_iter().collect(),
        None => BTreeSet::new(),
    };

    let merge_change = |cid: &str,
                        bundle_values: &[Value],
                        raw_map: &mut BTreeMap<String, Vec<Value>>,
                        typed_map: &mut BTreeMap<String, Vec<Event>>,
                        origin_map: &mut BTreeMap<String, String>|
     -> Result<()> {
        let mut by_id: BTreeMap<String, Value> = BTreeMap::new();
        if let Some(store) = store {
            if held_change_ids.contains(cid) {
                for (id, value) in store.raw_events(cid)? {
                    by_id.insert(id, value);
                }
            }
        }
        for value in bundle_values {
            if let Some(id) = bundle::event_id(value) {
                by_id.insert(id.to_string(), value.clone());
            }
        }
        let values: Vec<Value> = by_id.into_values().collect();
        let mut typed = Vec::with_capacity(values.len());
        let mut origin = String::new();
        for value in &values {
            if origin.is_empty() && value["event_type"] == "change-opened" {
                origin = value["repository_id"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
            }
            if let Some(event) = bundle::parse_typed_event(value)? {
                typed.push(event);
            }
        }
        raw_map.insert(cid.to_string(), values);
        typed_map.insert(cid.to_string(), typed);
        origin_map.insert(cid.to_string(), origin);
        Ok(())
    };

    merge_change(
        root_id,
        &validated.bundle.events,
        &mut change_raw_map,
        &mut change_typed_map,
        &mut change_origin_map,
    )?;
    for related in &validated.bundle.related_changes {
        merge_change(
            &related.change_id,
            &related.events,
            &mut change_raw_map,
            &mut change_typed_map,
            &mut change_origin_map,
        )?;
    }

    // Build combined repository event pool (bundle + related_changes + local store)
    // so closure computation sees transitive chains crossing held and incoming
    // events alike.
    let mut repo_by_id: BTreeMap<String, Value> = BTreeMap::new();
    if let Some(store) = store {
        for (id, value) in store.raw_repository_events_unseen(&BTreeSet::new())? {
            repo_by_id.insert(id, value);
        }
    }
    for value in validated.bundle.repository_events.iter().chain(
        validated
            .bundle
            .related_changes
            .iter()
            .flat_map(|r| r.repository_events.iter()),
    ) {
        if let Some(id) = bundle::event_id(value) {
            repo_by_id
                .entry(id.to_string())
                .or_insert_with(|| value.clone());
        }
    }

    let mut repo_records = Vec::with_capacity(repo_by_id.len());
    for (event_id, value) in repo_by_id {
        let typed = bundle::parse_typed_event(&value)?;
        repo_records.push(RepoRecord {
            event_id,
            value,
            typed,
        });
    }

    let mut held_history_cache: Option<Vec<Event>> = None;
    let initial_bundle_events: Vec<Event> = change_typed_map
        .values()
        .flat_map(|events| events.iter().cloned())
        .collect();
    let closure = compute_closure(
        cwd,
        root_id,
        DeliveryScope::ChangeClosure,
        &repo_records,
        &mut change_raw_map,
        &mut change_typed_map,
        &mut change_origin_map,
        &|cid| {
            let Some(store) = store else {
                return Ok(None);
            };
            if !held_change_ids.contains(cid) {
                return Ok(None);
            }
            let raw = store.raw_events(cid)?;
            if raw.is_empty() {
                return Ok(None);
            }
            Ok(Some(validate_change_raw(cid, raw)?))
        },
        &mut || {
            if held_history_cache.is_none() {
                let mut combined = store
                    .map(crate::forge_round_trip::held_events)
                    .transpose()?
                    .unwrap_or_default();
                combined.extend(initial_bundle_events.iter().cloned());
                for rec in &repo_records {
                    if let Some(ev) = &rec.typed {
                        combined.push(ev.clone());
                    }
                }
                combined.sort_by(|a, b| a.event_id.cmp(&b.event_id));
                combined.dedup_by(|a, b| a.event_id == b.event_id);
                held_history_cache = Some(combined);
            }
            Ok(held_history_cache.as_deref().unwrap_or(&[]).to_vec())
        },
        strict_completeness,
    )?;

    Ok(BundleClosureAnalysis {
        root_change_id: root_id.to_string(),
        required_change_ids: closure.changes,
        required_repository_event_ids: closure.included_repo_ids,
        cited_revisions: closure.cited_revisions,
        closure_branches: closure.closure_branches,
        closure_target_branches: closure.closure_target_branches,
    })
}

struct ComputedClosure {
    changes: BTreeSet<String>,
    included_repo_ids: BTreeSet<String>,
    cited_revisions: BTreeSet<String>,
    closure_branches: BTreeSet<String>,
    closure_target_branches: BTreeSet<String>,
}

type LoadedChange = (Vec<Value>, Vec<Event>, String);

/// Core shared fixed-point closure algorithm used identically by export and
/// import/acceptance preflight.
#[allow(clippy::too_many_arguments)]
fn compute_closure(
    cwd: &Path,
    root_change_id: &str,
    scope: DeliveryScope,
    repo_records: &[RepoRecord],
    change_raw_map: &mut BTreeMap<String, Vec<Value>>,
    change_typed_map: &mut BTreeMap<String, Vec<Event>>,
    change_origin_map: &mut BTreeMap<String, String>,
    load_change: &dyn Fn(&str) -> Result<Option<LoadedChange>>,
    load_all_events: &mut dyn FnMut() -> Result<Vec<Event>>,
    strict_completeness: bool,
) -> Result<ComputedClosure> {
    let mut changes: BTreeSet<String> = BTreeSet::from([root_change_id.to_string()]);
    let mut included_repo_ids: BTreeSet<String> = BTreeSet::new();
    let mut included_candidates: BTreeSet<String> = BTreeSet::new();
    let mut included_dispatches: BTreeSet<String> = BTreeSet::new();
    let mut included_sessions: BTreeSet<(String, String)> = BTreeSet::new();
    let mut included_landings: BTreeSet<String> = BTreeSet::new();
    let mut included_review_passes: BTreeSet<String> = BTreeSet::new();
    let mut cited_revisions: BTreeSet<String> = BTreeSet::new();
    let mut closure_branches: BTreeSet<String> = BTreeSet::new();
    let mut closure_target_branches: BTreeSet<String> = BTreeSet::new();
    let mut closure_event_ids: BTreeSet<String> = BTreeSet::new();
    let mut required_repo_event_refs: BTreeMap<String, (String, &'static str)> = BTreeMap::new();
    let mut required_candidate_refs: BTreeMap<String, String> = BTreeMap::new();
    let mut required_change_refs: BTreeMap<String, String> = BTreeMap::new();
    let mut superseded_by_edges: BTreeMap<String, (String, String)> = BTreeMap::new();
    let mut candidate_dag_edges: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();

    let repo_by_id: BTreeMap<&str, &RepoRecord> = repo_records
        .iter()
        .map(|rec| (rec.event_id.as_str(), rec))
        .collect();
    let has_any_rewrites = repo_records.iter().any(|rec| {
        matches!(
            rec.typed.as_ref().map(|e| &e.payload),
            Some(Payload::HistoryRewritten { .. })
        )
    });

    let mut processed_changes: BTreeSet<String> = BTreeSet::new();
    let mut processed_repo_events: BTreeSet<String> = BTreeSet::new();
    let mut expanded_rewrite_parents: BTreeSet<String> = BTreeSet::new();

    // Seed explicit full-repository scope with all non-baseline transportable
    // repository events up front; baselines still follow explicit citations.
    if scope == DeliveryScope::FullRepository {
        for rec in repo_records {
            if rec.value["event_type"] != "gate-baseline-recorded" {
                included_repo_ids.insert(rec.event_id.clone());
            }
        }
    }

    loop {
        let mut changed = false;

        // 1. Expand every newly added change in the closure.
        let pending_changes: Vec<String> = changes
            .iter()
            .filter(|cid| !processed_changes.contains(*cid))
            .cloned()
            .collect();
        for cid in pending_changes {
            processed_changes.insert(cid.clone());
            if !change_raw_map.contains_key(&cid) {
                if let Some((raw, typed, origin)) = load_change(&cid)? {
                    change_raw_map.insert(cid.clone(), raw);
                    change_typed_map.insert(cid.clone(), typed);
                    change_origin_map.insert(cid.clone(), origin);
                } else {
                    continue;
                }
            }

            let raw_values = change_raw_map.get(&cid).cloned().unwrap_or_default();
            let typed_events = change_typed_map.get(&cid).cloned().unwrap_or_default();

            for value in &raw_values {
                if let Some(id) = bundle::event_id(value) {
                    closure_event_ids.insert(id.to_string());
                }
                bundle::collect_cited_revisions(value, &mut cited_revisions);
                collect_event_branches(value, &mut closure_branches, &mut closure_target_branches);
            }

            for event in &typed_events {
                if let (Some(harness), Some(session)) =
                    (event.harness.as_deref(), event.session.as_deref())
                {
                    if included_sessions.insert((harness.to_string(), session.to_string())) {
                        changed = true;
                    }
                }
                if let Some(subject) = event.on_behalf_of.as_deref() {
                    if let Some((h, s)) = parse_session_subject(subject) {
                        if included_sessions.insert((h, s)) {
                            changed = true;
                        }
                    }
                }

                match &event.payload {
                    Payload::ChangeOpened {
                        branch,
                        target_branch,
                        ..
                    } => {
                        closure_branches.insert(normalize_branch(branch));
                        closure_target_branches.insert(normalize_branch(target_branch));
                    }
                    Payload::ChangeClosed {
                        superseded_by: Some(successor),
                        ..
                    } => {
                        superseded_by_edges
                            .insert(cid.clone(), (successor.clone(), event.event_id.clone()));
                        required_change_refs
                            .entry(successor.clone())
                            .or_insert_with(|| event.event_id.clone());
                        if changes.insert(successor.clone()) {
                            changed = true;
                        }
                    }
                    Payload::PatchsetAdded {
                        base,
                        head,
                        candidate,
                        ..
                    } => {
                        if has_any_rewrites {
                            collect_local_range_commits(cwd, base, head, &mut cited_revisions);
                        }
                        if let Some(cand) = candidate {
                            if included_candidates.insert(cand.candidate_id.clone()) {
                                changed = true;
                            }
                            required_candidate_refs
                                .entry(cand.candidate_id.clone())
                                .or_insert_with(|| event.event_id.clone());
                            if included_repo_ids.insert(cand.selection.clone()) {
                                changed = true;
                            }
                            required_repo_event_refs
                                .entry(cand.selection.clone())
                                .or_insert_with(|| (event.event_id.clone(), "candidate-selected"));
                        }
                    }
                    Payload::VerificationBaseReused { witness, .. } => {
                        if included_repo_ids.insert(witness.baseline_event_id.clone()) {
                            changed = true;
                        }
                        required_repo_event_refs
                            .entry(witness.baseline_event_id.clone())
                            .or_insert_with(|| (event.event_id.clone(), "gate-baseline-recorded"));
                    }
                    Payload::ContextDeclared {
                        disclosure: Some(disclosure),
                        ..
                    } => {
                        for selected in &disclosure.selected {
                            if let crate::forge_round_trip::DisclosureSource::Ledger(src) =
                                &selected.source
                            {
                                if src.change_id == Store::REPOSITORY_SCOPE {
                                    if included_repo_ids.insert(src.event.clone()) {
                                        changed = true;
                                    }
                                    required_repo_event_refs
                                        .entry(src.event.clone())
                                        .or_insert_with(|| {
                                            (event.event_id.clone(), "repository disclosure source")
                                        });
                                }
                            }
                        }
                    }
                    _ => {}
                }

                for source_change in crate::forge_round_trip::source_changes(&event.payload) {
                    required_change_refs
                        .entry(source_change.clone())
                        .or_insert_with(|| event.event_id.clone());
                    if changes.insert(source_change) {
                        changed = true;
                    }
                }
                if crate::forge_round_trip::has_predecessor(&event.payload) {
                    let history = load_all_events()?;
                    for pred in
                        crate::forge_round_trip::predecessor_changes(&event.payload, &history)
                    {
                        required_change_refs
                            .entry(pred.clone())
                            .or_insert_with(|| event.event_id.clone());
                        if changes.insert(pred) {
                            changed = true;
                        }
                    }
                }
            }
        }

        // 2. Scan repository events for any record entering the closure.
        for rec in repo_records {
            if included_repo_ids.contains(&rec.event_id) {
                continue;
            }
            let Some(event) = &rec.typed else {
                continue;
            };
            let should_include = match &event.payload {
                Payload::GateBudgetsSuspended { .. } | Payload::GateBudgetsResumed { .. } => false,
                Payload::GateBaselineRecorded { .. } => false, // pulled by exact event_id only
                Payload::LandingCompleted { members, .. } => {
                    members.iter().any(|m| changes.contains(&m.change_id))
                }
                Payload::LandingPrepared {
                    attempt, members, ..
                } => {
                    included_landings.contains(attempt)
                        || members.iter().any(|m| changes.contains(&m.change_id))
                }
                Payload::LandingAbandoned { attempt, .. } => included_landings.contains(attempt),
                Payload::LandsWithDeclared { changes: pair }
                | Payload::LandsWithWithdrawn { changes: pair, .. } => {
                    pair.iter().any(|c| changes.contains(c))
                }
                Payload::CrossRepoLandsWithDeclared { local_change, .. }
                | Payload::CrossRepoLandsWithWithdrawn { local_change, .. } => {
                    changes.contains(local_change)
                }
                Payload::CandidateRegistered {
                    candidate_id,
                    brief,
                    ..
                } => {
                    included_candidates.contains(candidate_id) || changes.contains(&brief.change_id)
                }
                Payload::CandidateJudged { candidate_id, .. }
                | Payload::CandidateRetired { candidate_id }
                | Payload::CandidateEvidenceReceived { candidate_id, .. }
                | Payload::CandidateVerified { candidate_id, .. } => {
                    included_candidates.contains(candidate_id)
                }
                Payload::CandidateSelected {
                    candidate_id,
                    destination,
                    ..
                }
                | Payload::CandidatePromoted {
                    candidate_id,
                    destination,
                    ..
                } => changes.contains(destination) || included_candidates.contains(candidate_id),
                Payload::ContextRead { subject, .. }
                | Payload::ContextDeclared { subject, .. }
                | Payload::ContextCaptureReported { subject, .. } => match subject {
                    RelationSubject::Change { change_id } => changes.contains(change_id),
                    RelationSubject::Candidate { candidate_id } => {
                        included_candidates.contains(candidate_id)
                    }
                },
                Payload::RunDispatched { change, .. } => {
                    change.as_deref().is_some_and(|c| changes.contains(c))
                }
                Payload::RunBound {
                    dispatch_event_id, ..
                }
                | Payload::RunEnded {
                    dispatch_event_id, ..
                } => included_dispatches.contains(dispatch_event_id),
                Payload::CostFactsRetained {
                    executor_harness,
                    executor_session,
                    ..
                } => included_sessions
                    .contains(&(executor_harness.clone(), executor_session.clone())),
                Payload::ReviewPassOpened { members, .. } => members.iter().any(|m| {
                    m.rsplit_once(':')
                        .map(|(cid, _)| cid)
                        .is_some_and(|cid| changes.contains(cid))
                }),
                Payload::ReviewPassCompleted { pass_id, .. }
                | Payload::ReviewPassAbandoned { pass_id, .. } => {
                    included_review_passes.contains(pass_id)
                }
                Payload::CheckpointRecorded {
                    changes: cp_changes,
                    revision,
                    ..
                } => {
                    cp_changes.iter().any(|c| changes.contains(&c.change_id))
                        || revision_matches_set(revision, &cited_revisions)
                }
                Payload::PublicationVerified {
                    target, revision, ..
                } => {
                    closure_target_branches.contains(&normalize_branch(target))
                        && revision_matches_set(revision, &cited_revisions)
                }
                Payload::HistoryRewritten {
                    mapping,
                    refs,
                    retained,
                    ..
                } => rewrite_touches_closure(
                    mapping,
                    refs,
                    retained,
                    &changes,
                    &closure_branches,
                    &closure_target_branches,
                    &cited_revisions,
                    &closure_event_ids,
                ),
                Payload::HistoryRewriteWithdrawn {
                    rewrite_event_id, ..
                } => included_repo_ids.contains(rewrite_event_id),
                _ => false,
            };
            if should_include {
                included_repo_ids.insert(rec.event_id.clone());
                changed = true;
            }
        }

        // 3. Expand every newly included repository event for transitive edges.
        let pending_repo: Vec<String> = included_repo_ids
            .iter()
            .filter(|id| !processed_repo_events.contains(*id))
            .cloned()
            .collect();
        for event_id in pending_repo {
            processed_repo_events.insert(event_id.clone());
            let Some(rec) = repo_by_id.get(event_id.as_str()) else {
                continue;
            };
            closure_event_ids.insert(rec.event_id.clone());
            let Some(event) = &rec.typed else {
                continue;
            };
            if !matches!(
                event.payload,
                Payload::HistoryRewritten { .. } | Payload::HistoryRewriteWithdrawn { .. }
            ) {
                bundle::collect_cited_revisions(&rec.value, &mut cited_revisions);
            }

            match &event.payload {
                Payload::LandingPrepared {
                    attempt, parent, ..
                } => {
                    if included_landings.insert(attempt.clone()) {
                        changed = true;
                    }
                    if let Some(parent) = parent {
                        if included_landings.insert(parent.clone()) {
                            changed = true;
                        }
                    }
                }
                Payload::LandingCompleted { attempt, .. }
                | Payload::LandingAbandoned { attempt, .. } => {
                    if included_landings.insert(attempt.clone()) {
                        changed = true;
                    }
                }
                Payload::CandidateRegistered {
                    candidate_id,
                    brief,
                    parents,
                    adopts,
                    ..
                } => {
                    if included_candidates.insert(candidate_id.clone()) {
                        changed = true;
                    }
                    if changes.insert(brief.change_id.clone()) {
                        changed = true;
                    }
                    let edges = candidate_dag_edges.entry(candidate_id.clone()).or_default();
                    for dep in parents.iter().chain(adopts) {
                        edges.push((dep.clone(), event.event_id.clone()));
                        required_candidate_refs
                            .entry(dep.clone())
                            .or_insert_with(|| event.event_id.clone());
                        if included_candidates.insert(dep.clone()) {
                            changed = true;
                        }
                    }
                }
                Payload::CandidateVerified { candidate_id, .. }
                | Payload::CandidateJudged { candidate_id, .. }
                | Payload::CandidateRetired { candidate_id }
                | Payload::CandidateEvidenceReceived { candidate_id, .. } => {
                    required_candidate_refs
                        .entry(candidate_id.clone())
                        .or_insert_with(|| event.event_id.clone());
                    if included_candidates.insert(candidate_id.clone()) {
                        changed = true;
                    }
                }
                Payload::CandidateSelected {
                    candidate_id,
                    destination,
                    evaluations,
                    reads,
                    supersedes,
                    ..
                } => {
                    if changes.insert(destination.clone()) {
                        changed = true;
                    }
                    required_candidate_refs
                        .entry(candidate_id.clone())
                        .or_insert_with(|| event.event_id.clone());
                    if included_candidates.insert(candidate_id.clone()) {
                        changed = true;
                    }
                    for eval in evaluations {
                        required_candidate_refs
                            .entry(eval.candidate_id.clone())
                            .or_insert_with(|| event.event_id.clone());
                        if included_candidates.insert(eval.candidate_id.clone()) {
                            changed = true;
                        }
                        required_repo_event_refs
                            .entry(eval.event_id.clone())
                            .or_insert_with(|| (event.event_id.clone(), "candidate-verified"));
                        if included_repo_ids.insert(eval.event_id.clone()) {
                            changed = true;
                        }
                    }
                    for read in reads {
                        required_candidate_refs
                            .entry(read.candidate_id.clone())
                            .or_insert_with(|| event.event_id.clone());
                        if included_candidates.insert(read.candidate_id.clone()) {
                            changed = true;
                        }
                        required_repo_event_refs
                            .entry(read.event_id.clone())
                            .or_insert_with(|| (event.event_id.clone(), "context-read"));
                        if included_repo_ids.insert(read.event_id.clone()) {
                            changed = true;
                        }
                    }
                    if let Some(superseded) = supersedes {
                        required_repo_event_refs
                            .entry(superseded.clone())
                            .or_insert_with(|| (event.event_id.clone(), "candidate-selected"));
                        if included_repo_ids.insert(superseded.clone()) {
                            changed = true;
                        }
                    }
                }
                Payload::CandidatePromoted {
                    selection,
                    candidate_id,
                    destination,
                    ..
                } => {
                    if changes.insert(destination.clone()) {
                        changed = true;
                    }
                    required_candidate_refs
                        .entry(candidate_id.clone())
                        .or_insert_with(|| event.event_id.clone());
                    if included_candidates.insert(candidate_id.clone()) {
                        changed = true;
                    }
                    required_repo_event_refs
                        .entry(selection.clone())
                        .or_insert_with(|| (event.event_id.clone(), "candidate-selected"));
                    if included_repo_ids.insert(selection.clone()) {
                        changed = true;
                    }
                }
                Payload::ContextDeclared {
                    subject,
                    disclosure,
                    ..
                } => {
                    match subject {
                        RelationSubject::Change { change_id } => {
                            if changes.insert(change_id.clone()) {
                                changed = true;
                            }
                        }
                        RelationSubject::Candidate { candidate_id } => {
                            required_candidate_refs
                                .entry(candidate_id.clone())
                                .or_insert_with(|| event.event_id.clone());
                            if included_candidates.insert(candidate_id.clone()) {
                                changed = true;
                            }
                        }
                    }
                    if let Some(disclosure) = disclosure {
                        for selected in &disclosure.selected {
                            if let crate::forge_round_trip::DisclosureSource::Ledger(src) =
                                &selected.source
                            {
                                if src.change_id == Store::REPOSITORY_SCOPE
                                    && included_repo_ids.insert(src.event.clone())
                                {
                                    changed = true;
                                }
                            }
                        }
                    }
                    for source_change in crate::forge_round_trip::source_changes(&event.payload) {
                        if changes.insert(source_change) {
                            changed = true;
                        }
                    }
                    if crate::forge_round_trip::has_predecessor(&event.payload) {
                        let history = load_all_events()?;
                        for pred in
                            crate::forge_round_trip::predecessor_changes(&event.payload, &history)
                        {
                            if changes.insert(pred) {
                                changed = true;
                            }
                        }
                    }
                }
                Payload::ContextRead { subject, .. }
                | Payload::ContextCaptureReported { subject, .. } => match subject {
                    RelationSubject::Change { change_id } => {
                        if changes.insert(change_id.clone()) {
                            changed = true;
                        }
                    }
                    RelationSubject::Candidate { candidate_id } => {
                        required_candidate_refs
                            .entry(candidate_id.clone())
                            .or_insert_with(|| event.event_id.clone());
                        if included_candidates.insert(candidate_id.clone()) {
                            changed = true;
                        }
                    }
                },
                Payload::RunDispatched { .. } => {
                    if included_dispatches.insert(event.event_id.clone()) {
                        changed = true;
                    }
                }
                Payload::RunBound {
                    dispatch_event_id,
                    executor_harness,
                    executor_session,
                    forked_from,
                    parent_session,
                    ..
                } => {
                    if included_dispatches.insert(dispatch_event_id.clone()) {
                        changed = true;
                    }
                    if included_sessions
                        .insert((executor_harness.clone(), executor_session.clone()))
                    {
                        changed = true;
                    }
                    if let Some(forked) = forked_from {
                        if included_sessions.insert((executor_harness.clone(), forked.clone())) {
                            changed = true;
                        }
                    }
                    if let Some(parent) = parent_session {
                        if included_sessions.insert((executor_harness.clone(), parent.clone())) {
                            changed = true;
                        }
                    }
                }
                Payload::RunEnded {
                    dispatch_event_id, ..
                } => {
                    if included_dispatches.insert(dispatch_event_id.clone()) {
                        changed = true;
                    }
                }
                Payload::CostFactsRetained {
                    executor_harness,
                    executor_session,
                    facts,
                } => {
                    if let Some(lineage) = &facts.lineage {
                        if let Some(parent) = &lineage.parent {
                            if included_sessions.insert((executor_harness.clone(), parent.clone()))
                            {
                                changed = true;
                            }
                        }
                        if let Some(forked) = &lineage.forked_from {
                            if included_sessions.insert((executor_harness.clone(), forked.clone()))
                            {
                                changed = true;
                            }
                        }
                        for child in &lineage.children {
                            if included_sessions
                                .insert((child.harness.clone(), child.session.clone()))
                            {
                                changed = true;
                            }
                        }
                        for native in &lineage.native_children {
                            let composite = format!("{executor_session}::{}", native.agent);
                            if included_sessions.insert((executor_harness.clone(), composite)) {
                                changed = true;
                            }
                        }
                    }
                }
                Payload::ReviewPassOpened { pass_id, .. } => {
                    if included_review_passes.insert(pass_id.clone()) {
                        changed = true;
                    }
                }
                Payload::HistoryRewritten { mapping, refs, .. } => {
                    for (old, new) in mapping {
                        if cited_revisions.insert(crate::rewrite::canonical_revision(old)) {
                            changed = true;
                        }
                        if let Some(new) = new {
                            if cited_revisions.insert(crate::rewrite::canonical_revision(new)) {
                                changed = true;
                            }
                        }
                    }
                    for moved in refs.values() {
                        if cited_revisions.insert(crate::rewrite::canonical_revision(&moved.old)) {
                            changed = true;
                        }
                        if cited_revisions.insert(crate::rewrite::canonical_revision(&moved.new)) {
                            changed = true;
                        }
                    }
                    if expanded_rewrite_parents.insert(event.event_id.clone()) {
                        // Follow parent-carry chains so signature-only and
                        // role-addition approval carry stays complete across
                        // stacked single-commit rewrite maps.
                        for (old, new) in mapping {
                            let Some(new) = new.as_deref() else {
                                continue;
                            };
                            if !crate::gitio::held_commit(cwd, old).unwrap_or(false)
                                || !crate::gitio::held_commit(cwd, new).unwrap_or(false)
                            {
                                continue;
                            }
                            let (Ok(before), Ok(after)) = (
                                crate::gitio::read_commit(cwd, old),
                                crate::gitio::read_commit(cwd, new),
                            ) else {
                                continue;
                            };
                            for (p_old, p_new) in before.parents.iter().zip(&after.parents) {
                                if p_old != p_new {
                                    if cited_revisions
                                        .insert(crate::rewrite::canonical_revision(p_old))
                                    {
                                        changed = true;
                                    }
                                    if cited_revisions
                                        .insert(crate::rewrite::canonical_revision(p_new))
                                    {
                                        changed = true;
                                    }
                                }
                            }
                        }
                    }
                }
                Payload::HistoryRewriteWithdrawn {
                    rewrite_event_id, ..
                } => {
                    required_repo_event_refs
                        .entry(rewrite_event_id.clone())
                        .or_insert_with(|| (event.event_id.clone(), "history-rewritten"));
                    if included_repo_ids.insert(rewrite_event_id.clone()) {
                        changed = true;
                    }
                }
                _ => {}
            }
        }

        if !changed {
            break;
        }
    }

    // Check for dependency cycles (always fail-closed, on both scoped and
    // legacy bundles).
    let superseded_graph: BTreeMap<String, BTreeMap<String, String>> = superseded_by_edges
        .into_iter()
        .map(|(from, (to, ev))| (from, BTreeMap::from([(to, ev)])))
        .collect();
    detect_change_graph_cycles(root_change_id, "superseded-by", &superseded_graph)?;
    detect_candidate_cycles(root_change_id, &candidate_dag_edges)?;

    // Check completeness of explicitly referenced repository events and
    // candidates when enforcing strict closure completeness.
    if strict_completeness {
        for (target_id, (citing_event, expected_kind)) in &required_repo_event_refs {
            if !repo_by_id.contains_key(target_id.as_str()) {
                bail!(
                    "incomplete dependency closure for {root_change_id}: event {citing_event} \
                     requires missing {expected_kind} event {target_id}; remedy: re-export \
                     {root_change_id} from a complete replica or import {target_id} first"
                );
            }
        }
        let registered_candidates: BTreeSet<&str> = repo_records
            .iter()
            .filter(|rec| included_repo_ids.contains(&rec.event_id))
            .filter_map(|rec| match rec.typed.as_ref().map(|e| &e.payload) {
                Some(Payload::CandidateRegistered { candidate_id, .. }) => {
                    Some(candidate_id.as_str())
                }
                _ => None,
            })
            .collect();
        for (cand_id, citing_event) in &required_candidate_refs {
            if !registered_candidates.contains(cand_id.as_str()) {
                bail!(
                    "incomplete dependency closure for {root_change_id}: event {citing_event} \
                     requires missing candidate registration {cand_id:?}; remedy: re-export \
                     {root_change_id} from a complete replica or import candidate {cand_id:?} first"
                );
            }
        }
        for cid in &changes {
            if !change_raw_map.contains_key(cid) {
                let via = required_change_refs
                    .get(cid)
                    .map(|ev| format!("event {ev} requires missing related change {cid:?}"))
                    .unwrap_or_else(|| format!("required related change {cid:?} is absent"));
                bail!(
                    "incomplete dependency closure for {root_change_id}: {via}; remedy: re-export \
                     {root_change_id} with its dependency closure or import {cid:?} first"
                );
            }
        }
    }

    Ok(ComputedClosure {
        changes,
        included_repo_ids,
        cited_revisions,
        closure_branches,
        closure_target_branches,
    })
}

/// Select the subset of already-included repository events relevant to one
/// related change member so member-level preflight stays self-contained.
fn select_member_repository_ids(
    cwd: &Path,
    change_id: &str,
    raw_events: &[Value],
    typed_events: &[Event],
    pool: &[&RepoRecord],
) -> BTreeSet<String> {
    let changes = BTreeSet::from([change_id.to_string()]);
    let mut cited_revisions = BTreeSet::new();
    let mut branches = BTreeSet::new();
    let mut target_branches = BTreeSet::new();
    let mut event_ids = BTreeSet::new();
    let mut sessions = BTreeSet::new();
    let mut dispatches = BTreeSet::new();
    let mut candidates = BTreeSet::new();
    let mut landings = BTreeSet::new();
    let mut passes = BTreeSet::new();
    let mut selected = BTreeSet::new();
    let has_rewrites = pool.iter().any(|rec| {
        matches!(
            rec.typed.as_ref().map(|e| &e.payload),
            Some(Payload::HistoryRewritten { .. })
        )
    });

    for value in raw_events {
        if let Some(id) = bundle::event_id(value) {
            event_ids.insert(id.to_string());
        }
        bundle::collect_cited_revisions(value, &mut cited_revisions);
        collect_event_branches(value, &mut branches, &mut target_branches);
    }
    for event in typed_events {
        if let (Some(h), Some(s)) = (event.harness.as_deref(), event.session.as_deref()) {
            sessions.insert((h.to_string(), s.to_string()));
        }
        match &event.payload {
            Payload::PatchsetAdded {
                base,
                head,
                candidate,
                ..
            } => {
                if has_rewrites {
                    collect_local_range_commits(cwd, base, head, &mut cited_revisions);
                }
                if let Some(c) = candidate {
                    candidates.insert(c.candidate_id.clone());
                    selected.insert(c.selection.clone());
                }
            }
            Payload::VerificationBaseReused { witness, .. } => {
                selected.insert(witness.baseline_event_id.clone());
            }
            Payload::ContextDeclared {
                disclosure: Some(disclosure),
                ..
            } => {
                for item in &disclosure.selected {
                    if let crate::forge_round_trip::DisclosureSource::Ledger(src) = &item.source {
                        if src.change_id == Store::REPOSITORY_SCOPE {
                            selected.insert(src.event.clone());
                        }
                    }
                }
            }
            _ => {}
        }
    }

    loop {
        let mut grew = false;
        for rec in pool {
            if selected.contains(&rec.event_id) {
                continue;
            }
            let Some(event) = &rec.typed else {
                continue;
            };
            let take = match &event.payload {
                Payload::LandingCompleted { members, .. } => {
                    members.iter().any(|m| m.change_id == change_id)
                }
                Payload::LandingPrepared {
                    attempt, members, ..
                } => landings.contains(attempt) || members.iter().any(|m| m.change_id == change_id),
                Payload::LandingAbandoned { attempt, .. } => landings.contains(attempt),
                Payload::LandsWithDeclared { changes: pair }
                | Payload::LandsWithWithdrawn { changes: pair, .. } => {
                    pair.iter().any(|c| c == change_id)
                }
                Payload::CrossRepoLandsWithDeclared { local_change, .. }
                | Payload::CrossRepoLandsWithWithdrawn { local_change, .. } => {
                    local_change == change_id
                }
                Payload::CandidateRegistered {
                    candidate_id,
                    brief,
                    ..
                } => candidates.contains(candidate_id) || brief.change_id == change_id,
                Payload::CandidateJudged { candidate_id, .. }
                | Payload::CandidateRetired { candidate_id }
                | Payload::CandidateEvidenceReceived { candidate_id, .. }
                | Payload::CandidateVerified { candidate_id, .. } => {
                    candidates.contains(candidate_id)
                }
                Payload::CandidateSelected {
                    candidate_id,
                    destination,
                    ..
                }
                | Payload::CandidatePromoted {
                    candidate_id,
                    destination,
                    ..
                } => destination == change_id || candidates.contains(candidate_id),
                Payload::ContextRead { subject, .. }
                | Payload::ContextDeclared { subject, .. }
                | Payload::ContextCaptureReported { subject, .. } => match subject {
                    RelationSubject::Change { change_id: cid } => cid == change_id,
                    RelationSubject::Candidate { candidate_id } => {
                        candidates.contains(candidate_id)
                    }
                },
                Payload::RunDispatched { change, .. } => change.as_deref() == Some(change_id),
                Payload::RunBound {
                    dispatch_event_id, ..
                }
                | Payload::RunEnded {
                    dispatch_event_id, ..
                } => dispatches.contains(dispatch_event_id),
                Payload::CostFactsRetained {
                    executor_harness,
                    executor_session,
                    ..
                } => sessions.contains(&(executor_harness.clone(), executor_session.clone())),
                Payload::ReviewPassOpened { members, .. } => members
                    .iter()
                    .any(|m| m.rsplit_once(':').is_some_and(|(cid, _)| cid == change_id)),
                Payload::ReviewPassCompleted { pass_id, .. }
                | Payload::ReviewPassAbandoned { pass_id, .. } => passes.contains(pass_id),
                Payload::CheckpointRecorded {
                    changes: cp_changes,
                    revision,
                    ..
                } => {
                    cp_changes.iter().any(|c| c.change_id == change_id)
                        || revision_matches_set(revision, &cited_revisions)
                }
                Payload::PublicationVerified {
                    target, revision, ..
                } => {
                    target_branches.contains(&normalize_branch(target))
                        && revision_matches_set(revision, &cited_revisions)
                }
                Payload::HistoryRewritten {
                    mapping,
                    refs,
                    retained,
                    ..
                } => rewrite_touches_closure(
                    mapping,
                    refs,
                    retained,
                    &changes,
                    &branches,
                    &target_branches,
                    &cited_revisions,
                    &event_ids,
                ),
                Payload::HistoryRewriteWithdrawn {
                    rewrite_event_id, ..
                } => selected.contains(rewrite_event_id),
                _ => false,
            };
            if take {
                selected.insert(rec.event_id.clone());
                event_ids.insert(rec.event_id.clone());
                grew = true;
                if !matches!(
                    event.payload,
                    Payload::HistoryRewritten { .. } | Payload::HistoryRewriteWithdrawn { .. }
                ) {
                    bundle::collect_cited_revisions(&rec.value, &mut cited_revisions);
                }
                match &event.payload {
                    Payload::LandingPrepared {
                        attempt, parent, ..
                    } => {
                        landings.insert(attempt.clone());
                        if let Some(p) = parent {
                            landings.insert(p.clone());
                        }
                    }
                    Payload::LandingCompleted { attempt, .. }
                    | Payload::LandingAbandoned { attempt, .. } => {
                        landings.insert(attempt.clone());
                    }
                    Payload::CandidateRegistered {
                        candidate_id,
                        parents,
                        adopts,
                        ..
                    } => {
                        candidates.insert(candidate_id.clone());
                        for dep in parents.iter().chain(adopts) {
                            candidates.insert(dep.clone());
                        }
                    }
                    Payload::CandidateSelected {
                        candidate_id,
                        evaluations,
                        reads,
                        supersedes,
                        ..
                    } => {
                        candidates.insert(candidate_id.clone());
                        for eval in evaluations {
                            candidates.insert(eval.candidate_id.clone());
                            selected.insert(eval.event_id.clone());
                        }
                        for read in reads {
                            candidates.insert(read.candidate_id.clone());
                            selected.insert(read.event_id.clone());
                        }
                        if let Some(s) = supersedes {
                            selected.insert(s.clone());
                        }
                    }
                    Payload::CandidatePromoted {
                        selection,
                        candidate_id,
                        ..
                    } => {
                        candidates.insert(candidate_id.clone());
                        selected.insert(selection.clone());
                    }
                    Payload::RunDispatched { .. } => {
                        dispatches.insert(event.event_id.clone());
                    }
                    Payload::RunBound {
                        dispatch_event_id,
                        executor_harness,
                        executor_session,
                        forked_from,
                        parent_session,
                        ..
                    } => {
                        dispatches.insert(dispatch_event_id.clone());
                        sessions.insert((executor_harness.clone(), executor_session.clone()));
                        if let Some(f) = forked_from {
                            sessions.insert((executor_harness.clone(), f.clone()));
                        }
                        if let Some(p) = parent_session {
                            sessions.insert((executor_harness.clone(), p.clone()));
                        }
                    }
                    Payload::ReviewPassOpened { pass_id, .. } => {
                        passes.insert(pass_id.clone());
                    }
                    Payload::HistoryRewritten { mapping, refs, .. } => {
                        for (old, new) in mapping {
                            cited_revisions.insert(crate::rewrite::canonical_revision(old));
                            if let Some(new) = new {
                                cited_revisions.insert(crate::rewrite::canonical_revision(new));
                            }
                        }
                        for moved in refs.values() {
                            cited_revisions.insert(crate::rewrite::canonical_revision(&moved.old));
                            cited_revisions.insert(crate::rewrite::canonical_revision(&moved.new));
                        }
                    }
                    _ => {}
                }
            }
        }
        if !grew {
            break;
        }
    }
    selected
}

#[allow(clippy::too_many_arguments)]
fn rewrite_touches_closure(
    mapping: &BTreeMap<String, Option<String>>,
    refs: &BTreeMap<String, crate::rewrite::RefMove>,
    retained: &BTreeMap<String, String>,
    changes: &BTreeSet<String>,
    closure_branches: &BTreeSet<String>,
    closure_target_branches: &BTreeSet<String>,
    cited_revisions: &BTreeSet<String>,
    closure_event_ids: &BTreeSet<String>,
) -> bool {
    // 1. Any mapped old or successor commit matches a revision cited by the
    // closure (including dropped commits `old -> None` and manual `--map`
    // records without refs/retained).
    for (old, new) in mapping {
        if revision_matches_set(old, cited_revisions) {
            return true;
        }
        if let Some(new) = new.as_deref() {
            if revision_matches_set(new, cited_revisions) {
                return true;
            }
        }
    }
    // 2. Any moved ref belongs to a closure change, a closure branch, or a
    // closure target branch.
    for (name, moved) in refs {
        if ref_belongs_to_closure(name, changes, closure_branches, closure_target_branches) {
            return true;
        }
        if revision_matches_set(&moved.old, cited_revisions)
            || revision_matches_set(&moved.new, cited_revisions)
        {
            return true;
        }
    }
    // 3. Any retention ref belongs to a closure change, or is a repository-scope
    // retention ref naming an event or commit in the closure.
    for (name, commit) in retained {
        if ref_belongs_to_closure(name, changes, closure_branches, closure_target_branches) {
            return true;
        }
        if let Some(rest) =
            name.strip_prefix(&crate::gitio::retained_prefix(Store::REPOSITORY_SCOPE))
        {
            if let Some((subject, _)) = rest.rsplit_once('/') {
                if closure_event_ids.contains(subject) {
                    return true;
                }
            }
            if revision_matches_set(commit, cited_revisions) {
                return true;
            }
        }
    }
    false
}

fn ref_belongs_to_closure(
    name: &str,
    changes: &BTreeSet<String>,
    closure_branches: &BTreeSet<String>,
    closure_target_branches: &BTreeSet<String>,
) -> bool {
    if let Some(branch) = name.strip_prefix("refs/heads/") {
        return closure_branches.contains(branch) || closure_target_branches.contains(branch);
    }
    for prefix in [
        crate::gitio::KEEP_PREFIX,
        crate::gitio::RETAINED_PREFIX,
        "refs/arc/tree/",
        "refs/arc/merge/",
        "refs/arc/landing/",
        "refs/arc/provisional/",
    ] {
        if let Some(rest) = name.strip_prefix(prefix) {
            if let Some((owner, _)) = rest.split_once('/') {
                if changes.contains(owner) {
                    return true;
                }
            }
        }
    }
    false
}

fn revision_matches_set(rev: &str, cited_revisions: &BTreeSet<String>) -> bool {
    let canonical = crate::rewrite::canonical_revision(rev);
    if cited_revisions.contains(&canonical) {
        return true;
    }
    cited_revisions
        .iter()
        .any(|cited| crate::rewrite::names_one_commit(&canonical, cited))
}

fn normalize_branch(branch: &str) -> String {
    branch
        .strip_prefix("refs/heads/")
        .unwrap_or(branch)
        .to_string()
}

fn collect_event_branches(
    value: &Value,
    branches: &mut BTreeSet<String>,
    target_branches: &mut BTreeSet<String>,
) {
    for key in ["branch", "staging_branch"] {
        if let Some(branch) = value.get(key).and_then(Value::as_str) {
            let normalized = normalize_branch(branch);
            if !normalized.is_empty() {
                branches.insert(normalized);
            }
        }
    }
    if let Some(target) = value.get("target_branch").and_then(Value::as_str) {
        let normalized = normalize_branch(target);
        if !normalized.is_empty() {
            target_branches.insert(normalized);
        }
    }
}

/// Walk locally held parent commits from `head` back to `base` without
/// invoking promisor fetches so interior patchset commits participate in
/// rewrite closure matching.
fn collect_local_range_commits(cwd: &Path, base: &str, head: &str, out: &mut BTreeSet<String>) {
    let base_canonical = crate::rewrite::canonical_revision(base);
    let head_canonical = crate::rewrite::canonical_revision(head);
    if !crate::gitio::held_commit(cwd, &head_canonical).unwrap_or(false) {
        return;
    }
    let mut stack = vec![head_canonical];
    let mut visited = BTreeSet::new();
    const MAX_WALK: usize = 256;
    while let Some(oid) = stack.pop() {
        if visited.len() >= MAX_WALK || !visited.insert(oid.clone()) {
            continue;
        }
        out.insert(oid.clone());
        if oid == base_canonical {
            continue;
        }
        if !crate::gitio::held_commit(cwd, &oid).unwrap_or(false) {
            continue;
        }
        let Ok(commit) = crate::gitio::read_commit(cwd, &oid) else {
            continue;
        };
        for parent in commit.parents {
            let p = crate::rewrite::canonical_revision(&parent);
            if p == base_canonical {
                out.insert(p);
            } else if !visited.contains(&p) {
                stack.push(p);
            }
        }
    }
}

fn parse_session_subject(subject: &str) -> Option<(String, String)> {
    let (harness, rest) = subject.split_once(':')?;
    let session = rest.split_once(':').map(|(s, _)| s).unwrap_or(rest);
    if crate::model::plain_session_id(harness) && crate::model::native_session_key(session) {
        Some((harness.to_string(), session.to_string()))
    } else {
        None
    }
}

fn validate_change_raw(
    change_id: &str,
    raw: Vec<(String, Value)>,
) -> Result<(Vec<Value>, Vec<Event>, String)> {
    let mut values = Vec::with_capacity(raw.len());
    let mut typed = Vec::with_capacity(raw.len());
    for (file_event_id, value) in raw {
        let object = value.as_object().context("event must be a JSON object")?;
        let eid = object
            .get("event_id")
            .and_then(Value::as_str)
            .context("event must contain a string event_id")?;
        let cid = object
            .get("change_id")
            .and_then(Value::as_str)
            .context("event must contain a string change_id")?;
        ensure!(
            eid == file_event_id,
            "event file {file_event_id:?} contains event_id {eid:?}"
        );
        ensure!(
            cid == change_id,
            "event {eid} belongs to change {cid:?}, not {change_id:?}"
        );
        if matches!(
            value["event_type"].as_str(),
            Some("cost-facts-retained" | "run-bound")
        ) {
            bundle::parse_typed_event(&value)?;
        }
        if let Some(ev) = bundle::parse_typed_event(&value)? {
            typed.push(ev);
        }
        values.push(value);
    }
    values.sort_by(|a, b| {
        bundle::event_id(a)
            .expect("validated event")
            .cmp(bundle::event_id(b).expect("validated event"))
    });
    typed.sort_by(|a, b| a.event_id.cmp(&b.event_id));
    let opening = values
        .iter()
        .find(|value| value["event_type"] == "change-opened")
        .with_context(|| format!("change {change_id} has no opening event"))?;
    let repository_id = opening["repository_id"]
        .as_str()
        .context("opening event has no repository_id")?
        .to_string();
    ids::validate_id_component(&repository_id)?;
    Ok((values, typed, repository_id))
}

fn detect_change_graph_cycles(
    root_change_id: &str,
    kind: &str,
    edges: &BTreeMap<String, BTreeMap<String, String>>,
) -> Result<()> {
    let mut visited = BTreeSet::new();
    let mut on_stack = Vec::<String>::new();
    let mut stack_events = Vec::<String>::new();
    for start in edges.keys() {
        if visited.contains(start) {
            continue;
        }
        dfs_change_cycle(
            root_change_id,
            kind,
            start,
            edges,
            &mut visited,
            &mut on_stack,
            &mut stack_events,
        )?;
    }
    Ok(())
}

fn dfs_change_cycle(
    root_change_id: &str,
    kind: &str,
    node: &str,
    edges: &BTreeMap<String, BTreeMap<String, String>>,
    visited: &mut BTreeSet<String>,
    on_stack: &mut Vec<String>,
    stack_events: &mut Vec<String>,
) -> Result<()> {
    on_stack.push(node.to_string());
    if let Some(neighbors) = edges.get(node) {
        for (next, event_id) in neighbors {
            if let Some(pos) = on_stack.iter().position(|n| n == next) {
                let mut cycle: Vec<String> = on_stack[pos..].to_vec();
                cycle.push(next.clone());
                let mut cycle_events: Vec<String> = stack_events[pos..].to_vec();
                cycle_events.push(event_id.clone());
                let remedy = "resolve the conflicting supersession chain before delivering";
                bail!(
                    "cyclic {kind} dependency in {root_change_id}'s delivery closure ({}; \
                     blocking events: {}); remedy: {remedy}",
                    cycle.join(" -> "),
                    cycle_events.join(", ")
                );
            }
            if !visited.contains(next) {
                stack_events.push(event_id.clone());
                dfs_change_cycle(
                    root_change_id,
                    kind,
                    next,
                    edges,
                    visited,
                    on_stack,
                    stack_events,
                )?;
                stack_events.pop();
            }
        }
    }
    on_stack.pop();
    visited.insert(node.to_string());
    Ok(())
}

fn detect_candidate_cycles(
    root_change_id: &str,
    edges: &BTreeMap<String, Vec<(String, String)>>,
) -> Result<()> {
    let mut visited = BTreeSet::new();
    let mut on_stack = Vec::<String>::new();
    let mut stack_events = Vec::<String>::new();
    for start in edges.keys() {
        if visited.contains(start) {
            continue;
        }
        dfs_candidate_cycle(
            root_change_id,
            start,
            edges,
            &mut visited,
            &mut on_stack,
            &mut stack_events,
        )?;
    }
    Ok(())
}

fn dfs_candidate_cycle(
    root_change_id: &str,
    node: &str,
    edges: &BTreeMap<String, Vec<(String, String)>>,
    visited: &mut BTreeSet<String>,
    on_stack: &mut Vec<String>,
    stack_events: &mut Vec<String>,
) -> Result<()> {
    on_stack.push(node.to_string());
    if let Some(neighbors) = edges.get(node) {
        for (next, event_id) in neighbors {
            if let Some(pos) = on_stack.iter().position(|n| n == next) {
                let mut cycle: Vec<String> = on_stack[pos..].to_vec();
                cycle.push(next.clone());
                let mut cycle_events: Vec<String> = stack_events[pos..].to_vec();
                cycle_events.push(event_id.clone());
                bail!(
                    "cyclic candidate ancestry in {root_change_id}'s delivery closure ({}; \
                     blocking events: {}); remedy: inspect and repair the cyclic candidate \
                     registration before delivering",
                    cycle.join(" -> "),
                    cycle_events.join(", ")
                );
            }
            if !visited.contains(next) {
                stack_events.push(event_id.clone());
                dfs_candidate_cycle(root_change_id, next, edges, visited, on_stack, stack_events)?;
                stack_events.pop();
            }
        }
    }
    on_stack.pop();
    visited.insert(node.to_string());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn make_record(id: &str, value: Value) -> RepoRecord {
        let typed = bundle::parse_typed_event(&value).unwrap();
        RepoRecord {
            event_id: id.to_string(),
            value,
            typed,
        }
    }

    fn change_opened_value(
        event_id: &str,
        change_id: &str,
        branch: &str,
        base: &str,
        blocked_by: &[&str],
    ) -> Value {
        json!({
            "schema_version": 7,
            "event_id": event_id,
            "repository_id": "repo-1",
            "change_id": change_id,
            "actor": "tester",
            "created_at": "2026-10-10T00:00:00Z",
            "event_type": "change-opened",
            "slug": change_id,
            "title": change_id,
            "profile": "local",
            "target_branch": "master",
            "branch": branch,
            "base": base,
            "blocked_by": blocked_by,
        })
    }

    fn rewrite_value(event_id: &str, mapping: Value) -> Value {
        json!({
            "schema_version": 7,
            "event_id": event_id,
            "repository_id": "repo-1",
            "change_id": "repository",
            "actor": "tester",
            "created_at": "2026-10-10T00:00:01Z",
            "event_type": "history-rewritten",
            "mapping": mapping,
            "reason": "test rewrite",
        })
    }

    #[test]
    fn unrelated_manual_rewrite_is_excluded_while_transitive_chain_and_withdrawal_stay() {
        let dir = tempfile::tempdir().unwrap();
        let c1 = "1".repeat(40);
        let c2 = "2".repeat(40);
        let c3 = "3".repeat(40);
        let u1 = "a".repeat(40);
        let u2 = "b".repeat(40);

        let open = change_opened_value("ev-open", "beta", "arc/beta", &c1, &[]);
        let mut raw_map = BTreeMap::from([("beta".to_string(), vec![open.clone()])]);
        let mut typed_map = BTreeMap::from([(
            "beta".to_string(),
            vec![bundle::parse_typed_event(&open).unwrap().unwrap()],
        )]);
        let mut origin_map = BTreeMap::from([("beta".to_string(), "repo-1".to_string())]);

        let repo_records = vec![
            make_record(
                "rw-1",
                rewrite_value("rw-1", json!({ c1.clone(): c2.clone() })),
            ),
            make_record(
                "rw-2",
                rewrite_value("rw-2", json!({ c2.clone(): c3.clone() })),
            ),
            make_record(
                "rw-drop",
                rewrite_value("rw-drop", json!({ c3.clone(): null })),
            ),
            make_record(
                "wd-2",
                json!({
                    "schema_version": 7,
                    "event_id": "wd-2",
                    "repository_id": "repo-1",
                    "change_id": "repository",
                    "actor": "tester",
                    "created_at": "2026-10-10T00:00:02Z",
                    "event_type": "history-rewrite-withdrawn",
                    "rewrite_event_id": "rw-2",
                    "reason": "retracted",
                }),
            ),
            // Unrelated manual map with no refs/retained must be excluded.
            make_record(
                "rw-unrelated",
                rewrite_value("rw-unrelated", json!({ u1: u2 })),
            ),
        ];

        let closure = compute_closure(
            dir.path(),
            "beta",
            DeliveryScope::ChangeClosure,
            &repo_records,
            &mut raw_map,
            &mut typed_map,
            &mut origin_map,
            &|_| Ok(None),
            &mut || Ok(Vec::new()),
            true,
        )
        .unwrap();

        assert!(closure.included_repo_ids.contains("rw-1"));
        assert!(closure.included_repo_ids.contains("rw-2"));
        assert!(closure.included_repo_ids.contains("rw-drop"));
        assert!(closure.included_repo_ids.contains("wd-2"));
        assert!(!closure.included_repo_ids.contains("rw-unrelated"));
    }

    fn change_closed_superseded_value(event_id: &str, change_id: &str, successor: &str) -> Value {
        json!({
            "schema_version": 7,
            "event_id": event_id,
            "repository_id": "repo-1",
            "change_id": change_id,
            "actor": "tester",
            "created_at": "2026-10-10T00:00:02Z",
            "event_type": "change-closed",
            "outcome": "abandoned",
            "superseded_by": successor,
        })
    }

    #[test]
    fn blocked_by_prerequisite_is_not_pulled_into_closure_and_missing_blocker_succeeds() {
        let dir = tempfile::tempdir().unwrap();
        let base = "1".repeat(40);
        let p_head = "2".repeat(40);
        let p_rewritten = "3".repeat(40);

        let open_p = change_opened_value("ev-open-p", "prereq", "arc/prereq", &base, &[]);
        let open_x = change_opened_value("ev-open-x", "target", "arc/target", &base, &["prereq"]);
        let open_missing =
            change_opened_value("ev-open-m", "orphan", "arc/orphan", &base, &["absent-dep"]);

        let repo_records = vec![make_record(
            "rw-prereq",
            rewrite_value("rw-prereq", json!({ p_head.clone(): p_rewritten })),
        )];

        // 1. Present blocked_by prerequisite and its rewrite stay out of target's closure.
        let mut raw_map = BTreeMap::from([("target".to_string(), vec![open_x.clone()])]);
        let mut typed_map = BTreeMap::from([(
            "target".to_string(),
            vec![bundle::parse_typed_event(&open_x).unwrap().unwrap()],
        )]);
        let mut origin_map = BTreeMap::from([("target".to_string(), "repo-1".to_string())]);
        let closure = compute_closure(
            dir.path(),
            "target",
            DeliveryScope::ChangeClosure,
            &repo_records,
            &mut raw_map,
            &mut typed_map,
            &mut origin_map,
            &|cid| {
                if cid == "prereq" {
                    Ok(Some((
                        vec![open_p.clone()],
                        vec![bundle::parse_typed_event(&open_p).unwrap().unwrap()],
                        "repo-1".to_string(),
                    )))
                } else {
                    Ok(None)
                }
            },
            &mut || Ok(Vec::new()),
            true,
        )
        .expect("blocked_by prerequisite must not fail or expand closure");
        assert_eq!(closure.changes, BTreeSet::from(["target".to_string()]));
        assert!(closure.included_repo_ids.is_empty());

        // 2. Absent blocked_by prerequisite succeeds in both scopes under strict_completeness.
        for scope in [DeliveryScope::ChangeClosure, DeliveryScope::FullRepository] {
            let mut raw = BTreeMap::from([("orphan".to_string(), vec![open_missing.clone()])]);
            let mut typed = BTreeMap::from([(
                "orphan".to_string(),
                vec![bundle::parse_typed_event(&open_missing).unwrap().unwrap()],
            )]);
            let mut origin = BTreeMap::from([("orphan".to_string(), "repo-1".to_string())]);
            let res = compute_closure(
                dir.path(),
                "orphan",
                scope,
                &[],
                &mut raw,
                &mut typed,
                &mut origin,
                &|_| Ok(None),
                &mut || Ok(Vec::new()),
                true,
            )
            .expect("absent blocked_by prerequisite must not refuse export");
            assert_eq!(res.changes, BTreeSet::from(["orphan".to_string()]));
        }
    }

    #[test]
    fn cyclic_superseded_by_refuses_naming_blocking_events_and_remedy() {
        let dir = tempfile::tempdir().unwrap();
        let base = "1".repeat(40);
        let open_a = change_opened_value("ev-open-a", "alpha", "arc/alpha", &base, &[]);
        let close_a = change_closed_superseded_value("ev-close-a", "alpha", "beta");
        let open_b = change_opened_value("ev-open-b", "beta", "arc/beta", &base, &[]);
        let close_b = change_closed_superseded_value("ev-close-b", "beta", "alpha");

        let mut raw_map =
            BTreeMap::from([("alpha".to_string(), vec![open_a.clone(), close_a.clone()])]);
        let mut typed_map = BTreeMap::from([(
            "alpha".to_string(),
            vec![
                bundle::parse_typed_event(&open_a).unwrap().unwrap(),
                bundle::parse_typed_event(&close_a).unwrap().unwrap(),
            ],
        )]);
        let mut origin_map = BTreeMap::from([("alpha".to_string(), "repo-1".to_string())]);

        let err = compute_closure(
            dir.path(),
            "alpha",
            DeliveryScope::ChangeClosure,
            &[],
            &mut raw_map,
            &mut typed_map,
            &mut origin_map,
            &|cid| {
                if cid == "beta" {
                    Ok(Some((
                        vec![open_b.clone(), close_b.clone()],
                        vec![
                            bundle::parse_typed_event(&open_b).unwrap().unwrap(),
                            bundle::parse_typed_event(&close_b).unwrap().unwrap(),
                        ],
                        "repo-1".to_string(),
                    )))
                } else {
                    Ok(None)
                }
            },
            &mut || Ok(Vec::new()),
            true,
        )
        .err()
        .expect("cycle must refuse");
        let msg = err.to_string();
        assert!(msg.contains("cyclic superseded-by dependency"), "{msg}");
        assert!(
            msg.contains("ev-close-a") && msg.contains("ev-close-b"),
            "{msg}"
        );
        assert!(msg.contains("remedy:"), "{msg}");
    }

    #[test]
    fn missing_superseded_by_successor_refuses_strictly_with_event_id_and_remedy() {
        let dir = tempfile::tempdir().unwrap();
        let base = "1".repeat(40);
        let open_a = change_opened_value("ev-open-a", "alpha", "arc/alpha", &base, &[]);
        let close_a = change_closed_superseded_value("ev-close-a", "alpha", "missing-succ");
        let mut raw_map =
            BTreeMap::from([("alpha".to_string(), vec![open_a.clone(), close_a.clone()])]);
        let mut typed_map = BTreeMap::from([(
            "alpha".to_string(),
            vec![
                bundle::parse_typed_event(&open_a).unwrap().unwrap(),
                bundle::parse_typed_event(&close_a).unwrap().unwrap(),
            ],
        )]);
        let mut origin_map = BTreeMap::from([("alpha".to_string(), "repo-1".to_string())]);

        let err = compute_closure(
            dir.path(),
            "alpha",
            DeliveryScope::ChangeClosure,
            &[],
            &mut raw_map,
            &mut typed_map,
            &mut origin_map,
            &|_| Ok(None),
            &mut || Ok(Vec::new()),
            true,
        )
        .err()
        .expect("missing required successor must refuse");
        let msg = err.to_string();
        assert!(msg.contains("ev-close-a"), "{msg}");
        assert!(msg.contains("missing-succ"), "{msg}");
        assert!(msg.contains("remedy:"), "{msg}");
    }
}
