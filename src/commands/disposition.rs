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
const MAX_CHERRY_SCANS: usize = 16;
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cherry_absorbed_commits: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cherry_unique_commits: Option<usize>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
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
    merge_bases: HashMap<(String, String), Option<String>>,
    ancestors: HashMap<(String, String), Option<bool>>,
    diff_paths: HashMap<(String, String), Option<Vec<String>>>,
    integrated_paths: HashMap<String, Option<Vec<String>>>,
    integrated_diff_scans: usize,
    cherry_scans: usize,
    /// Whether a target and a head can hold the same commit, by that pair.
    comparable: HashMap<(String, String), bool>,
}

impl<'a> GitCache<'a> {
    fn new(cwd: &'a Path, has_git: bool) -> Self {
        Self {
            cwd,
            has_git,
            branch_heads: HashMap::new(),
            ahead_counts: HashMap::new(),
            merge_bases: HashMap::new(),
            ancestors: HashMap::new(),
            diff_paths: HashMap::new(),
            integrated_paths: HashMap::new(),
            integrated_diff_scans: 0,
            cherry_scans: 0,
            comparable: HashMap::new(),
        }
    }

    /// The target tip, the open tip and the base their comparison starts at.
    fn endpoints(&mut self, state: &ChangeState) -> (Option<String>, Option<String>, String) {
        let target = self.branch_head(&state.target_branch);
        let head = self.branch_head(&state.branch).or_else(|| {
            state
                .latest_patchset()
                .map(|patchset| patchset.head.clone())
        });
        let base = match (target.as_deref(), head.as_deref()) {
            (Some(target), Some(head)) => self.merge_base(target, head),
            _ => None,
        };
        (target, head, base.unwrap_or_else(|| state.base.clone()))
    }

    /// Read how far each target moved past the open changes on it, in a
    /// number of Git commands that does not grow with those changes.
    fn prefetch_drift<'s>(&mut self, open: impl Iterator<Item = &'s ChangeState>) {
        if !self.has_git {
            return;
        }
        let mut by_target: BTreeMap<String, BTreeSet<(String, String)>> = BTreeMap::new();
        let mut ranges = BTreeSet::new();
        for state in open {
            if let (Some(target), Some(head), base) = self.endpoints(state) {
                let snapshotted = state
                    .latest_patchset()
                    .is_some_and(|patchset| patchset.head == head);
                if !snapshotted && !base.is_empty() && base != head {
                    ranges.insert((base.clone(), head.clone()));
                }
                if !base.is_empty() && base != target {
                    by_target.entry(target).or_default().insert((base, head));
                }
            }
        }
        for (target, pairs) in by_target {
            for ((base, head), drift) in gitio::listing::drifts(self.cwd, &target, &pairs) {
                if drift.ahead > 0 && head != base {
                    ranges.insert((base.clone(), target.clone()));
                }
                self.ahead_counts
                    .insert((base, target.clone()), Some(drift.ahead));
                self.comparable
                    .insert((target.clone(), head), drift.shares_a_path);
            }
        }
        let ranges: Vec<_> = ranges.into_iter().collect();
        gitio::listing::prefetch_changed_paths(self.cwd, &ranges);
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

    fn merge_base(&mut self, a: &str, b: &str) -> Option<String> {
        if !self.has_git || a.is_empty() || b.is_empty() {
            return None;
        }
        if a == b {
            return Some(a.to_string());
        }
        let key = (a.to_string(), b.to_string());
        if let Some(cached) = self.merge_bases.get(&key) {
            return cached.clone();
        }
        let base = gitio::merge_base(self.cwd, a, b).ok();
        self.merge_bases.insert(key, base.clone());
        base
    }

    fn is_ancestor(&mut self, ancestor: &str, descendant: &str) -> Option<bool> {
        if !self.has_git || ancestor.is_empty() || descendant.is_empty() {
            return None;
        }
        if ancestor == descendant {
            return Some(true);
        }
        let key = (ancestor.to_string(), descendant.to_string());
        if let Some(cached) = self.ancestors.get(&key) {
            return *cached;
        }
        let result = gitio::is_ancestor(self.cwd, ancestor, descendant).ok();
        self.ancestors.insert(key, result);
        result
    }

    fn cherry_counts(&mut self, target_head: &str, active_head: &str) -> Option<(usize, usize)> {
        if !self.has_git
            || target_head.is_empty()
            || active_head.is_empty()
            || target_head == active_head
            || self
                .comparable
                .get(&(target_head.to_string(), active_head.to_string()))
                == Some(&false)
            || self.cherry_scans >= MAX_CHERRY_SCANS
        {
            return None;
        }
        self.cherry_scans += 1;
        let out = gitio::git(self.cwd, &["cherry", target_head, active_head]).ok()?;
        let mut absorbed = 0usize;
        let mut unique = 0usize;
        for line in out.lines() {
            if line.starts_with("- ") {
                absorbed += 1;
            } else if line.starts_with("+ ") {
                unique += 1;
            }
        }
        Some((absorbed, unique))
    }

    fn is_worktree_dirty(&self, state: &ChangeState) -> bool {
        if !self.has_git {
            return false;
        }
        let Some(worktree) = state.worktree.as_deref() else {
            return false;
        };
        let path = Path::new(worktree);
        match gitio::listing::worktree_path(path) {
            gitio::listing::WorktreePath::Absent => return false,
            gitio::listing::WorktreePath::Unreadable => return true,
            gitio::listing::WorktreePath::Directory => {}
        }
        // A worktree that cannot be read may hold work.
        let dirt = gitio::listing::dirt(path).map_or_else(|| gitio::worktree_dirt(path), Ok);
        !matches!(dirt, Ok((0, 0)))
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

    fn change_paths(&mut self, state: &ChangeState, target_head: Option<&str>) -> Vec<String> {
        let live_head = self.branch_head(&state.branch);
        if let Some(patchset) = state.latest_patchset() {
            if let Some(live) = live_head.as_deref() {
                if !live.is_empty() && live != patchset.head {
                    let diff_base = target_head
                        .and_then(|target| self.merge_base(target, live))
                        .unwrap_or_else(|| state.base.clone());
                    if live == diff_base {
                        return Vec::new();
                    }
                    return self.changed_paths(&diff_base, live).unwrap_or_default();
                }
            }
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
        let Some(live) = live_head else {
            return Vec::new();
        };
        let diff_base = target_head
            .and_then(|target| self.merge_base(target, &live))
            .unwrap_or_else(|| state.base.clone());
        if live == diff_base {
            return Vec::new();
        }
        self.changed_paths(&diff_base, &live).unwrap_or_default()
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
#[cfg(test)]
pub(crate) fn collect(
    cwd: &Path,
    has_git: bool,
    states: &BTreeMap<String, ChangeState>,
    open_artifacts: &[crate::journal::ArtifactEntry],
    now: DateTime<Utc>,
) -> DispositionEvidence {
    let empty = BTreeSet::new();
    collect_with_active_delegates(cwd, has_git, states, open_artifacts, &empty, now)
}

/// Collect bounded, non-authoritative disposition evidence while suppressing
/// destructive cleanup suggestions for changes with live claims or active
/// thread delegates.
pub(crate) fn collect_with_active_delegates(
    cwd: &Path,
    has_git: bool,
    states: &BTreeMap<String, ChangeState>,
    open_artifacts: &[crate::journal::ArtifactEntry],
    active_delegate_changes: &BTreeSet<String>,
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
    cache.prefetch_drift(states.values().filter(|state| state.closure.is_none()));

    let mut changes = Vec::new();
    for state in states.values().filter(|state| state.closure.is_none()) {
        let has_active_delegate = active_delegate_changes.contains(&state.change_id);
        if let Some(row) = evaluate_change(state, &integrated, &mut cache, has_active_delegate, now)
        {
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
    has_active_delegate: bool,
    now: DateTime<Utc>,
) -> Option<ChangeDisposition> {
    let last_activity = change_last_activity(state);
    let age_days = elapsed_days(last_activity, now);
    let liveness = claim_liveness(state, now);

    let (target_head, active_head, effective_base) = cache.endpoints(state);
    let base_drift_commits = target_head
        .as_deref()
        .and_then(|target| cache.ahead_count(&effective_base, target));
    let drifted = base_drift_commits.is_some_and(|count| count > 0);

    let change_paths = if drifted || !integrated.is_empty() {
        cache.change_paths(state, target_head.as_deref())
    } else {
        Vec::new()
    };

    let (target_path_overlap, range_diff_hint, cherry_absorbed_commits, cherry_unique_commits) =
        match (drifted, target_head.as_deref(), active_head.as_deref()) {
            (true, Some(target), Some(head)) if head != effective_base => {
                let target_paths = cache
                    .changed_paths(&effective_base, target)
                    .unwrap_or_default();
                let overlap = intersect_paths(&change_paths, &target_paths, MAX_OVERLAP_PATHS);
                let hint = format!(
                    "git range-diff {}..{} {}..{} (or arc rebase {})",
                    short_rev(&effective_base),
                    short_rev(head),
                    short_rev(&effective_base),
                    short_rev(target),
                    state.change_id
                );
                let (absorbed, unique) = match cache.cherry_counts(target, head) {
                    Some((absorbed, unique)) if absorbed > 0 => (Some(absorbed), Some(unique)),
                    _ => (None, None),
                };
                (overlap, Some(hint), absorbed, unique)
            }
            _ => (Vec::new(), None, None, None),
        };
    let cherry_fully_absorbed =
        cherry_absorbed_commits.is_some_and(|n| n > 0) && cherry_unique_commits == Some(0);

    let supersession_candidates = find_supersession_candidates(
        state,
        &change_paths,
        &effective_base,
        active_head.as_deref(),
        integrated,
        cache,
    );

    if age_days < STALE_CHANGE_DAYS
        && !drifted
        && !cherry_fully_absorbed
        && (liveness == "live" || supersession_candidates.is_empty())
    {
        return None;
    }

    let worktree_dirty = cache.is_worktree_dirty(state);
    let top_is_path_overlap_only = supersession_candidates.first().is_some_and(|winner| {
        !cherry_fully_absorbed
            && winner
                .reasons
                .iter()
                .all(|reason| reason.starts_with("overlapping paths"))
    });
    let allow_cleanup_suggestion = liveness != "live"
        && !has_active_delegate
        && !worktree_dirty
        && !(age_days == 0 && top_is_path_overlap_only);

    let mut suggested_commands = Vec::new();
    if allow_cleanup_suggestion {
        if let Some(winner) = supersession_candidates.first() {
            suggested_commands.push(format!(
                "arc close {} --abandoned --cleanup --superseded-by {}",
                state.change_id, winner.change_id
            ));
        } else if cherry_fully_absorbed || (age_days >= STALE_CHANGE_DAYS && liveness != "live") {
            suggested_commands.push(format!(
                "arc close {} --abandoned --cleanup",
                state.change_id
            ));
        }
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
        cherry_absorbed_commits,
        cherry_unique_commits,
        target_path_overlap,
        supersession_candidates,
        range_diff_hint,
        suggested_commands,
    })
}

fn change_journal_refs(state: &ChangeState) -> BTreeSet<&str> {
    let mut refs = BTreeSet::new();
    if let Some(reference) = state.journal_ref.as_deref() {
        refs.insert(normalize_artifact_ref(reference));
    }
    for patchset in &state.patchsets {
        for link in &patchset.journal_refs {
            refs.insert(normalize_artifact_ref(&link.file));
        }
    }
    refs
}

fn find_supersession_candidates(
    state: &ChangeState,
    change_paths: &[String],
    effective_base: &str,
    active_head: Option<&str>,
    integrated: &[&ChangeState],
    cache: &mut GitCache<'_>,
) -> Vec<SupersessionCandidate> {
    let open_journals = change_journal_refs(state);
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
        if !open_journals.is_empty() && !open_journals.is_disjoint(&change_journal_refs(candidate))
        {
            reasons.push("same journal_ref".to_string());
            ref_match = true;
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
        if reasons.is_empty() {
            continue;
        }

        // Exclude integrated changes already present in this change's ancestry
        // (either before it opened or after a rebase), falling back to closure
        // time when commit objects cannot be inspected. Defer this check until
        // after a supersession signal matches so unrelated historical changes
        // do not spawn `git merge-base --is-ancestor`.
        let candidate_commit = candidate
            .closure
            .as_ref()
            .and_then(|closure| closure.integrated_commit.as_deref());
        let excluded_as_ancestor = match candidate_commit {
            Some(commit) if cache.has_git => match cache.is_ancestor(commit, effective_base) {
                Some(true) => true,
                anc_of_base => {
                    let anc_of_head = active_head.and_then(|head| cache.is_ancestor(commit, head));
                    match (anc_of_base, anc_of_head) {
                        (Some(true), _) | (_, Some(true)) => true,
                        (Some(false), _) | (_, Some(false)) => false,
                        (None, None) => candidate
                            .closure
                            .as_ref()
                            .is_some_and(|closure| closure.created_at <= state.opened_at),
                    }
                }
            },
            _ => candidate
                .closure
                .as_ref()
                .is_some_and(|closure| closure.created_at <= state.opened_at),
        };
        if excluded_as_ancestor {
            continue;
        }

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

    let title = entry
        .heading
        .as_deref()
        .map(crate::render::one_line)
        .filter(|s| !s.is_empty())
        .or_else(|| Some(entry.topic.clone()));

    Some(ArtifactDisposition {
        file: entry.file.clone(),
        kind: kind.to_string(),
        title,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ActorSource, Event, Payload, SCHEMA_VERSION};
    use std::path::PathBuf;

    fn make_event(change_id: &str, created_at: DateTime<Utc>, payload: Payload) -> Event {
        Event {
            schema_version: SCHEMA_VERSION,
            event_id: crate::ids::new_event_id().unwrap(),
            repository_id: "repo".into(),
            change_id: change_id.into(),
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
            created_at,
            payload,
        }
    }

    fn open_state(
        change_id: &str,
        branch: &str,
        target_branch: &str,
        base: &str,
        worktree: Option<&Path>,
        opened_at: DateTime<Utc>,
    ) -> ChangeState {
        let opened: Payload = serde_json::from_value(serde_json::json!({
            "event_type": "change-opened",
            "slug": change_id,
            "title": change_id,
            "profile": "local",
            "target_branch": target_branch,
            "branch": branch,
            "base": base,
            "worktree": worktree.map(|p| p.display().to_string()),
        }))
        .unwrap();
        crate::state::reduce(&[make_event(change_id, opened_at, opened)]).unwrap()
    }

    fn integrated_state(
        change_id: &str,
        branch: &str,
        target_branch: &str,
        base: &str,
        head: &str,
        opened_at: DateTime<Utc>,
        closed_at: DateTime<Utc>,
    ) -> ChangeState {
        let opened: Payload = serde_json::from_value(serde_json::json!({
            "event_type": "change-opened",
            "slug": change_id,
            "title": change_id,
            "profile": "local",
            "target_branch": target_branch,
            "branch": branch,
            "base": base,
        }))
        .unwrap();
        let patchset: Payload = serde_json::from_value(serde_json::json!({
            "event_type": "patchset-added",
            "patchset_id": "ps-01",
            "base": base,
            "head": head,
        }))
        .unwrap();
        let integrated = Payload::ChangeIntegrated {
            authority_grant_event_id: None,
            provisional_resolutions: Vec::new(),
            integrated_commit: head.into(),
            source_patchset_id: "ps-01".into(),
            source_head: head.into(),
            target_branch: target_branch.into(),
            target_before: base.into(),
            authorization: None,
            already_contained: false,
            shape: None,
            started_at: None,
            landing: None,
            stage_timings: None,
        };
        crate::state::reduce(&[
            make_event(change_id, opened_at, opened),
            make_event(change_id, opened_at, patchset),
            make_event(change_id, closed_at, integrated),
        ])
        .unwrap()
    }

    fn init_repo(tmp: &tempfile::TempDir) -> PathBuf {
        let root = tmp.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        for args in [
            vec!["init", "-b", "master"],
            vec!["config", "user.name", "Tester"],
            vec!["config", "user.email", "tester@example.invalid"],
            vec!["config", "commit.gpgsign", "false"],
        ] {
            gitio::git(&root, &args).unwrap();
        }
        std::fs::write(root.join("shared.rs"), "v0\n").unwrap();
        gitio::git(&root, &["add", "."]).unwrap();
        gitio::git(&root, &["commit", "-m", "initial"]).unwrap();
        root
    }

    #[test]
    fn rebased_change_excludes_ancestor_candidates_and_clears_drift() {
        let tmp = tempfile::tempdir().unwrap();
        let root = init_repo(&tmp);
        let b0 = gitio::rev_parse(&root, "HEAD").unwrap();

        // Integrated change lands on master touching shared.rs.
        std::fs::write(root.join("shared.rs"), "v1 from earlier\n").unwrap();
        gitio::git(&root, &["add", "shared.rs"]).unwrap();
        gitio::git(&root, &["commit", "-m", "earlier change"]).unwrap();
        let m1 = gitio::rev_parse(&root, "HEAD").unwrap();

        // Open change originally recorded base = b0, but its live branch was
        // rebased onto m1 and adds its own commit on shared.rs.
        let wt = tmp.path().join("wt-rebased");
        gitio::git(
            &root,
            &[
                "worktree",
                "add",
                "-b",
                "arc/rebased",
                wt.to_str().unwrap(),
                &m1,
            ],
        )
        .unwrap();
        std::fs::write(wt.join("shared.rs"), "v2 rebased\n").unwrap();
        gitio::git(&wt, &["add", "shared.rs"]).unwrap();
        gitio::git(&wt, &["commit", "-m", "rebased work"]).unwrap();

        let now = Utc::now();
        let old = now - chrono::Duration::days(10);
        let earlier = integrated_state("chg-earlier", "arc/earlier", "master", &b0, &m1, old, now);
        let rebased = open_state("chg-rebased", "arc/rebased", "master", &b0, Some(&wt), old);

        let mut states = BTreeMap::new();
        states.insert(earlier.change_id.clone(), earlier);
        states.insert(rebased.change_id.clone(), rebased);

        let evidence = collect(&root, true, &states, &[], now);
        let row = evidence
            .changes
            .iter()
            .find(|c| c.change_id == "chg-rebased")
            .expect("stale 10d change is reported");
        assert_eq!(row.base_drift_commits, Some(0));
        assert!(
            row.supersession_candidates.is_empty(),
            "ancestor integrated commit must not be listed as superseder: {:?}",
            row.supersession_candidates
        );
    }

    #[test]
    fn dirty_worktree_and_zero_day_overlap_only_suppress_abandoned_cleanup() {
        let tmp = tempfile::tempdir().unwrap();
        let root = init_repo(&tmp);
        let b0 = gitio::rev_parse(&root, "HEAD").unwrap();

        // Open branch from b0 touching shared.rs.
        let wt = tmp.path().join("wt-open");
        gitio::git(
            &root,
            &[
                "worktree",
                "add",
                "-b",
                "arc/open",
                wt.to_str().unwrap(),
                &b0,
            ],
        )
        .unwrap();
        std::fs::write(wt.join("shared.rs"), "open change\n").unwrap();
        gitio::git(&wt, &["add", "shared.rs"]).unwrap();
        gitio::git(&wt, &["commit", "-m", "open work"]).unwrap();

        // Later integrated change advances master touching shared.rs.
        std::fs::write(root.join("shared.rs"), "winner change\n").unwrap();
        gitio::git(&root, &["add", "shared.rs"]).unwrap();
        gitio::git(&root, &["commit", "-m", "winner work"]).unwrap();
        let winner_head = gitio::rev_parse(&root, "HEAD").unwrap();

        let now = Utc::now();
        let opened = now - chrono::Duration::minutes(30);
        let winner = integrated_state(
            "chg-winner",
            "arc/winner",
            "master",
            &b0,
            &winner_head,
            opened,
            now,
        );
        let open_fresh = open_state("chg-open", "arc/open", "master", &b0, Some(&wt), opened);

        let mut states = BTreeMap::new();
        states.insert(winner.change_id.clone(), winner);
        states.insert(open_fresh.change_id.clone(), open_fresh);

        // 0-day-old change with path-overlap-only evidence suppresses --abandoned --cleanup.
        let fresh_ev = collect(&root, true, &states, &[], now);
        let fresh_row = fresh_ev
            .changes
            .iter()
            .find(|c| c.change_id == "chg-open")
            .unwrap();
        assert_eq!(fresh_row.supersession_candidates.len(), 1);
        assert!(
            !fresh_row
                .suggested_commands
                .iter()
                .any(|cmd| cmd.contains("--abandoned --cleanup")),
            "0-day path-overlap-only must not suggest --abandoned --cleanup: {:?}",
            fresh_row.suggested_commands
        );

        // Even when aged past 0 days, a dirty worktree still suppresses --abandoned --cleanup.
        std::fs::write(wt.join("wip.txt"), "uncommitted\n").unwrap();
        let aged_open = open_state(
            "chg-open",
            "arc/open",
            "master",
            &b0,
            Some(&wt),
            now - chrono::Duration::days(10),
        );
        states.insert(aged_open.change_id.clone(), aged_open);
        let dirty_ev = collect(&root, true, &states, &[], now);
        let dirty_row = dirty_ev
            .changes
            .iter()
            .find(|c| c.change_id == "chg-open")
            .unwrap();
        assert!(
            !dirty_row
                .suggested_commands
                .iter()
                .any(|cmd| cmd.contains("--abandoned --cleanup")),
            "dirty worktree must suppress --abandoned --cleanup: {:?}",
            dirty_row.suggested_commands
        );
    }

    #[test]
    fn cherry_pick_absorption_detected_on_non_default_target_branch() {
        let tmp = tempfile::tempdir().unwrap();
        let root = init_repo(&tmp);
        gitio::git(&root, &["branch", "release"]).unwrap();
        let b0 = gitio::rev_parse(&root, "release").unwrap();

        let wt = tmp.path().join("wt-cherry");
        gitio::git(
            &root,
            &[
                "worktree",
                "add",
                "-b",
                "arc/cherry",
                wt.to_str().unwrap(),
                "release",
            ],
        )
        .unwrap();
        std::fs::write(wt.join("feature.rs"), "pub fn f() -> u32 { 1 }\n").unwrap();
        gitio::git(&wt, &["add", "feature.rs"]).unwrap();
        gitio::git(&wt, &["commit", "-m", "add feature"]).unwrap();
        let cherry_commit = gitio::rev_parse(&wt, "HEAD").unwrap();

        // Advance non-default target branch `release` with an unrelated commit
        // and then a cherry-pick of the change commit so the SHAs differ.
        gitio::git(&root, &["checkout", "release"]).unwrap();
        std::fs::write(root.join("release-note.txt"), "v1\n").unwrap();
        gitio::git(&root, &["add", "release-note.txt"]).unwrap();
        gitio::git(&root, &["commit", "-m", "release prep"]).unwrap();
        gitio::git(&root, &["cherry-pick", &cherry_commit]).unwrap();
        gitio::git(&root, &["checkout", "master"]).unwrap();

        let now = Utc::now();
        let open = open_state(
            "chg-cherry",
            "arc/cherry",
            "release",
            &b0,
            Some(&wt),
            now - chrono::Duration::days(1),
        );
        let mut states = BTreeMap::new();
        states.insert(open.change_id.clone(), open);

        let evidence = collect(&root, true, &states, &[], now);
        let row = evidence
            .changes
            .iter()
            .find(|c| c.change_id == "chg-cherry")
            .unwrap();
        assert_eq!(row.cherry_absorbed_commits, Some(1));
        assert_eq!(row.cherry_unique_commits, Some(0));
        assert!(row
            .suggested_commands
            .iter()
            .any(|cmd| cmd == "arc close chg-cherry --abandoned --cleanup"));

        // An active delegate or live claim suppresses destructive cleanup suggestions.
        let mut active_delegates = BTreeSet::new();
        active_delegates.insert("chg-cherry".to_string());
        let with_delegate =
            collect_with_active_delegates(&root, true, &states, &[], &active_delegates, now);
        let delegate_row = with_delegate
            .changes
            .iter()
            .find(|c| c.change_id == "chg-cherry")
            .unwrap();
        assert!(
            !delegate_row
                .suggested_commands
                .iter()
                .any(|cmd| cmd.contains("--abandoned --cleanup")),
            "active delegate must suppress cleanup suggestion: {:?}",
            delegate_row.suggested_commands
        );

        let mut claimed_open = open_state(
            "chg-cherry",
            "arc/cherry",
            "release",
            &b0,
            Some(&wt),
            now - chrono::Duration::days(1),
        );
        claimed_open.claim = Some(crate::state::ClaimState {
            claim_id: "clm-live".into(),
            owner: crate::state::ClaimIdentity {
                actor: "lead".into(),
                harness: "codex".into(),
                session: "sess-1".into(),
            },
            ttl_seconds: 3600,
            stage_budgets: BTreeMap::new(),
            claimed_at: now,
            last_activity_at: now,
            progress: None,
            displaced: None,
        });
        let mut live_states = BTreeMap::new();
        live_states.insert(claimed_open.change_id.clone(), claimed_open);
        let live_ev = collect(&root, true, &live_states, &[], now);
        let live_row = live_ev
            .changes
            .iter()
            .find(|c| c.change_id == "chg-cherry")
            .unwrap();
        assert_eq!(live_row.claim_liveness, "live");
        assert!(
            !live_row
                .suggested_commands
                .iter()
                .any(|cmd| cmd.contains("--abandoned --cleanup")),
            "live claim must suppress cleanup suggestion: {:?}",
            live_row.suggested_commands
        );
    }

    #[test]
    fn unrelated_integrated_changes_skip_git_ancestry_checks() {
        let tmp = tempfile::tempdir().unwrap();
        let root = init_repo(&tmp);
        let b0 = gitio::rev_parse(&root, "HEAD").unwrap();

        std::fs::write(root.join("closed.rs"), "closed\n").unwrap();
        gitio::git(&root, &["add", "closed.rs"]).unwrap();
        gitio::git(&root, &["commit", "-m", "closed work"]).unwrap();
        let closed_head = gitio::rev_parse(&root, "HEAD").unwrap();

        let wt = tmp.path().join("wt-unrelated");
        gitio::git(
            &root,
            &[
                "worktree",
                "add",
                "-b",
                "arc/unrelated",
                wt.to_str().unwrap(),
                &b0,
            ],
        )
        .unwrap();
        std::fs::write(wt.join("open.rs"), "open\n").unwrap();
        gitio::git(&wt, &["add", "open.rs"]).unwrap();
        gitio::git(&wt, &["commit", "-m", "open work"]).unwrap();
        let open_head = gitio::rev_parse(&wt, "HEAD").unwrap();

        let now = Utc::now();
        let opened = now - chrono::Duration::days(1);
        let mut closed = integrated_state(
            "chg-closed",
            "arc/closed",
            "master",
            &b0,
            &closed_head,
            opened,
            now,
        );
        closed.patchsets[0].footprint = Some(crate::model::PatchsetFootprint {
            files: 1,
            insertions: 1,
            deletions: 0,
            paths: vec!["closed.rs".to_string()],
        });
        let open = open_state(
            "chg-open",
            "arc/unrelated",
            "master",
            &b0,
            Some(&wt),
            opened,
        );

        let mut cache = GitCache::new(&root, true);
        let candidates = find_supersession_candidates(
            &open,
            &["open.rs".to_string()],
            &b0,
            Some(&open_head),
            &[&closed],
            &mut cache,
        );
        assert!(candidates.is_empty());
        assert!(
            cache.ancestors.is_empty(),
            "unrelated integrated change must not trigger git ancestry probes: {:?}",
            cache.ancestors
        );
    }
}
