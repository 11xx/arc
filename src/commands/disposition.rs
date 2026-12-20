//! Non-authoritative disposition evidence for stale or drifted open changes
//! and aged actionable journal todos and handoffs.
//!
//! Every emitted row carries pure facts plus copyable commands and sets
//! `authoritative: false`. Nothing here authorizes integration, closure, or
//! automatic drop/continue decisions.

use crate::gitio;
use crate::model::Closure;
use crate::state::{claim_timing_at, ChangeState};
use chrono::{DateTime, Utc};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

pub const STALE_CHANGE_DAYS: u64 = 7;
pub const STALE_ARTIFACT_DAYS: u64 = 14;
const MAX_OVERLAP_PATHS: usize = 5;
const MAX_SUPERSESSION_CANDIDATES: usize = 3;
const MAX_INTEGRATED_DIFF_SCANS: usize = 20;
const SECS_PER_DAY: i64 = 86_400;

/// Advisory disposition evidence projected alongside `arc catchup`.
#[derive(Debug, Clone, Serialize)]
pub struct DispositionEvidence {
    /// Always `false`: evidence never authorizes drop, continue, or closure.
    pub authoritative: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<ChangeDisposition>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<ArtifactDisposition>,
}

impl DispositionEvidence {
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty() && self.artifacts.is_empty()
    }
}

/// Evidence about an open change that is stale, drifted, or has candidates
/// suggesting prior integration of overlapping work.
#[derive(Debug, Clone, Serialize)]
pub struct ChangeDisposition {
    pub change_id: String,
    pub slug: String,
    pub title: String,
    pub age_days: u64,
    /// `live`, `stale`, or `unclaimed`.
    pub claim_liveness: &'static str,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_drift_commits: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub target_path_overlap: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supersession_candidates: Vec<SupersessionCandidate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range_diff_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suggested_commands: Vec<String>,
}

/// An integrated change sharing framing references or touched files with an
/// open change.
#[derive(Debug, Clone, Serialize)]
pub struct SupersessionCandidate {
    pub change_id: String,
    pub reasons: Vec<String>,
}

/// Evidence about an actionable journal `todo` or `handoff` aged past the
/// review threshold.
#[derive(Debug, Clone, Serialize)]
pub struct ArtifactDisposition {
    pub file: String,
    pub kind: String,
    pub age_days: u64,
    pub claimed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supersession_candidates: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suggested_commands: Vec<String>,
}

struct GitCache<'a> {
    cwd: &'a Path,
    has_git: bool,
    branch_heads: HashMap<String, Option<String>>,
    ahead_counts: HashMap<(String, String), Option<usize>>,
    diff_paths: HashMap<(String, String), Option<Vec<String>>>,
    integrated_paths: HashMap<String, Option<Vec<String>>>,
    integrated_diff_scans: usize,
}

impl<'a> GitCache<'a> {
    fn new(cwd: &'a Path, has_git: bool) -> Self {
        Self {
            cwd,
            has_git,
            branch_heads: HashMap::new(),
            ahead_counts: HashMap::new(),
            diff_paths: HashMap::new(),
            integrated_paths: HashMap::new(),
            integrated_diff_scans: 0,
        }
    }

    fn branch_head(&mut self, branch: &str) -> Option<String> {
        if !self.has_git || branch.trim().is_empty() {
            return None;
        }
        if let Some(cached) = self.branch_heads.get(branch) {
            return cached.clone();
        }
        let head = gitio::branch_head(self.cwd, branch).ok();
        self.branch_heads.insert(branch.to_string(), head.clone());
        head
    }

    fn ahead_count(&mut self, base: &str, head: &str) -> Option<usize> {
        if !self.has_git || base.is_empty() || head.is_empty() {
            return None;
        }
        if base == head {
            return Some(0);
        }
        let key = (base.to_string(), head.to_string());
        if let Some(cached) = self.ahead_counts.get(&key) {
            return *cached;
        }
        let count = gitio::ahead_count(self.cwd, base, head).ok();
        self.ahead_counts.insert(key, count);
        count
    }

    fn changed_paths(&mut self, base: &str, head: &str) -> Option<Vec<String>> {
        if !self.has_git || base.is_empty() || head.is_empty() || base == head {
            return None;
        }
        let key = (base.to_string(), head.to_string());
        if let Some(cached) = self.diff_paths.get(&key) {
            return cached.clone();
        }
        let paths = gitio::changed_paths(self.cwd, base, head).ok();
        self.diff_paths.insert(key, paths.clone());
        paths
    }

    fn change_paths(&mut self, state: &ChangeState) -> Vec<String> {
        if let Some(patchset) = state.latest_patchset() {
            if let Some(footprint) = &patchset.footprint {
                if !footprint.paths.is_empty() {
                    return footprint.paths.clone();
                }
            }
            if !patchset.head.is_empty() && patchset.head != patchset.base {
                return self
                    .changed_paths(&patchset.base, &patchset.head)
                    .unwrap_or_default();
            }
            if !patchset.head.is_empty() && patchset.head != state.base {
                return self
                    .changed_paths(&state.base, &patchset.head)
                    .unwrap_or_default();
            }
            return Vec::new();
        }
        let Some(head) = self.branch_head(&state.branch) else {
            return Vec::new();
        };
        if head == state.base {
            return Vec::new();
        }
        self.changed_paths(&state.base, &head).unwrap_or_default()
    }

    fn integrated_paths(&mut self, state: &ChangeState) -> Vec<String> {
        if let Some(cached) = self.integrated_paths.get(&state.change_id) {
            return cached.clone().unwrap_or_default();
        }
        let from_footprint = state
            .latest_patchset()
            .and_then(|patchset| patchset.footprint.as_ref())
            .filter(|footprint| !footprint.paths.is_empty())
            .map(|footprint| footprint.paths.clone());
        let paths = if let Some(paths) = from_footprint {
            Some(paths)
        } else if self.has_git && self.integrated_diff_scans < MAX_INTEGRATED_DIFF_SCANS {
            let pair = if let Some(patchset) = state.latest_patchset() {
                Some((patchset.base.as_str(), patchset.head.as_str()))
            } else if let Some(closure) = &state.closure {
                let base = closure
                    .range_base
                    .as_deref()
                    .or(closure.target_before.as_deref())
                    .unwrap_or(state.base.as_str());
                closure
                    .source_head
                    .as_deref()
                    .or(closure.integrated_commit.as_deref())
                    .map(|head| (base, head))
            } else {
                None
            };
            match pair {
                Some((base, head)) if !base.is_empty() && !head.is_empty() && base != head => {
                    self.integrated_diff_scans += 1;
                    self.changed_paths(base, head)
                }
                _ => None,
            }
        } else {
            None
        };
        self.integrated_paths
            .insert(state.change_id.clone(), paths.clone());
        paths.unwrap_or_default()
    }
}

/// Collect bounded, non-authoritative disposition evidence for open changes and
/// open actionable journal `todo`/`handoff` artifacts.
pub(crate) fn collect(
    cwd: &Path,
    has_git: bool,
    states: &BTreeMap<String, ChangeState>,
    open_artifacts: &[crate::journal::ArtifactEntry],
    now: DateTime<Utc>,
) -> DispositionEvidence {
    let mut integrated: Vec<&ChangeState> = states
        .values()
        .filter(|state| {
            state
                .closure
                .as_ref()
                .is_some_and(|closure| closure.outcome == Closure::Integrated)
        })
        .collect();
    integrated.sort_by(|a, b| {
        let a_ts = a.closure.as_ref().map(|c| c.created_at);
        let b_ts = b.closure.as_ref().map(|c| c.created_at);
        b_ts.cmp(&a_ts).then_with(|| b.change_id.cmp(&a.change_id))
    });

    let integrated_ids: BTreeSet<&str> = integrated
        .iter()
        .map(|state| state.change_id.as_str())
        .collect();
    let artifact_citations = build_artifact_citations(&integrated);
    let mut cache = GitCache::new(cwd, has_git);

    let mut changes = Vec::new();
    for state in states.values().filter(|state| state.closure.is_none()) {
        if let Some(row) = evaluate_change(state, &integrated, &mut cache, now) {
            changes.push(row);
        }
    }
    changes.sort_by(|a, b| {
        (!b.supersession_candidates.is_empty())
            .cmp(&(!a.supersession_candidates.is_empty()))
            .then_with(|| b.age_days.cmp(&a.age_days))
            .then_with(|| {
                b.base_drift_commits
                    .unwrap_or(0)
                    .cmp(&a.base_drift_commits.unwrap_or(0))
            })
            .then_with(|| a.change_id.cmp(&b.change_id))
    });

    let mut artifacts = Vec::new();
    for entry in open_artifacts {
        if let Some(row) = evaluate_artifact(entry, &artifact_citations, &integrated_ids, now) {
            artifacts.push(row);
        }
    }
    artifacts.sort_by(|a, b| {
        (!b.supersession_candidates.is_empty())
            .cmp(&(!a.supersession_candidates.is_empty()))
            .then_with(|| b.age_days.cmp(&a.age_days))
            .then_with(|| a.file.cmp(&b.file))
    });

    DispositionEvidence {
        authoritative: false,
        changes,
        artifacts,
    }
}

fn evaluate_change(
    state: &ChangeState,
    integrated: &[&ChangeState],
    cache: &mut GitCache<'_>,
    now: DateTime<Utc>,
) -> Option<ChangeDisposition> {
    let last_activity = change_last_activity(state);
    let age_days = elapsed_days(last_activity, now);
    let liveness = claim_liveness(state, now);

    let target_head = cache.branch_head(&state.target_branch);
    let base_drift_commits = target_head
        .as_deref()
        .and_then(|target| cache.ahead_count(&state.base, target));
    let drifted = base_drift_commits.is_some_and(|count| count > 0);

    let change_head = state
        .latest_patchset()
        .map(|patchset| patchset.head.clone())
        .or_else(|| cache.branch_head(&state.branch));
    let change_paths = if drifted || !integrated.is_empty() {
        cache.change_paths(state)
    } else {
        Vec::new()
    };

    let (target_path_overlap, range_diff_hint) = match (drifted, target_head, change_head) {
        (true, Some(target), Some(head)) if head != state.base => {
            let target_paths = cache
                .changed_paths(&state.base, &target)
                .unwrap_or_default();
            let overlap = intersect_paths(&change_paths, &target_paths, MAX_OVERLAP_PATHS);
            let hint = format!(
                "git range-diff {}..{} {}..{} (or arc rebase {})",
                short_rev(&state.base),
                short_rev(&head),
                short_rev(&state.base),
                short_rev(&target),
                state.change_id
            );
            (overlap, Some(hint))
        }
        _ => (Vec::new(), None),
    };

    let supersession_candidates =
        find_supersession_candidates(state, &change_paths, integrated, cache);

    if age_days < STALE_CHANGE_DAYS
        && !drifted
        && (liveness == "live" || supersession_candidates.is_empty())
    {
        return None;
    }

    let mut suggested_commands = Vec::new();
    if let Some(winner) = supersession_candidates.first() {
        suggested_commands.push(format!(
            "arc close {} --abandoned --cleanup --superseded-by {}",
            state.change_id, winner.change_id
        ));
    } else if age_days >= STALE_CHANGE_DAYS && liveness != "live" {
        suggested_commands.push(format!(
            "arc close {} --abandoned --cleanup",
            state.change_id
        ));
    }
    if drifted {
        suggested_commands.push(format!("arc rebase {}", state.change_id));
    }
    suggested_commands.push(format!("arc catchup {}", state.change_id));

    Some(ChangeDisposition {
        change_id: state.change_id.clone(),
        slug: state.slug.clone(),
        title: state.title.clone(),
        age_days,
        claim_liveness: liveness,
        base_drift_commits,
        target_path_overlap,
        supersession_candidates,
        range_diff_hint,
        suggested_commands,
    })
}

fn find_supersession_candidates(
    state: &ChangeState,
    change_paths: &[String],
    integrated: &[&ChangeState],
    cache: &mut GitCache<'_>,
) -> Vec<SupersessionCandidate> {
    let open_journal = state.journal_ref.as_deref().map(normalize_artifact_ref);
    let open_brief = state.latest_brief();
    let open_plan = open_brief
        .and_then(|brief| brief.plan_ref.as_deref())
        .map(normalize_artifact_ref);
    let open_slice = open_brief.and_then(|brief| brief.plan_slice.as_deref());
    let open_path_set: BTreeSet<&str> = change_paths.iter().map(String::as_str).collect();

    let mut scored: Vec<(bool, usize, usize, SupersessionCandidate)> = Vec::new();
    for candidate in integrated {
        if candidate.change_id == state.change_id {
            continue;
        }
        let mut reasons = Vec::new();
        let mut ref_match = false;
        if let (Some(open_ref), Some(cand_ref)) = (
            open_journal,
            candidate.journal_ref.as_deref().map(normalize_artifact_ref),
        ) {
            if open_ref == cand_ref {
                reasons.push("same journal_ref".to_string());
                ref_match = true;
            }
        }
        let cand_brief = candidate.latest_brief();
        if let (Some(open_plan_ref), Some(cand_plan_ref)) = (
            open_plan,
            cand_brief
                .and_then(|brief| brief.plan_ref.as_deref())
                .map(normalize_artifact_ref),
        ) {
            if open_plan_ref == cand_plan_ref {
                let cand_slice = cand_brief.and_then(|brief| brief.plan_slice.as_deref());
                match (open_slice, cand_slice) {
                    (Some(a), Some(b)) if a == b => {
                        reasons.push("same plan_ref/plan_slice".to_string());
                        ref_match = true;
                    }
                    (None, None) => {
                        reasons.push("same plan_ref".to_string());
                        ref_match = true;
                    }
                    _ => {}
                }
            }
        }
        let mut overlap_count = 0usize;
        if !open_path_set.is_empty() {
            let cand_paths = cache.integrated_paths(candidate);
            overlap_count = cand_paths
                .iter()
                .filter(|path| open_path_set.contains(path.as_str()))
                .count();
            if overlap_count > 0 {
                reasons.push(format!("overlapping paths ({overlap_count})"));
            }
        }
        if !reasons.is_empty() {
            let reason_count = reasons.len();
            scored.push((
                ref_match,
                reason_count,
                overlap_count,
                SupersessionCandidate {
                    change_id: candidate.change_id.clone(),
                    reasons,
                },
            ));
        }
    }
    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| b.2.cmp(&a.2))
            .then_with(|| b.3.change_id.cmp(&a.3.change_id))
    });
    scored
        .into_iter()
        .take(MAX_SUPERSESSION_CANDIDATES)
        .map(|(_, _, _, candidate)| candidate)
        .collect()
}

fn build_artifact_citations(integrated: &[&ChangeState]) -> HashMap<String, Vec<String>> {
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    let mut push = |raw: &str, change_id: &str| {
        let key = normalize_artifact_ref(raw).to_string();
        let entry = map.entry(key).or_default();
        if !entry.iter().any(|existing| existing == change_id) {
            entry.push(change_id.to_string());
        }
    };
    for state in integrated {
        if let Some(reference) = state.journal_ref.as_deref() {
            push(reference, &state.change_id);
        }
        if let Some(plan_ref) = state
            .latest_brief()
            .and_then(|brief| brief.plan_ref.as_deref())
        {
            push(plan_ref, &state.change_id);
        }
        for patchset in &state.patchsets {
            for link in &patchset.journal_refs {
                push(&link.file, &state.change_id);
            }
        }
    }
    map
}

fn evaluate_artifact(
    entry: &crate::journal::ArtifactEntry,
    citations: &HashMap<String, Vec<String>>,
    integrated_ids: &BTreeSet<&str>,
    now: DateTime<Utc>,
) -> Option<ArtifactDisposition> {
    let kind = entry.kind.as_deref()?;
    if !matches!(kind, "todo" | "handoff") {
        return None;
    }
    let age_days = entry
        .age_seconds
        .map(|seconds| seconds / 86_400)
        .or_else(|| {
            entry
                .filed_at
                .as_deref()
                .and_then(|raw| DateTime::parse_from_rfc3339(raw).ok())
                .map(|dt| elapsed_days(dt.with_timezone(&Utc), now))
        })
        .unwrap_or(0);
    if age_days < STALE_ARTIFACT_DAYS {
        return None;
    }
    let claimed = entry
        .claims
        .iter()
        .rev()
        .any(|claim| claim.is_open() && claim_timing_at(&claim.state, now).active);

    let key = normalize_artifact_ref(&entry.file);
    let mut supersession_candidates = Vec::new();
    if let Some(cited_by) = citations.get(key) {
        for change_id in cited_by {
            if !supersession_candidates.contains(change_id) {
                supersession_candidates.push(change_id.clone());
            }
        }
    }
    if let Some(promotions) = &entry.promotions {
        for promotion in promotions {
            if integrated_ids.contains(promotion.change_id.as_str())
                && !supersession_candidates.contains(&promotion.change_id)
            {
                supersession_candidates.push(promotion.change_id.clone());
            }
        }
    }
    if let Some(change_ref) = &entry.change {
        if integrated_ids.contains(change_ref.id.as_str())
            && !supersession_candidates.contains(&change_ref.id)
        {
            supersession_candidates.push(change_ref.id.clone());
        }
    }
    supersession_candidates.sort_by(|a, b| b.cmp(a));
    supersession_candidates.truncate(MAX_SUPERSESSION_CANDIDATES);

    let mut suggested_commands = Vec::new();
    if !supersession_candidates.is_empty() {
        suggested_commands.push(format!(
            "arc journal consume {} --outcome superseded",
            entry.file
        ));
        suggested_commands.push(format!("arc journal consume {} --outcome done", entry.file));
    } else {
        if !claimed {
            suggested_commands.push(format!("arc claim {}", entry.file));
        }
        suggested_commands.push(format!("arc journal consume {} --outcome done", entry.file));
        suggested_commands.push(format!(
            "arc journal consume {} --outcome superseded",
            entry.file
        ));
    }

    Some(ArtifactDisposition {
        file: entry.file.clone(),
        kind: kind.to_string(),
        age_days,
        claimed,
        supersession_candidates,
        suggested_commands,
    })
}

fn change_last_activity(state: &ChangeState) -> DateTime<Utc> {
    let mut latest = state.opened_at;
    for ts in state
        .briefs
        .iter()
        .map(|brief| brief.ts)
        .chain(state.patchsets.iter().map(|patchset| patchset.created_at))
        .chain(state.messages.iter().map(|message| message.created_at))
        .chain(state.verdicts.iter().map(|verdict| verdict.created_at))
        .chain(
            state
                .external_verdicts
                .iter()
                .map(|verdict| verdict.created_at),
        )
        .chain(state.audit_verdicts.iter().map(|audit| audit.created_at))
        .chain(
            state
                .verifications
                .iter()
                .map(|verification| verification.created_at),
        )
        .chain(state.verification_runs.iter().map(|run| run.created_at))
        .chain(state.changelog.iter().map(|entry| entry.created_at))
        .chain(state.holds.values().map(|hold| hold.created_at))
        .chain(state.kept.iter().map(|kept| kept.created_at))
        .chain(state.ready_to_send.iter().map(|entry| entry.created_at))
        .chain(
            state
                .claim
                .iter()
                .map(|claim| claim.last_activity_at.max(claim.claimed_at)),
        )
    {
        if ts > latest {
            latest = ts;
        }
    }
    latest
}

fn claim_liveness(state: &ChangeState, now: DateTime<Utc>) -> &'static str {
    let Some(claim) = &state.claim else {
        return "unclaimed";
    };
    let timing = claim_timing_at(claim, now);
    if timing.active && !timing.stale {
        "live"
    } else {
        "stale"
    }
}

fn elapsed_days(since: DateTime<Utc>, now: DateTime<Utc>) -> u64 {
    let secs = (now - since).num_seconds();
    if secs <= 0 {
        0
    } else {
        (secs / SECS_PER_DAY) as u64
    }
}

fn intersect_paths(left: &[String], right: &[String], limit: usize) -> Vec<String> {
    if left.is_empty() || right.is_empty() {
        return Vec::new();
    }
    let right_set: BTreeSet<&str> = right.iter().map(String::as_str).collect();
    let mut overlap: BTreeSet<String> = BTreeSet::new();
    for path in left {
        if right_set.contains(path.as_str()) {
            overlap.insert(path.clone());
        }
    }
    overlap.into_iter().take(limit).collect()
}

fn normalize_artifact_ref(raw: &str) -> &str {
    let without_project = crate::journal::split_qualified(raw)
        .map(|(_, file)| file)
        .unwrap_or(raw);
    without_project
        .rsplit('/')
        .next()
        .unwrap_or(without_project)
}

fn short_rev(rev: &str) -> &str {
    &rev[..rev.len().min(8)]
}
