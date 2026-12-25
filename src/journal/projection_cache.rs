//! Validated local derived cache for journal inventory and queue projections.
//!
//! Stores non-authoritative derived ledger summaries and journal projections
//! under `<store.root>/cache/journal-projection-v1.json`, keyed by canonical
//! journal directory so `ARC_JOURNAL_DIR` overrides never collide.
//!
//! Every entry is validated against `CACHE_VERSION`, the canonical journal
//! directory, the repository ledger root and clearance mode, exact directory
//! listings and file metadata (`len`, `ino`, `mtime`, `ctime`) across the
//! journal, ledger, and any referenced foreign-promotion changes, with a
//! racy-timestamp SHA-256 fallback whenever a file's timestamp is at or after
//! the cache file's mtime.
//!
//! All reads and writes are symlink-safe (`O_NOFOLLOW` + path-chain metadata
//! checks), atomic (`create_new` temp file + rename), and strictly best-effort:
//! missing, corrupt, symlinked, stale, or unwritable caches silently fall back
//! to uncached projection without error or diagnostics.

use super::{
    artifact_age_seconds, effective_tier, filed_at_of, lane_for_topic, parse_artifact_name, pins,
    promotion_state_of, stage_label, ArtifactCheckpoint, ArtifactClaim, ArtifactEntry,
    ArtifactSource, Availability, ChangeRef, ClaimClosure, ClaimHistory, ForeignPromotion,
    InventoryFacts, InventoryLedger, InventoryPromotion, JournalEvent, LaneEntry, LaneItem,
    LaneOwner, OpenQuestion, ParkInfo, PatchsetCitation, RecordedIdentity, TimestampStatus,
    VerificationStamp, WorkspaceQuestion,
};
use crate::model::{JournalRefVia, PlanSource};
use crate::rewrite::{CachedRewriteMap, RewriteMap};
use crate::state::{self, CachedClosureState, ChangeState, ClaimState};
use crate::store::Store;
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const CACHE_VERSION: u32 = 3;
const CACHE_FILENAME: &str = "journal-projection-v1.json";
const MAX_ENTRIES: usize = 4;
const RACY_WRITE_WINDOW_SECS: i64 = 2;

/// Number of newest hot artifacts and rendered tail lines retained in the
/// projection cache so `journal catchup` (default `--limit 20` and `--limit 0`)
/// serves directly from the validated snapshot.
pub(super) const CATCHUP_RECENT_CACHE_LIMIT: usize = 32;

static NEXT_TMP: AtomicU64 = AtomicU64::new(0);

#[derive(Serialize, Deserialize)]
struct CacheEnvelope {
    version: u32,
    entries: BTreeMap<String, CachedJournalProjection>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(super) struct ForeignTarget {
    pub(super) anchor: String,
    pub(super) repository_id: String,
    pub(super) change_id: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct CachedOpenChange {
    pub(super) change_id: String,
    pub(super) slug: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) journal_ref: Option<String>,
    pub(super) stage: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct CachedInventoryPromotion {
    change_id: String,
    status: String,
    basis: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    brief_event_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    brief_version: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    slice: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    plan_source: Option<PlanSource>,
    stage: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    closure: Option<CachedClosureState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    repository_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    anchor: Option<String>,
}

impl CachedInventoryPromotion {
    pub(super) fn from_promotion(p: &InventoryPromotion) -> Self {
        Self {
            change_id: p.change_id.clone(),
            status: p.status.clone(),
            basis: p.basis.clone(),
            brief_event_id: p.brief_event_id.clone(),
            brief_version: p.brief_version,
            slice: p.slice.clone(),
            source_digest: p.source_digest.clone(),
            plan_source: p.plan_source.clone(),
            stage: p.stage.clone(),
            closure: p
                .closure
                .as_ref()
                .map(CachedClosureState::from_ref_without_authorization),
            repository_id: p.repository_id.clone(),
            anchor: p.anchor.clone(),
        }
    }

    pub(super) fn into_promotion(self) -> InventoryPromotion {
        InventoryPromotion {
            change_id: self.change_id,
            status: self.status,
            basis: self.basis,
            brief_event_id: self.brief_event_id,
            brief_version: self.brief_version,
            slice: self.slice,
            source_digest: self.source_digest,
            plan_source: self.plan_source,
            stage: self.stage,
            closure: self.closure.map(CachedClosureState::into_value),
            repository_id: self.repository_id,
            anchor: self.anchor,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct CachedPatchsetCitation {
    change_id: String,
    patchset_id: String,
    head: String,
    digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    via: Option<JournalRefVia>,
}

impl CachedPatchsetCitation {
    pub(super) fn from_citation(c: &PatchsetCitation) -> Self {
        Self {
            change_id: c.change_id.clone(),
            patchset_id: c.patchset_id.clone(),
            head: c.head.clone(),
            digest: c.digest.clone(),
            via: c.via,
        }
    }

    pub(super) fn into_citation(self) -> PatchsetCitation {
        PatchsetCitation {
            change_id: self.change_id,
            patchset_id: self.patchset_id,
            head: self.head,
            digest: self.digest,
            via: self.via,
        }
    }
}

/// Compact summary of ledger state required by journal projections.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct CachedLedgerSummary {
    pub(super) rewrites: CachedRewriteMap,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) open_changes: Vec<CachedOpenChange>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) promotions_by_file: BTreeMap<String, Vec<CachedInventoryPromotion>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) citations_by_file: BTreeMap<String, Vec<CachedPatchsetCitation>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) foreign_promotions_by_file: BTreeMap<String, Vec<CachedInventoryPromotion>>,
}

impl CachedLedgerSummary {
    pub(super) fn from_changes<'a>(
        rewrites: &RewriteMap,
        changes: impl IntoIterator<Item = &'a ChangeState>,
        foreign_promotions_by_file: BTreeMap<String, Vec<InventoryPromotion>>,
    ) -> Self {
        let mut open_changes = Vec::new();
        let mut promotions_by_file: BTreeMap<String, Vec<InventoryPromotion>> = BTreeMap::new();
        let mut citations_by_file: BTreeMap<String, Vec<PatchsetCitation>> = BTreeMap::new();

        for change in changes {
            let status = if change.is_closed() { "closed" } else { "open" };
            let stage = stage_label(change);
            if !change.is_closed() {
                open_changes.push(CachedOpenChange {
                    change_id: change.change_id.clone(),
                    slug: change.slug.clone(),
                    journal_ref: change.journal_ref.clone(),
                    stage: stage.clone(),
                });
            }
            if let Some(filename) = change.journal_ref.as_deref() {
                promotions_by_file
                    .entry(filename.to_string())
                    .or_default()
                    .push(InventoryPromotion {
                        change_id: change.change_id.clone(),
                        status: status.to_string(),
                        basis: "journal_ref".to_string(),
                        brief_event_id: None,
                        brief_version: None,
                        slice: None,
                        source_digest: None,
                        plan_source: None,
                        stage: stage.clone(),
                        closure: change.closure.clone(),
                        repository_id: None,
                        anchor: None,
                    });
            }
            for (version, brief) in change.briefs.iter().enumerate() {
                let Some(filename) = brief.plan_ref.as_deref() else {
                    continue;
                };
                promotions_by_file
                    .entry(filename.to_string())
                    .or_default()
                    .push(InventoryPromotion {
                        change_id: change.change_id.clone(),
                        status: status.to_string(),
                        basis: "brief.plan_ref".to_string(),
                        brief_event_id: Some(brief.event_id.clone()),
                        brief_version: Some(version + 1),
                        slice: brief.plan_slice.clone(),
                        source_digest: brief
                            .plan_source
                            .as_ref()
                            .map(|source| source.sha256.clone()),
                        plan_source: brief.plan_source.clone(),
                        stage: stage.clone(),
                        closure: change.closure.clone(),
                        repository_id: None,
                        anchor: None,
                    });
            }
            for patchset in &change.patchsets {
                for link in &patchset.journal_refs {
                    citations_by_file
                        .entry(link.file.clone())
                        .or_default()
                        .push(PatchsetCitation {
                            change_id: change.change_id.clone(),
                            patchset_id: patchset.id.clone(),
                            head: patchset.head.clone(),
                            digest: link.digest.clone(),
                            via: link.via,
                        });
                }
            }
        }

        open_changes.sort_by(|a, b| a.change_id.cmp(&b.change_id));
        for promotions in promotions_by_file.values_mut() {
            promotions.sort_by(|a, b| {
                (&a.change_id, a.brief_version).cmp(&(&b.change_id, b.brief_version))
            });
        }
        for citations in citations_by_file.values_mut() {
            citations.sort_by(|a, b| {
                (&a.change_id, &a.patchset_id).cmp(&(&b.change_id, &b.patchset_id))
            });
        }

        Self {
            rewrites: rewrites.to_cache(),
            open_changes,
            promotions_by_file: promotions_by_file
                .into_iter()
                .map(|(k, v)| {
                    (
                        k,
                        v.iter()
                            .map(CachedInventoryPromotion::from_promotion)
                            .collect(),
                    )
                })
                .collect(),
            citations_by_file: citations_by_file
                .into_iter()
                .map(|(k, v)| {
                    (
                        k,
                        v.iter()
                            .map(CachedPatchsetCitation::from_citation)
                            .collect(),
                    )
                })
                .collect(),
            foreign_promotions_by_file: foreign_promotions_by_file
                .into_iter()
                .map(|(k, v)| {
                    (
                        k,
                        v.iter()
                            .map(CachedInventoryPromotion::from_promotion)
                            .collect(),
                    )
                })
                .collect(),
        }
    }

    pub(super) fn change_annotation(&self, topic: &str, filename: &str) -> Option<ChangeRef> {
        let change = self
            .open_changes
            .iter()
            .find(|state| state.slug == topic || state.journal_ref.as_deref() == Some(filename))?;
        Some(ChangeRef {
            id: change.change_id.clone(),
            status: change.stage.clone(),
        })
    }

    pub(super) fn promotions_for(&self, filename: &str) -> Vec<InventoryPromotion> {
        let mut promotions: Vec<InventoryPromotion> = self
            .promotions_by_file
            .get(filename)
            .map(|list| {
                list.iter()
                    .cloned()
                    .map(CachedInventoryPromotion::into_promotion)
                    .collect()
            })
            .unwrap_or_default();
        if let Some(foreign) = self.foreign_promotions_by_file.get(filename) {
            promotions.extend(
                foreign
                    .iter()
                    .cloned()
                    .map(CachedInventoryPromotion::into_promotion),
            );
        }
        promotions
    }

    pub(super) fn citations_for(&self, filename: &str) -> Vec<PatchsetCitation> {
        self.citations_by_file
            .get(filename)
            .map(|list| {
                list.iter()
                    .cloned()
                    .map(CachedPatchsetCitation::into_citation)
                    .collect()
            })
            .unwrap_or_default()
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct CachedActiveLane {
    pub(super) opening: usize,
    pub(super) topic: String,
    pub(super) owner: LaneOwner,
    pub(super) opened_time: DateTime<Utc>,
    pub(super) last_activity_time: DateTime<Utc>,
    pub(super) ttl_seconds: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) scope: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) item: Option<LaneItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) status: Option<String>,
}

impl CachedActiveLane {
    pub(super) fn materialize(lanes: &[Self], now: DateTime<Utc>) -> Vec<LaneEntry> {
        let mut out: Vec<LaneEntry> = lanes
            .iter()
            .map(|lane| {
                let elapsed = now
                    .signed_duration_since(lane.last_activity_time)
                    .num_seconds()
                    .max(0) as u64;
                LaneEntry {
                    opening: lane.opening,
                    topic: lane.topic.clone(),
                    owner: lane.owner.clone(),
                    state: if elapsed < lane.ttl_seconds {
                        "live".to_string()
                    } else {
                        "stale".to_string()
                    },
                    opened_at: lane.opened_time.to_rfc3339_opts(SecondsFormat::Secs, true),
                    last_activity: lane
                        .last_activity_time
                        .to_rfc3339_opts(SecondsFormat::Secs, true),
                    ttl_seconds: lane.ttl_seconds,
                    scope: lane.scope.clone(),
                    item: lane.item.clone(),
                    status: lane.status.clone(),
                    opened_time: lane.opened_time,
                    last_activity_time: lane.last_activity_time,
                }
            })
            .collect();
        out.sort_by(|a, b| {
            (a.state == "stale")
                .cmp(&(b.state == "stale"))
                .then_with(|| b.opened_time.cmp(&a.opened_time))
        });
        out
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct CachedArtifactClaim {
    file: String,
    state: ClaimState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    blocker: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    displaced: Option<crate::model::DisplacedClaim>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    checkpoints: Vec<ArtifactCheckpoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    closure: Option<ClaimClosure>,
}

impl CachedArtifactClaim {
    fn from_claim(c: &ArtifactClaim) -> Self {
        Self {
            file: c.file.clone(),
            state: c.state.clone(),
            blocker: c.blocker.clone(),
            displaced: c.displaced.clone(),
            checkpoints: c.checkpoints.clone(),
            closure: c.closure.clone(),
        }
    }

    fn into_claim(self) -> ArtifactClaim {
        ArtifactClaim {
            file: self.file,
            state: self.state,
            blocker: self.blocker,
            displaced: self.displaced,
            checkpoints: self.checkpoints,
            closure: self.closure,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct CachedVerifiedEvent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) scope: Option<String>,
    pub(super) timestamp: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) actor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) on_behalf_of: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) harness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) session_link: Option<String>,
}

impl CachedVerifiedEvent {
    fn materialize(
        &self,
        current_revision: Option<&str>,
        rewrites: Option<&RewriteMap>,
    ) -> VerificationStamp {
        let moved = match (
            self.scope.as_deref(),
            self.revision.as_deref(),
            current_revision,
            rewrites,
        ) {
            (None, Some(verified), Some(current), Some(rewrites)) => {
                rewrites.same(verified, current).ok().map(|same| !same)
            }
            _ => None,
        };
        VerificationStamp {
            revision: self.revision.as_deref().map(|revision| {
                rewrites
                    .and_then(|rewrites| rewrites.current(revision).ok())
                    .unwrap_or_else(|| revision.to_string())
            }),
            scope: self.scope.clone(),
            timestamp: self.timestamp.clone(),
            actor: self.actor.clone(),
            on_behalf_of: self.on_behalf_of.clone(),
            model: self.model.clone(),
            harness: self.harness.clone(),
            session: self.session.clone(),
            session_link: self.session_link.clone(),
            moved,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct CachedParkInfo {
    park_id: String,
    basis: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parked_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parked_by_actor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parked_by_harness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parked_by_session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parked_by_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parked_by_model_unavailable: Option<crate::model::ModelUnavailable>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parked_by_session_resolution: Option<crate::model::SessionResolution>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parked_by_session_resolution_reason: Option<String>,
    #[serde(default)]
    has_parked_by: bool,
}

impl CachedParkInfo {
    fn from_info(info: &ParkInfo) -> Self {
        match &info.parked_by {
            Some(by) => Self {
                park_id: info.park_id.clone(),
                basis: info.basis.clone(),
                reason: info.reason.clone(),
                parked_at: info.parked_at.clone(),
                parked_by_actor: by.actor.clone(),
                parked_by_harness: by.harness.clone(),
                parked_by_session: by.session.clone(),
                parked_by_model: by.model.clone(),
                parked_by_model_unavailable: by.model_unavailable.clone(),
                parked_by_session_resolution: by.session_resolution,
                parked_by_session_resolution_reason: by.session_resolution_reason.clone(),
                has_parked_by: true,
            },
            None => Self {
                park_id: info.park_id.clone(),
                basis: info.basis.clone(),
                reason: info.reason.clone(),
                parked_at: info.parked_at.clone(),
                parked_by_actor: None,
                parked_by_harness: None,
                parked_by_session: None,
                parked_by_model: None,
                parked_by_model_unavailable: None,
                parked_by_session_resolution: None,
                parked_by_session_resolution_reason: None,
                has_parked_by: false,
            },
        }
    }

    fn into_info(self) -> ParkInfo {
        let parked_by = self.has_parked_by.then_some(RecordedIdentity {
            actor: self.parked_by_actor,
            harness: self.parked_by_harness,
            session: self.parked_by_session,
            model: self.parked_by_model,
            model_unavailable: self.parked_by_model_unavailable,
            session_resolution: self.parked_by_session_resolution,
            session_resolution_reason: self.parked_by_session_resolution_reason,
        });
        ParkInfo {
            park_id: self.park_id,
            basis: self.basis,
            reason: self.reason,
            parked_at: self.parked_at,
            parked_by,
        }
    }
}

/// Time-, caller-, and HEAD-independent base of an inventory [`ArtifactEntry`].
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct CachedInventoryItem {
    pub(super) file: String,
    pub(super) timestamp: String,
    pub(super) topic: String,
    pub(super) kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) heading: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) latest_position_ts: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) verified_event: Option<CachedVerifiedEvent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) amendments: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) sources: Option<Vec<ArtifactSource>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) claims: Vec<CachedArtifactClaim>,
    pub(super) is_pending_transition: bool,
    pub(super) is_consumed: bool,
    pub(super) claim_history_covered: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) resolution: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) resolution_basis: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) last_position_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) has_archived_positions: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) questions: Vec<WorkspaceQuestion>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) feedback_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) route: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) parked: Option<CachedParkInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) concluded_by: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) checkpoint_tips: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) blockers: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) question_history: Vec<serde_json::Value>,
}

impl CachedInventoryItem {
    pub(super) fn from_entry(
        entry: &ArtifactEntry,
        latest_position_ts: Option<DateTime<Utc>>,
        verified_event: Option<CachedVerifiedEvent>,
        is_pending_transition: bool,
        is_consumed: bool,
        claim_history_covered: bool,
    ) -> Self {
        Self {
            file: entry.file.clone(),
            timestamp: entry.timestamp.clone(),
            topic: entry.topic.clone(),
            kind: entry.kind.clone().unwrap_or_default(),
            heading: entry.heading.clone(),
            latest_position_ts,
            verified_event,
            amendments: entry.amendments,
            sources: entry.sources.clone(),
            claims: entry
                .claims
                .iter()
                .map(CachedArtifactClaim::from_claim)
                .collect(),
            is_pending_transition,
            is_consumed,
            claim_history_covered,
            resolution: entry.resolution.clone(),
            resolution_basis: entry.resolution_basis.clone(),
            last_position_at: entry.last_position_at.clone(),
            has_archived_positions: entry.has_archived_positions,
            questions: entry.questions.clone(),
            feedback_key: entry.feedback_key.clone(),
            route: entry.route.clone(),
            parked: entry.parked.as_ref().map(CachedParkInfo::from_info),
            concluded_by: entry.concluded_by.clone(),
            checkpoint_tips: entry.facts.checkpoint_tips.clone(),
            blockers: entry.facts.blockers.clone(),
            question_history: entry.facts.question_history.clone(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn materialize(
        &self,
        observed: DateTime<Utc>,
        lanes: &[LaneEntry],
        caller: Option<&LaneOwner>,
        current_revision: Option<&str>,
        rewrites: Option<&RewriteMap>,
        ledger_summary: &CachedLedgerSummary,
        ledger: &InventoryLedger,
    ) -> ArtifactEntry {
        let claims: Vec<ArtifactClaim> = self
            .claims
            .iter()
            .cloned()
            .map(CachedArtifactClaim::into_claim)
            .collect();
        let (availability, claim_history) = if self.is_pending_transition {
            (Availability::PendingTransition, None)
        } else if self.is_consumed {
            (Availability::Terminal, None)
        } else {
            let open: Vec<&ArtifactClaim> = claims.iter().filter(|c| c.is_open()).collect();
            if open
                .iter()
                .any(|claim| state::claim_timing_at(&claim.state, observed).active)
            {
                (Availability::Occupied, None)
            } else if !open.is_empty() {
                (Availability::Reclaimable, None)
            } else {
                let history = if claims.is_empty() {
                    Some(if self.claim_history_covered {
                        ClaimHistory::NeverStarted
                    } else {
                        ClaimHistory::Unknown
                    })
                } else {
                    None
                };
                (Availability::Available, history)
            }
        };
        let age_seconds = if self.kind == "discussion" {
            self.latest_position_ts
                .map(|activity| {
                    observed
                        .signed_duration_since(activity)
                        .num_seconds()
                        .max(0) as u64
                })
                .or_else(|| artifact_age_seconds(observed, &self.timestamp))
        } else {
            artifact_age_seconds(observed, &self.timestamp)
        };
        let promotions = Some(ledger_summary.promotions_for(&self.file));
        let promotion_state = promotion_state_of(&self.kind, promotions.as_deref());
        let verification = self
            .verified_event
            .as_ref()
            .map(|ev| ev.materialize(current_revision, rewrites));

        ArtifactEntry {
            file: self.file.clone(),
            timestamp: self.timestamp.clone(),
            filed_at: filed_at_of(&self.timestamp),
            timestamp_status: TimestampStatus::classify(&self.timestamp).as_str(),
            topic: self.topic.clone(),
            kind: Some(self.kind.clone()),
            heading: self.heading.clone(),
            age_seconds,
            lane: lane_for_topic(lanes, &self.topic, caller),
            change: ledger_summary.change_annotation(&self.topic, &self.file),
            verification,
            amendments: self.amendments,
            sources: self.sources.clone(),
            claims,
            availability: Some(availability),
            claim_history,
            storage: "hot".to_string(),
            resolution: self.resolution.clone(),
            resolution_basis: self.resolution_basis.clone(),
            last_position_at: self.last_position_at.clone(),
            has_archived_positions: self.has_archived_positions,
            questions: self.questions.clone(),
            promotions,
            promotion_state,
            concluded_by: self.concluded_by.clone(),
            feedback_key: self.feedback_key.clone(),
            route: self.route.clone(),
            parked: self.parked.clone().map(CachedParkInfo::into_info),
            facts: InventoryFacts {
                observed_at: Some(observed),
                tier: Some(effective_tier(&self.kind, self.parked.is_some())),
                ledger: Some(ledger.clone()),
                checkpoint_tips: self.checkpoint_tips.clone(),
                blockers: self.blockers.clone(),
                question_history: self.question_history.clone(),
            },
        }
    }
}

/// Compact cached row for `live_memories`.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct CachedMemoryEntry {
    file: String,
    timestamp: String,
    topic: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    heading: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    resolution: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    resolution_basis: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_position_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    has_archived_positions: Option<bool>,
}

impl CachedMemoryEntry {
    pub(super) fn from_entry(entry: &ArtifactEntry) -> Self {
        Self {
            file: entry.file.clone(),
            timestamp: entry.timestamp.clone(),
            topic: entry.topic.clone(),
            heading: entry.heading.clone(),
            resolution: entry.resolution.clone(),
            resolution_basis: entry.resolution_basis.clone(),
            last_position_at: entry.last_position_at.clone(),
            has_archived_positions: entry.has_archived_positions,
        }
    }

    pub(super) fn into_entry(self) -> ArtifactEntry {
        ArtifactEntry {
            filed_at: filed_at_of(&self.timestamp),
            timestamp_status: TimestampStatus::classify(&self.timestamp).as_str(),
            file: self.file,
            timestamp: self.timestamp,
            topic: self.topic,
            kind: None,
            heading: self.heading,
            age_seconds: None,
            lane: None,
            change: None,
            verification: None,
            amendments: None,
            sources: None,
            claims: Vec::new(),
            availability: None,
            claim_history: None,
            storage: "hot".to_string(),
            resolution: self.resolution,
            resolution_basis: self.resolution_basis,
            last_position_at: self.last_position_at,
            has_archived_positions: self.has_archived_positions,
            questions: Vec::new(),
            promotions: None,
            promotion_state: None,
            concluded_by: None,
            feedback_key: None,
            route: None,
            parked: None,
            facts: InventoryFacts::default(),
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct CachedJournalProjection {
    written_at_epoch_sec: i64,
    canonical_journal_dir: String,
    ledger_root: String,
    review_clearance: String,
    journal_digest: String,
    ledger_digest: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    foreign_targets: Vec<ForeignTarget>,
    foreign_digest: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    racy_journal_files: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    racy_ledger_files: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    racy_foreign_files: BTreeMap<String, String>,
    pub(super) ledger: CachedLedgerSummary,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) active_lanes: Vec<CachedActiveLane>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) workbench_events: Vec<JournalEvent>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) questions_with_disposition: Vec<WorkspaceQuestion>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) open_questions: Vec<OpenQuestion>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) memories: Vec<CachedMemoryEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) pins: Vec<pins::CachedPinRow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) tail_lines: Vec<String>,
    #[serde(default)]
    pub(super) tail_complete: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) hot_open_items: Vec<CachedInventoryItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) hot_recent_items: Vec<CachedInventoryItem>,
    #[serde(default)]
    pub(super) hot_recent_complete: bool,
}

/// Inputs collected during a cold projection to populate the derived cache.
pub(super) struct ProjectionSnapshot {
    pub(super) ledger: CachedLedgerSummary,
    pub(super) foreign_targets: Vec<ForeignTarget>,
    pub(super) active_lanes: Vec<CachedActiveLane>,
    pub(super) workbench_events: Vec<JournalEvent>,
    pub(super) questions_with_disposition: Vec<WorkspaceQuestion>,
    pub(super) open_questions: Vec<OpenQuestion>,
    pub(super) memories: Vec<CachedMemoryEntry>,
    pub(super) pins: Vec<pins::CachedPinRow>,
    pub(super) tail_lines: Vec<String>,
    pub(super) tail_complete: bool,
    pub(super) hot_open_items: Vec<CachedInventoryItem>,
    pub(super) hot_recent_items: Vec<CachedInventoryItem>,
    pub(super) hot_recent_complete: bool,
    /// Pre-hashed artifact bodies (relative to `hot`, e.g. `"hot/<file>"`)
    /// already read during projection, reused for racy-timestamp digests.
    pub(super) known_journal_digests: HashMap<String, String>,
}

pub(super) fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn cache_dir(store: &Store) -> PathBuf {
    store.root.join("cache")
}

fn cache_path(store: &Store) -> PathBuf {
    cache_dir(store).join(CACHE_FILENAME)
}

fn not_symlink_dir(path: &Path) -> bool {
    match fs::symlink_metadata(path) {
        Ok(meta) => !meta.file_type().is_symlink() && meta.is_dir(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
        Err(_) => false,
    }
}

fn path_chain_without_symlinks(root: &Path) -> bool {
    let cache = root.join("cache");
    not_symlink_dir(root) && not_symlink_dir(&cache)
}

fn open_file_nofollow(path: &Path) -> Option<(Vec<u8>, (i64, i64))> {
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
    let mut bytes = Vec::with_capacity(meta.len().min(16 * 1024 * 1024) as usize);
    file.read_to_end(&mut bytes).ok()?;
    Some((bytes, mtime))
}

fn read_file_nofollow_bytes(path: &Path) -> Option<Vec<u8>> {
    open_file_nofollow(path).map(|(bytes, _)| bytes)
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

#[derive(Clone, Copy)]
struct FileStat {
    len: u64,
    ino: u64,
    mtime_sec: i64,
    mtime_nsec: i64,
    ctime_sec: i64,
    ctime_nsec: i64,
}

impl FileStat {
    fn from_meta(meta: &fs::Metadata) -> Self {
        Self {
            len: meta.len(),
            ino: meta.ino(),
            mtime_sec: meta.mtime(),
            mtime_nsec: meta.mtime_nsec(),
            ctime_sec: meta.ctime(),
            ctime_nsec: meta.ctime_nsec(),
        }
    }

    fn feed(&self, hasher: &mut Sha256) {
        hasher.update(self.len.to_le_bytes());
        hasher.update(self.ino.to_le_bytes());
        hasher.update(self.mtime_sec.to_le_bytes());
        hasher.update(self.mtime_nsec.to_le_bytes());
        hasher.update(self.ctime_sec.to_le_bytes());
        hasher.update(self.ctime_nsec.to_le_bytes());
    }

    fn is_racy_against(&self, cutoff: (i64, i64)) -> bool {
        (self.mtime_sec, self.mtime_nsec) >= cutoff || (self.ctime_sec, self.ctime_nsec) >= cutoff
    }
}

enum ScanMode<'a> {
    Validate {
        cache_mtime: (i64, i64),
        expected_racy: &'a BTreeMap<String, String>,
    },
    Record {
        write_cutoff: (i64, i64),
        known_digests: Option<&'a HashMap<String, String>>,
        always_record_keys: &'a HashSet<String>,
        racy_out: BTreeMap<String, String>,
    },
}

impl<'a> ScanMode<'a> {
    fn check_or_record(&mut self, key: &str, path: &Path, stat: FileStat) -> bool {
        match self {
            ScanMode::Validate {
                cache_mtime,
                expected_racy,
            } => {
                if !stat.is_racy_against(*cache_mtime) {
                    return true;
                }
                let Some(expected) = expected_racy.get(key) else {
                    return false;
                };
                let Some(bytes) = read_file_nofollow_bytes(path) else {
                    return false;
                };
                &sha256_hex(&bytes) == expected
            }
            ScanMode::Record {
                write_cutoff,
                known_digests,
                always_record_keys,
                racy_out,
            } => {
                if !stat.is_racy_against(*write_cutoff) && !always_record_keys.contains(key) {
                    return true;
                }
                let digest = known_digests
                    .and_then(|map| map.get(key).cloned())
                    .or_else(|| read_file_nofollow_bytes(path).map(|b| sha256_hex(&b)));
                let Some(digest) = digest else {
                    return false;
                };
                racy_out.insert(key.to_string(), digest);
                true
            }
        }
    }
}

/// Stat one optional regular file, rejecting symlinks and non-regular files.
fn scan_optional_file(
    hasher: &mut Sha256,
    tag: &[u8],
    key: &str,
    path: &Path,
    mode: &mut ScanMode<'_>,
) -> bool {
    hasher.update(tag);
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_file() {
                return false;
            }
            let stat = FileStat::from_meta(&meta);
            hasher.update([1u8]);
            stat.feed(hasher);
            mode.check_or_record(key, path, stat)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            hasher.update([0u8]);
            true
        }
        Err(_) => false,
    }
}

/// Scan regular files in `dir` matching `include_name`, sorted by name.
/// Rejects symlinks (both on `dir` and on matching files).
fn scan_dir_matching(
    hasher: &mut Sha256,
    tag: &[u8],
    key_prefix: &str,
    dir: &Path,
    include_name: impl Fn(&str) -> bool,
    reject_non_file_matches: bool,
    mode: &mut ScanMode<'_>,
) -> bool {
    hasher.update(tag);
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return false;
            }
            hasher.update([1u8]);
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            hasher.update([0u8]);
            return true;
        }
        Err(_) => return false,
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    let mut files: Vec<(String, PathBuf, FileStat)> = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else {
            return false;
        };
        let Ok(ft) = entry.file_type() else {
            return false;
        };
        let os_name = entry.file_name();
        let Some(name) = os_name.to_str() else {
            return false;
        };
        if !include_name(name) {
            continue;
        }
        if ft.is_symlink() {
            return false;
        }
        if !ft.is_file() {
            if reject_non_file_matches {
                return false;
            }
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            return false;
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            return false;
        }
        files.push((name.to_string(), entry.path(), FileStat::from_meta(&meta)));
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    hasher.update((files.len() as u64).to_le_bytes());
    for (name, path, stat) in files {
        hash_str(hasher, b"f", &name);
        stat.feed(hasher);
        let key = format!("{key_prefix}/{name}");
        if !mode.check_or_record(&key, &path, stat) {
            return false;
        }
    }
    true
}

fn scan_change_events_dir(
    root: &Path,
    change_id: &str,
    mode: &mut ScanMode<'_>,
) -> Option<[u8; 32]> {
    let mut hasher = Sha256::new();
    hash_str(&mut hasher, b"chg", change_id);
    let change_dir = root.join("changes").join(change_id);
    match fs::symlink_metadata(&change_dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return None;
            }
            hasher.update([1u8]);
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            hasher.update([0u8]);
            return Some(hasher.finalize().into());
        }
        Err(_) => return None,
    }
    let events_dir = change_dir.join("events");
    let prefix = format!("changes/{change_id}/events");
    if !scan_dir_matching(
        &mut hasher,
        b"ev",
        &prefix,
        &events_dir,
        |name| name.ends_with(".json"),
        false,
        mode,
    ) {
        return None;
    }
    Some(hasher.finalize().into())
}

fn scan_replicas_tree(hasher: &mut Sha256, root: &Path, mode: &mut ScanMode<'_>) -> bool {
    let replicas_dir = root.join("replicas");
    hasher.update(b"rep");
    match fs::symlink_metadata(&replicas_dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return false;
            }
            hasher.update([1u8]);
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            hasher.update([0u8]);
            return true;
        }
        Err(_) => return false,
    }
    let Ok(entries) = fs::read_dir(&replicas_dir) else {
        return false;
    };
    let mut subdirs: Vec<String> = Vec::new();
    let mut files: Vec<(String, PathBuf, FileStat)> = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else {
            return false;
        };
        let Ok(ft) = entry.file_type() else {
            return false;
        };
        if ft.is_symlink() {
            return false;
        }
        let os_name = entry.file_name();
        let Some(name) = os_name.to_str() else {
            return false;
        };
        if ft.is_dir() {
            subdirs.push(name.to_string());
        } else if ft.is_file() {
            let Ok(meta) = entry.metadata() else {
                return false;
            };
            if meta.file_type().is_symlink() || !meta.is_file() {
                return false;
            }
            files.push((name.to_string(), entry.path(), FileStat::from_meta(&meta)));
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    subdirs.sort();
    hasher.update((files.len() as u64).to_le_bytes());
    for (name, path, stat) in files {
        hash_str(hasher, b"rf", &name);
        stat.feed(hasher);
        let key = format!("replicas/{name}");
        if !mode.check_or_record(&key, &path, stat) {
            return false;
        }
    }
    hasher.update((subdirs.len() as u64).to_le_bytes());
    for sub in subdirs {
        hash_str(hasher, b"rd", &sub);
        let sub_path = replicas_dir.join(&sub);
        let prefix = format!("replicas/{sub}");
        if !scan_dir_matching(hasher, b"rs", &prefix, &sub_path, |_| true, false, mode) {
            return false;
        }
    }
    true
}

fn fingerprint_journal(hot: &Path, mode: &mut ScanMode<'_>) -> Option<String> {
    let mut hasher = Sha256::new();
    hasher.update(b"arc-journal-fingerprint/1");
    hasher.update(CACHE_VERSION.to_le_bytes());

    if !scan_optional_file(
        &mut hasher,
        b"events",
        "events.jsonl",
        &hot.join("events.jsonl"),
        mode,
    ) {
        return None;
    }
    if !scan_optional_file(
        &mut hasher,
        b"bindings",
        "bindings.jsonl",
        &hot.join("bindings.jsonl"),
        mode,
    ) {
        return None;
    }
    if !scan_dir_matching(
        &mut hasher,
        b"hot",
        "hot",
        hot,
        |name| parse_artifact_name(name).is_some(),
        true,
        mode,
    ) {
        return None;
    }
    let archive = super::archive_dir(hot);
    if !scan_dir_matching(
        &mut hasher,
        b"archive",
        "archive",
        &archive,
        |name| parse_artifact_name(name).is_some(),
        true,
        mode,
    ) {
        return None;
    }
    let transitions = hot.join(".transitions");
    if !scan_dir_matching(
        &mut hasher,
        b"transitions",
        ".transitions",
        &transitions,
        |_| true,
        false,
        mode,
    ) {
        return None;
    }
    let exchange_dir = hot.join(super::EXCHANGE_DIR);
    match fs::symlink_metadata(&exchange_dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return None;
            }
            hasher.update(b"exchd1");
            if !scan_optional_file(
                &mut hasher,
                b"exch_pending",
                "exchange/pending.json",
                &exchange_dir.join("pending.json"),
                mode,
            ) {
                return None;
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            hasher.update(b"exchd0");
        }
        Err(_) => return None,
    }
    Some(hex::encode(hasher.finalize()))
}

type ValidateSpec<'a> = ((i64, i64), &'a BTreeMap<String, String>);
type ChangeScanOutcome = ([u8; 32], BTreeMap<String, String>);

fn fingerprint_ledger(
    store: &Store,
    validate: Option<ValidateSpec<'_>>,
    write_cutoff: (i64, i64),
) -> Option<(String, BTreeMap<String, String>)> {
    if !not_symlink_dir(&store.root) {
        return None;
    }
    let empty_always = HashSet::new();
    let mut mode = match validate {
        Some((cache_mtime, expected_racy)) => ScanMode::Validate {
            cache_mtime,
            expected_racy,
        },
        None => ScanMode::Record {
            write_cutoff,
            known_digests: None,
            always_record_keys: &empty_always,
            racy_out: BTreeMap::new(),
        },
    };

    let mut hasher = Sha256::new();
    hasher.update(b"arc-ledger-fingerprint/1");
    hasher.update(CACHE_VERSION.to_le_bytes());
    hash_str(&mut hasher, b"repo", &store.repository_id);
    hash_str(&mut hasher, b"clearance", store.review_clearance.as_str());
    let data_dir_env =
        std::env::var_os("ARC_DATA_DIR").map(|value| value.to_string_lossy().into_owned());
    hash_opt_str(&mut hasher, b"env_data", data_dir_env.as_deref());

    if !scan_optional_file(
        &mut hasher,
        b"cfg",
        "config.json",
        &store.root.join("config.json"),
        &mut mode,
    ) {
        return None;
    }
    if let Some(policy_path) = &store.operator_policy_path {
        hash_str(&mut hasher, b"polp", &policy_path.to_string_lossy());
        if !scan_optional_file(
            &mut hasher,
            b"pol",
            "operator-policy.toml",
            policy_path,
            &mut mode,
        ) {
            return None;
        }
    } else {
        hasher.update(b"poln");
    }
    if !scan_dir_matching(
        &mut hasher,
        b"repo_ev",
        "repository/events",
        &store.root.join("repository").join("events"),
        |name| name.ends_with(".json"),
        false,
        &mut mode,
    ) {
        return None;
    }
    if !scan_dir_matching(
        &mut hasher,
        b"imp",
        "imports",
        &store.root.join("imports"),
        |name| name.ends_with(".json"),
        false,
        &mut mode,
    ) {
        return None;
    }
    if !scan_replicas_tree(&mut hasher, &store.root, &mut mode) {
        return None;
    }

    // Enumerate change directories.
    let changes_dir = store.root.join("changes");
    let mut change_ids: Vec<String> = Vec::new();
    match fs::symlink_metadata(&changes_dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return None;
            }
            hasher.update(b"chgd1");
            let entries = fs::read_dir(&changes_dir).ok()?;
            for entry in entries {
                let entry = entry.ok()?;
                let ft = entry.file_type().ok()?;
                if ft.is_symlink() {
                    return None;
                }
                if !ft.is_dir() {
                    continue;
                }
                let os_name = entry.file_name();
                let name = os_name.to_str()?;
                if crate::ids::validate_id_component(name).is_err() {
                    return None;
                }
                change_ids.push(name.to_string());
            }
            change_ids.sort();
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            hasher.update(b"chgd0");
        }
        Err(_) => return None,
    }

    hasher.update((change_ids.len() as u64).to_le_bytes());

    let mut racy_out = match mode {
        ScanMode::Record { racy_out, .. } => racy_out,
        ScanMode::Validate { .. } => BTreeMap::new(),
    };

    const CHANGES_PER_THREAD: usize = 64;
    let workers = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(8)
        .min(change_ids.len() / CHANGES_PER_THREAD);

    if workers <= 1 {
        let mut local_mode = match validate {
            Some((cache_mtime, expected_racy)) => ScanMode::Validate {
                cache_mtime,
                expected_racy,
            },
            None => ScanMode::Record {
                write_cutoff,
                known_digests: None,
                always_record_keys: &empty_always,
                racy_out: BTreeMap::new(),
            },
        };
        for change_id in &change_ids {
            let digest = scan_change_events_dir(&store.root, change_id, &mut local_mode)?;
            hasher.update(digest);
        }
        if let ScanMode::Record {
            racy_out: extra, ..
        } = local_mode
        {
            racy_out.extend(extra);
        }
    } else {
        let next = std::sync::atomic::AtomicUsize::new(0);
        let results: Vec<std::sync::Mutex<Option<Option<ChangeScanOutcome>>>> =
            change_ids.iter().map(|_| Default::default()).collect();
        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| loop {
                    let at = next.fetch_add(1, Ordering::Relaxed);
                    let Some(change_id) = change_ids.get(at) else {
                        break;
                    };
                    let mut local_mode = match validate {
                        Some((cache_mtime, expected_racy)) => ScanMode::Validate {
                            cache_mtime,
                            expected_racy,
                        },
                        None => ScanMode::Record {
                            write_cutoff,
                            known_digests: None,
                            always_record_keys: &empty_always,
                            racy_out: BTreeMap::new(),
                        },
                    };
                    let outcome = scan_change_events_dir(&store.root, change_id, &mut local_mode)
                        .map(|digest| {
                            let extra = match local_mode {
                                ScanMode::Record { racy_out, .. } => racy_out,
                                ScanMode::Validate { .. } => BTreeMap::new(),
                            };
                            (digest, extra)
                        });
                    *results[at]
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(outcome);
                });
            }
        });
        for slot in results {
            let (digest, extra) = slot
                .into_inner()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .flatten()?;
            hasher.update(digest);
            racy_out.extend(extra);
        }
    }

    Some((hex::encode(hasher.finalize()), racy_out))
}

fn fingerprint_foreign_targets(
    targets: &[ForeignTarget],
    mode: &mut ScanMode<'_>,
) -> Option<String> {
    let mut hasher = Sha256::new();
    hasher.update(b"arc-foreign-promotions-fingerprint/1");
    hasher.update(CACHE_VERSION.to_le_bytes());
    hasher.update((targets.len() as u64).to_le_bytes());

    let mut by_anchor: BTreeMap<&str, Vec<(&str, &str)>> = BTreeMap::new();
    for target in targets {
        by_anchor
            .entry(target.anchor.as_str())
            .or_default()
            .push((target.repository_id.as_str(), target.change_id.as_str()));
    }

    for (anchor_index, (anchor, items)) in by_anchor.into_iter().enumerate() {
        hash_str(&mut hasher, b"anc", anchor);
        let anchor_path = Path::new(anchor);
        let resolved_root = Store::resolve_root(anchor_path).ok();
        let resolved_str = resolved_root
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned());
        hash_opt_str(&mut hasher, b"root", resolved_str.as_deref());

        let Some(root) = resolved_root else {
            continue;
        };
        if !not_symlink_dir(&root) {
            return None;
        }
        let prefix = format!("f{anchor_index}");
        if !scan_optional_file(
            &mut hasher,
            b"fcfg",
            &format!("{prefix}/config.json"),
            &root.join("config.json"),
            mode,
        ) {
            return None;
        }
        if let Ok(policy_path) = crate::policy::operator_path(anchor_path) {
            hash_str(&mut hasher, b"fpolp", &policy_path.to_string_lossy());
            if !scan_optional_file(
                &mut hasher,
                b"fpol",
                &format!("{prefix}/operator-policy.toml"),
                &policy_path,
                mode,
            ) {
                return None;
            }
        }
        if !scan_dir_matching(
            &mut hasher,
            b"frep",
            &format!("{prefix}/repository/events"),
            &root.join("repository").join("events"),
            |name| name.ends_with(".json"),
            false,
            mode,
        ) {
            return None;
        }
        if !scan_dir_matching(
            &mut hasher,
            b"fimp",
            &format!("{prefix}/imports"),
            &root.join("imports"),
            |name| name.ends_with(".json"),
            false,
            mode,
        ) {
            return None;
        }
        if !scan_replicas_tree(&mut hasher, &root, mode) {
            return None;
        }

        let mut unique_changes: BTreeSet<&str> = BTreeSet::new();
        for (repo_id, change_id) in items {
            hash_str(&mut hasher, b"frid", repo_id);
            hash_str(&mut hasher, b"fcid", change_id);
            unique_changes.insert(change_id);
        }
        for change_id in unique_changes {
            if crate::ids::validate_id_component(change_id).is_err() {
                return None;
            }
            let events_dir = root.join("changes").join(change_id).join("events");
            if !scan_dir_matching(
                &mut hasher,
                b"fchev",
                &format!("{prefix}/changes/{change_id}/events"),
                &events_dir,
                |name| name.ends_with(".json"),
                false,
                mode,
            ) {
                return None;
            }
        }
    }

    Some(hex::encode(hasher.finalize()))
}

pub(super) fn collect_foreign_targets(events: &[JournalEvent]) -> Vec<ForeignTarget> {
    let mut set: BTreeSet<ForeignTarget> = BTreeSet::new();
    for event in events {
        if event.event != "promoted" || !event.known() {
            continue;
        }
        let Some(ForeignPromotion {
            repository_id,
            change_id,
            anchor: Some(anchor),
            ..
        }) = event.promotion.as_ref()
        else {
            continue;
        };
        set.insert(ForeignTarget {
            anchor: anchor.clone(),
            repository_id: repository_id.clone(),
            change_id: change_id.clone(),
        });
    }
    set.into_iter().collect()
}

/// Attempt to read and validate the derived projection cache for `(store, hot)`.
/// Returns `None` on any miss, staleness, corruption, or symlink safety check.
pub(super) fn read(store: &Store, hot: &Path) -> Option<CachedJournalProjection> {
    if !path_chain_without_symlinks(&store.root) {
        crate::perf::cache("journal_projection", false);
        return None;
    }
    let path = cache_path(store);
    let Some((bytes, cache_mtime)) = open_file_nofollow(&path) else {
        crate::perf::cache("journal_projection", false);
        return None;
    };
    let Ok(mut envelope) = serde_json::from_slice::<CacheEnvelope>(&bytes) else {
        crate::perf::cache("journal_projection", false);
        return None;
    };
    if envelope.version != CACHE_VERSION {
        crate::perf::cache("journal_projection", false);
        return None;
    }
    let canonical_hot = super::canonical_dir(hot).display().to_string();
    let canonical_root = super::canonical_dir(&store.root).display().to_string();
    let Some(entry) = envelope.entries.remove(&canonical_hot) else {
        crate::perf::cache("journal_projection", false);
        return None;
    };
    if entry.canonical_journal_dir != canonical_hot
        || entry.ledger_root != canonical_root
        || entry.review_clearance != store.review_clearance.as_str()
    {
        crate::perf::cache("journal_projection", false);
        return None;
    }

    let mut journal_mode = ScanMode::Validate {
        cache_mtime,
        expected_racy: &entry.racy_journal_files,
    };
    let Some(journal_digest) = fingerprint_journal(hot, &mut journal_mode) else {
        crate::perf::cache("journal_projection", false);
        return None;
    };
    if journal_digest != entry.journal_digest {
        crate::perf::cache("journal_projection", false);
        return None;
    }

    let Some((ledger_digest, _)) =
        fingerprint_ledger(store, Some((cache_mtime, &entry.racy_ledger_files)), (0, 0))
    else {
        crate::perf::cache("journal_projection", false);
        return None;
    };
    if ledger_digest != entry.ledger_digest {
        crate::perf::cache("journal_projection", false);
        return None;
    }

    let mut foreign_mode = ScanMode::Validate {
        cache_mtime,
        expected_racy: &entry.racy_foreign_files,
    };
    let Some(foreign_digest) =
        fingerprint_foreign_targets(&entry.foreign_targets, &mut foreign_mode)
    else {
        crate::perf::cache("journal_projection", false);
        return None;
    };
    if foreign_digest != entry.foreign_digest {
        crate::perf::cache("journal_projection", false);
        return None;
    }

    crate::perf::cache("journal_projection", true);
    Some(entry)
}

/// Best-effort atomic write of the derived projection cache for `(store, hot)`.
pub(super) fn write(store: &Store, hot: &Path, snapshot: ProjectionSnapshot) {
    if !path_chain_without_symlinks(&store.root) {
        return;
    }
    let now_sec = Utc::now().timestamp();
    let write_cutoff = (now_sec.saturating_sub(RACY_WRITE_WINDOW_SECS), 0);

    let mut always_journal = HashSet::new();
    always_journal.insert("events.jsonl".to_string());
    always_journal.insert("bindings.jsonl".to_string());
    always_journal.insert("exchange/pending.json".to_string());
    let mut journal_mode = ScanMode::Record {
        write_cutoff,
        known_digests: Some(&snapshot.known_journal_digests),
        always_record_keys: &always_journal,
        racy_out: BTreeMap::new(),
    };
    let Some(journal_digest) = fingerprint_journal(hot, &mut journal_mode) else {
        return;
    };
    let racy_journal_files = match journal_mode {
        ScanMode::Record { racy_out, .. } => racy_out,
        ScanMode::Validate { .. } => BTreeMap::new(),
    };

    let Some((ledger_digest, racy_ledger_files)) = fingerprint_ledger(store, None, write_cutoff)
    else {
        return;
    };

    let empty_always = HashSet::new();
    let mut foreign_mode = ScanMode::Record {
        write_cutoff,
        known_digests: None,
        always_record_keys: &empty_always,
        racy_out: BTreeMap::new(),
    };
    let Some(foreign_digest) =
        fingerprint_foreign_targets(&snapshot.foreign_targets, &mut foreign_mode)
    else {
        return;
    };
    let racy_foreign_files = match foreign_mode {
        ScanMode::Record { racy_out, .. } => racy_out,
        ScanMode::Validate { .. } => BTreeMap::new(),
    };

    let canonical_hot = super::canonical_dir(hot).display().to_string();
    let canonical_root = super::canonical_dir(&store.root).display().to_string();
    let entry = CachedJournalProjection {
        written_at_epoch_sec: now_sec,
        canonical_journal_dir: canonical_hot.clone(),
        ledger_root: canonical_root,
        review_clearance: store.review_clearance.as_str().to_string(),
        journal_digest,
        ledger_digest,
        foreign_targets: snapshot.foreign_targets,
        foreign_digest,
        racy_journal_files,
        racy_ledger_files,
        racy_foreign_files,
        ledger: snapshot.ledger,
        active_lanes: snapshot.active_lanes,
        workbench_events: snapshot.workbench_events,
        questions_with_disposition: snapshot.questions_with_disposition,
        open_questions: snapshot.open_questions,
        memories: snapshot.memories,
        pins: snapshot.pins,
        tail_lines: snapshot.tail_lines,
        tail_complete: snapshot.tail_complete,
        hot_open_items: snapshot.hot_open_items,
        hot_recent_items: snapshot.hot_recent_items,
        hot_recent_complete: snapshot.hot_recent_complete,
    };

    let path = cache_path(store);
    let mut envelope = open_file_nofollow(&path)
        .and_then(|(bytes, _)| serde_json::from_slice::<CacheEnvelope>(&bytes).ok())
        .filter(|env| env.version == CACHE_VERSION)
        .unwrap_or_else(|| CacheEnvelope {
            version: CACHE_VERSION,
            entries: BTreeMap::new(),
        });
    envelope.entries.insert(canonical_hot.clone(), entry);
    while envelope.entries.len() > MAX_ENTRIES {
        let oldest_key = envelope
            .entries
            .iter()
            .filter(|(k, _)| k.as_str() != canonical_hot.as_str())
            .min_by_key(|(_, v)| v.written_at_epoch_sec)
            .map(|(k, _)| k.clone());
        let Some(oldest_key) = oldest_key else {
            break;
        };
        envelope.entries.remove(&oldest_key);
    }

    let Ok(bytes) = serde_json::to_vec(&envelope) else {
        return;
    };
    let dir = cache_dir(store);
    if fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .is_err()
        || !path_chain_without_symlinks(&store.root)
    {
        return;
    }
    let seq = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
    let staged = dir.join(format!(
        ".{CACHE_FILENAME}.{}.{seq}.tmp",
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
        if fs::rename(&staged, &path).is_err() {
            let _ = fs::remove_file(&staged);
        }
    } else {
        let _ = fs::remove_file(&staged);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    fn empty_snapshot(known_digests: HashMap<String, String>) -> ProjectionSnapshot {
        ProjectionSnapshot {
            ledger: CachedLedgerSummary {
                rewrites: CachedRewriteMap::default(),
                open_changes: Vec::new(),
                promotions_by_file: BTreeMap::new(),
                citations_by_file: BTreeMap::new(),
                foreign_promotions_by_file: BTreeMap::new(),
            },
            foreign_targets: Vec::new(),
            active_lanes: Vec::new(),
            workbench_events: Vec::new(),
            questions_with_disposition: Vec::new(),
            open_questions: Vec::new(),
            memories: Vec::new(),
            pins: Vec::new(),
            tail_lines: Vec::new(),
            tail_complete: true,
            hot_open_items: Vec::new(),
            hot_recent_items: Vec::new(),
            hot_recent_complete: true,
            known_journal_digests: known_digests,
        }
    }

    fn init_store(root: &Path) -> Store {
        fs::create_dir_all(root).unwrap();
        let cfg = serde_json::json!({
            "schema_version": 1,
            "repository_id": "repo-test-1",
            "created_at": "2026-01-01T00:00:00Z",
        });
        fs::write(root.join("config.json"), serde_json::to_vec(&cfg).unwrap()).unwrap();
        Store::open_at(root).unwrap().unwrap()
    }

    #[test]
    fn projection_cache_validates_same_tick_racy_edit_symlink_corrupt_and_readonly() {
        let tmp = tempfile::tempdir().unwrap();
        let store = init_store(&tmp.path().join("ledger"));
        let journal_a = tmp.path().join("journal-a");
        let journal_b = tmp.path().join("journal-b");
        fs::create_dir_all(&journal_a).unwrap();
        fs::create_dir_all(&journal_b).unwrap();

        let art_name = "20261213T000000Z-racy-todo.md";
        let art_path = journal_a.join(art_name);
        let initial = "# Title AAAA\n\nBody.\n";
        fs::write(&art_path, initial).unwrap();
        fs::write(journal_a.join("events.jsonl"), "").unwrap();

        let mut digests = HashMap::new();
        digests.insert(format!("hot/{art_name}"), sha256_hex(initial.as_bytes()));
        write(&store, &journal_a, empty_snapshot(digests));

        // Warm hit immediately (same filesystem tick).
        assert!(
            read(&store, &journal_a).is_some(),
            "expected warm cache hit"
        );

        // Another journal directory (e.g., ARC_JOURNAL_DIR override) never collides.
        assert!(
            read(&store, &journal_b).is_none(),
            "different canonical journal dir must miss"
        );
        write(&store, &journal_b, empty_snapshot(HashMap::new()));
        assert!(
            read(&store, &journal_a).is_some(),
            "journal_a entry stays intact beside journal_b"
        );
        assert!(
            read(&store, &journal_b).is_some(),
            "journal_b entry is independently cached"
        );

        // Same-tick in-place edit with identical length invalidates immediately via SHA-256 fallback.
        let edited = "# Title BBBB\n\nBody.\n";
        assert_eq!(initial.len(), edited.len());
        fs::write(&art_path, edited).unwrap();
        assert!(
            read(&store, &journal_a).is_none(),
            "same-tick same-length artifact edit must invalidate cache"
        );

        // Corrupt JSON falls back silently.
        let path = cache_path(&store);
        fs::write(&path, b"{not valid json").unwrap();
        assert!(read(&store, &journal_a).is_none());

        // Symlinked cache file is refused via O_NOFOLLOW.
        let outside = tmp.path().join("outside.json");
        fs::write(&outside, b"{}").unwrap();
        fs::remove_file(&path).unwrap();
        symlink(&outside, &path).unwrap();
        assert!(read(&store, &journal_a).is_none());
        fs::remove_file(&path).unwrap();

        // Read-only cache directory fails write silently without error.
        let dir = cache_dir(&store);
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
        write(&store, &journal_a, empty_snapshot(HashMap::new()));
        assert!(read(&store, &journal_a).is_none());
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();

        // An unsettled exchange pending marker invalidates a warm cache entry.
        write(&store, &journal_a, empty_snapshot(HashMap::new()));
        assert!(read(&store, &journal_a).is_some());
        let exchange_dir = journal_a.join(super::super::EXCHANGE_DIR);
        fs::create_dir_all(&exchange_dir).unwrap();
        fs::write(exchange_dir.join("pending.json"), b"{}").unwrap();
        assert!(
            read(&store, &journal_a).is_none(),
            "pending exchange marker must invalidate cached journal projection"
        );
    }
}
