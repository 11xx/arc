//! The cost view of a commit, and the local Git note that caches its text.
//!
//! A commit has no cost of its own. It resolves to the change that records it,
//! and the change's `arc-cost/1` document is embedded unchanged: every figure
//! is shared by all of the change's commits and none is split among them. Each
//! role trailer on the commit is mapped to the sessions the ledger records for
//! that role, and a trailer no recorded session answers says so.
//!
//! A note holds the text form of this view under `refs/notes/arc-cost`. It is
//! a cache of one read, never a source: the ledger and its retained facts stay
//! the truth, and a refresh replaces the note with a newer read. arc never
//! pushes the notes ref or adds it to a refspec.

use super::cost::{
    emit, read_cost, report_text, write_totals, Acting, Backends, CostOutput, CostView,
    TAPES_READER,
};
use super::*;
use crate::model::portable_cost_metadata;
use crate::state::ChangeState;
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;

pub const COMMIT_SCHEMA: &str = "arc-cost-commit/1";

/// The notes ref's short name: `git notes --ref=arc-cost`.
const NOTES: &str = "arc-cost";

/// Where a commit stands among its change's commits.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Place {
    /// The 1-based position among the change's own commits.
    Commit(usize),
    /// The commit that integrated the change, outside its own range.
    Integration,
    /// A commit of the patchset a landing replayed onto other commits.
    Replayed,
    /// A commit rewritten by a recorded history rewrite to `successor`.
    Rewritten { successor: String },
    /// A commit of a patchset the change has since replaced.
    Earlier,
}

/// The change that owns a commit.
struct Located {
    state: ChangeState,
    /// The change's own commits (excluding lower stacked changes' commits),
    /// oldest first.
    commits: Vec<String>,
    place: Place,
    /// Commit to read subject and trailers from when the queried commit itself
    /// is missing from this repository (for example, pruned after a recorded
    /// history rewrite).
    metadata_commit: Option<String>,
}

/// The commits a change owns across the ledger, together with any changes whose
/// commit history is missing from this repository.
pub(super) struct OwnCommits {
    pub commits: BTreeMap<String, Vec<String>>,
    pub missing_history: Vec<String>,
}

fn integrated_commit(state: &ChangeState) -> Option<&str> {
    state
        .closure
        .as_ref()
        .and_then(|closure| closure.integrated_commit.as_deref())
}

/// The current patchset range of a change: its base and head.
fn patchset_range(state: &ChangeState) -> Option<(&str, &str)> {
    let patchset = state.patchsets.last()?;
    let base = patchset.merge_base.as_ref().unwrap_or(&patchset.base);
    Some((base.as_str(), patchset.head.as_str()))
}

/// The explicit stacked base of a change's current patchset when it differs
/// from the target merge base (for example after `arc rebase --parent` or a
/// stacked `arc begin`).
fn explicit_base(state: &ChangeState) -> Option<&str> {
    if state.landed_range().is_some() {
        return None;
    }
    let patchset = state.patchsets.last()?;
    patchset
        .merge_base
        .as_deref()
        .filter(|merge_base| *merge_base != patchset.base.as_str())
        .map(|_| patchset.base.as_str())
}

/// The range a change's commits occupy: the range a landing closed it at,
/// else its current patchset's.
fn commit_range(state: &ChangeState) -> Option<(&str, &str)> {
    state.landed_range().or_else(|| patchset_range(state))
}

/// The current patchset's range of a change a landing installed as other
/// commits, which still holds the commits it was snapshotted as.
fn replayed_range(state: &ChangeState) -> Option<(&str, &str)> {
    let landed = state.landed_range()?;
    patchset_range(state).filter(|range| range.1 != landed.1)
}

/// Every active range a change's commits stand in: [`commit_range`], then
/// [`replayed_range`].
fn ranges_of(state: &ChangeState) -> impl Iterator<Item = (&str, &str)> {
    commit_range(state).into_iter().chain(replayed_range(state))
}

/// Earlier patchsets replaced by a newer patchset or landing.
fn earlier_patchsets(state: &ChangeState) -> impl Iterator<Item = (&str, &str)> {
    let current_head = commit_range(state).map(|(_, head)| head);
    let replayed_head = replayed_range(state).map(|(_, head)| head);
    let active_last = state.landed_range().is_none();
    let count = state.patchsets.len();
    state
        .patchsets
        .iter()
        .enumerate()
        .filter(move |(index, patchset)| {
            if active_last && *index + 1 == count {
                return false;
            }
            let head = patchset.head.as_str();
            Some(head) != current_head && Some(head) != replayed_head
        })
        .map(|(_, patchset)| {
            let base = patchset.merge_base.as_ref().unwrap_or(&patchset.base);
            (base.as_str(), patchset.head.as_str())
        })
}

/// Memoized `base..head` walks for ranges inspected during one read.
type RawRangeCache = BTreeMap<(String, String), Option<Vec<String>>>;

/// Every readable change's state, the admitted history rewrites, the commit
/// graph its ranges span, and any unreadable changes or missing histories,
/// read once for every commit or change a command resolves.
struct Changes {
    states: Vec<ChangeState>,
    unreadable: Vec<String>,
    rewrites: Arc<crate::rewrite::RewriteMap>,
    /// Absent when the one-pass graph read failed: each range is then walked
    /// on its own, as `rev-list` answers it.
    graph: Option<gitio::CommitGraph>,
    /// Changes whose primary commit range or integrated commit is missing from
    /// this repository.
    missing_primary_history: BTreeMap<String, String>,
    /// All changes whose recorded history (primary or replayed) is missing
    /// from this repository.
    missing_history: BTreeMap<String, String>,
    /// Revisions checked against Git during [`Changes::read`] that are absent
    /// from this repository.
    missing_revs: HashSet<String>,
    /// Memoized `base..head` walks for ranges inspected during this read.
    /// `None` records a range that Git could not walk.
    raw_ranges: RefCell<RawRangeCache>,
    /// Standing changes indexed by each standing anchor commit they hold
    /// (range heads, integrated commit, and patchset heads).
    standing_by_anchor: BTreeMap<String, Vec<usize>>,
}

/// Every readable change's state, the changes whose state could not be read,
/// and the admitted history rewrite map.
fn read_states(
    ctx: &Ctx,
) -> Result<(
    Vec<ChangeState>,
    Vec<String>,
    Arc<crate::rewrite::RewriteMap>,
)> {
    let store = ctx.store()?;
    let read = store.read()?;
    let rewrites = read
        .rewrites_shared()
        .map(Arc::clone)
        .unwrap_or_else(|_| Arc::new(crate::rewrite::RewriteMap::default()));
    let mut states = Vec::new();
    let mut unreadable = Vec::new();
    for change_id in read.change_ids()? {
        match read.state(&change_id) {
            Ok(state) => states.push(state),
            Err(error) => {
                eprintln!("warning: unreadable change {change_id}: {error:#}");
                unreadable.push(change_id);
            }
        }
    }
    Ok((states, unreadable, rewrites))
}

/// A change below another in a stack still stands in it: it is open or
/// integrated. A change closed without integration shipped nothing of its own.
fn stands(state: &ChangeState) -> bool {
    state
        .closure
        .as_ref()
        .is_none_or(|closure| closure.outcome == crate::model::Closure::Integrated)
}

/// The commits each of the `wanted` changes made itself, by change id, using
/// the shared own-commit ownership rule, together with any changes whose
/// commit history is missing from this repository.
pub(super) fn own_commits(ctx: &Ctx, wanted: &BTreeSet<String>) -> OwnCommits {
    if wanted.is_empty() {
        return OwnCommits {
            commits: BTreeMap::new(),
            missing_history: Vec::new(),
        };
    }
    let Ok(changes) = Changes::read(ctx) else {
        return OwnCommits {
            commits: BTreeMap::new(),
            missing_history: Vec::new(),
        };
    };
    let mut commits = BTreeMap::new();
    for state in changes
        .states
        .iter()
        .filter(|state| wanted.contains(&state.change_id))
    {
        commits.insert(state.change_id.clone(), changes.own_commits_for(ctx, state));
    }
    OwnCommits {
        commits,
        missing_history: changes.missing_history.keys().cloned().collect(),
    }
}

impl Changes {
    fn read(ctx: &Ctx) -> Result<Self> {
        let (states, unreadable, rewrites) = read_states(ctx)?;
        let revisions = states.iter().flat_map(|state| {
            let active = ranges_of(state).flat_map(|(base, head)| [base, head]);
            let integrated = integrated_commit(state).into_iter();
            let stacked_base = explicit_base(state).into_iter();
            let earlier = state.patchsets.iter().flat_map(|patchset| {
                [patchset.base.as_str(), patchset.head.as_str()]
                    .into_iter()
                    .chain(patchset.merge_base.as_deref())
            });
            active.chain(integrated).chain(stacked_base).chain(earlier)
        });
        let graph = gitio::CommitGraph::reachable_from(&ctx.cwd, revisions).ok();
        let present = |rev: &str| -> bool {
            match &graph {
                Some(graph) => graph.tips.contains_key(rev),
                None => gitio::rev_parse(&ctx.cwd, rev).is_ok(),
            }
        };
        let mut missing_primary_history = BTreeMap::new();
        let mut missing_history = BTreeMap::new();
        let mut missing_revs: HashSet<String> = HashSet::new();
        let mut raw_ranges: BTreeMap<(String, String), Option<Vec<String>>> = BTreeMap::new();
        let mut check_range =
            |range: (&str, &str), missing: &mut HashSet<String>| -> Option<String> {
                let (base, head) = range;
                let mut reasons = Vec::new();
                if !present(base) {
                    missing.insert(base.to_string());
                    reasons.push(format!("missing base commit {}", short(base)));
                }
                if !present(head) {
                    missing.insert(head.to_string());
                    reasons.push(format!("missing head commit {}", short(head)));
                }
                if !reasons.is_empty() {
                    return Some(reasons.join(", "));
                }
                // When the one-pass commit graph could not be built (for example
                // due to a missing intermediate object), verify the range walk
                // directly and cache its result.
                if graph.is_none() {
                    let walked = gitio::git(
                        &ctx.cwd,
                        &["rev-list", "--reverse", &format!("{base}..{head}")],
                    )
                    .ok()
                    .map(|listed| listed.lines().map(str::to_string).collect());
                    let missing_walk = walked.is_none();
                    raw_ranges.insert((base.to_string(), head.to_string()), walked);
                    if missing_walk {
                        return Some(format!(
                            "unreadable commit range {}..{}",
                            short(base),
                            short(head)
                        ));
                    }
                }
                None
            };
        for state in &states {
            let mut primary_reasons = Vec::new();
            let mut extra_reasons = Vec::new();
            if let Some(range) = commit_range(state) {
                if let Some(reason) = check_range(range, &mut missing_revs) {
                    primary_reasons.push(reason);
                }
            }
            if let Some(integrated) = integrated_commit(state) {
                if !present(integrated) {
                    missing_revs.insert(integrated.to_string());
                    primary_reasons
                        .push(format!("missing integrated commit {}", short(integrated)));
                }
            }
            if let Some(range) = replayed_range(state) {
                if let Some(reason) = check_range(range, &mut missing_revs) {
                    extra_reasons.push(format!("replayed range: {reason}"));
                }
            }
            if !primary_reasons.is_empty() {
                let reason = primary_reasons.join(", ");
                missing_primary_history.insert(state.change_id.clone(), reason.clone());
                let full = if extra_reasons.is_empty() {
                    reason
                } else {
                    format!("{reason}, {}", extra_reasons.join(", "))
                };
                missing_history.insert(state.change_id.clone(), full);
            } else if !extra_reasons.is_empty() {
                missing_history.insert(state.change_id.clone(), extra_reasons.join(", "));
            }
        }
        for (change_id, reason) in &missing_history {
            eprintln!("warning: missing commit history for change {change_id}: {reason}");
        }

        let mut standing_by_anchor: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for (index, state) in states.iter().enumerate() {
            if !stands(state) {
                continue;
            }
            let mut add = |rev: &str| {
                let entry = standing_by_anchor.entry(rev.to_string()).or_default();
                if entry.last().copied() != Some(index) {
                    entry.push(index);
                }
            };
            for (_, head) in ranges_of(state) {
                add(head);
            }
            if let Some(integrated) = integrated_commit(state) {
                add(integrated);
            }
            for patchset in &state.patchsets {
                add(&patchset.head);
            }
        }

        Ok(Self {
            states,
            unreadable,
            rewrites,
            graph,
            missing_primary_history,
            missing_history,
            missing_revs,
            raw_ranges: RefCell::new(raw_ranges),
            standing_by_anchor,
        })
    }

    fn state(&self, change_id: &str) -> Option<&ChangeState> {
        self.states
            .iter()
            .find(|state| state.change_id == change_id)
    }

    fn commit_present(&self, ctx: &Ctx, rev: &str) -> bool {
        match &self.graph {
            Some(graph) => graph.tips.contains_key(rev),
            None => gitio::rev_parse(&ctx.cwd, rev).is_ok(),
        }
    }

    fn current_commit(&self, rev: &str) -> String {
        if self.rewrites.is_empty() {
            return rev.to_string();
        }
        self.rewrites
            .current(rev)
            .unwrap_or_else(|_| rev.to_string())
    }

    /// Raw commits of `base..head`, oldest first; `None` when the range cannot
    /// be read from Git.
    fn raw_range_commits(&self, ctx: &Ctx, (base, head): (&str, &str)) -> Option<Vec<String>> {
        let key = (base.to_string(), head.to_string());
        if let Some(cached) = self.raw_ranges.borrow().get(&key) {
            return cached.clone();
        }
        if self.missing_revs.contains(base) || self.missing_revs.contains(head) {
            self.raw_ranges.borrow_mut().insert(key, None);
            return None;
        }
        let result = gitio::git(
            &ctx.cwd,
            &["rev-list", "--reverse", &format!("{base}..{head}")],
        )
        .ok()
        .map(|listed| listed.lines().map(str::to_string).collect());
        self.raw_ranges.borrow_mut().insert(key, result.clone());
        result
    }

    fn commit_in_raw_range(
        &self,
        ctx: &Ctx,
        commit: &str,
        descendants: Option<&HashSet<String>>,
        (base, head): (&str, &str),
    ) -> bool {
        if let (Some(graph), Some(descendants)) = (&self.graph, descendants) {
            return match (graph.tips.get(base), graph.tips.get(head)) {
                (Some(base), Some(head)) => {
                    descendants.contains(head) && !descendants.contains(base)
                }
                _ => false,
            };
        }
        self.raw_range_commits(ctx, (base, head))
            .is_some_and(|commits| commits.iter().any(|held| held == commit))
    }

    /// Whether `lower` shares the same head as `u_head` (directly or after
    /// following recorded rewrites). Twin changes with the same head exclude
    /// nothing from each other.
    fn shares_head(&self, lower: &ChangeState, u_head: &str, u_head_cur: &str) -> bool {
        ranges_of(lower)
            .any(|(_, l_head)| l_head == u_head || self.current_commit(l_head) == u_head_cur)
    }

    /// The commits in `range = (u_base, u_head)` owned by `state` itself:
    /// `u_base..u_head` less the commits of every standing change below `state`
    /// in a stack. Changes with the same head exclude nothing from each other.
    fn own_range_commits(
        &self,
        ctx: &Ctx,
        state: &ChangeState,
        range: (&str, &str),
        stacked_base: Option<&str>,
    ) -> Vec<String> {
        let (u_base, u_head) = range;
        let Some(raw) = self.raw_range_commits(ctx, range) else {
            return Vec::new();
        };
        if raw.is_empty() {
            return raw;
        }
        let raw_set: HashSet<&str> = raw.iter().map(String::as_str).collect();
        let u_head_cur = self.current_commit(u_head);

        let mut lower_indices: BTreeSet<usize> = BTreeSet::new();
        for commit in &raw {
            if commit == u_head {
                continue;
            }
            if let Some(indices) = self.standing_by_anchor.get(commit.as_str()) {
                lower_indices.extend(indices.iter().copied());
            }
            if !self.rewrites.is_empty() {
                let current = self.current_commit(commit);
                if current != commit.as_str() {
                    if let Some(indices) = self.standing_by_anchor.get(current.as_str()) {
                        lower_indices.extend(indices.iter().copied());
                    }
                }
            }
        }
        if let Some(eb) = stacked_base.filter(|eb| *eb != u_head && raw_set.contains(*eb)) {
            let eb_desc = self.graph.as_ref().map(|graph| graph.descendants(eb));
            for (idx, other) in self.states.iter().enumerate() {
                if other.change_id == state.change_id || !stands(other) {
                    continue;
                }
                if let Some(l_range) = commit_range(other) {
                    if self.commit_in_raw_range(ctx, eb, eb_desc.as_ref(), l_range) {
                        lower_indices.insert(idx);
                    }
                }
            }
        }

        let mut below: BTreeSet<String> = BTreeSet::new();
        for idx in lower_indices {
            let lower = &self.states[idx];
            if lower.change_id == state.change_id || !stands(lower) {
                continue;
            }
            if self.shares_head(lower, u_head, &u_head_cur) {
                continue;
            }

            let mut matched_current = false;
            for l_range in ranges_of(lower) {
                let (_, l_head) = l_range;
                if l_head != u_head && raw_set.contains(l_head) {
                    if Some(l_range) == commit_range(lower) {
                        matched_current = true;
                    }
                    if let Some(l_commits) = self.raw_range_commits(ctx, l_range) {
                        below.extend(l_commits);
                    }
                }
            }

            if let Some(l_int) = integrated_commit(lower) {
                if l_int != u_head && raw_set.contains(l_int) {
                    below.insert(l_int.to_string());
                    if let Some(l_range) = commit_range(lower) {
                        if let Some(l_commits) = self.raw_range_commits(ctx, l_range) {
                            below.extend(l_commits);
                        }
                    }
                }
            }

            // A lower change rewritten while an upper change still sits on its
            // pre-rewrite tip keeps ownership of that stacked prefix.
            if !matched_current && !self.rewrites.is_empty() {
                if let Some((l_base, l_head)) = commit_range(lower) {
                    let mut rewritten_anchors: HashSet<&str> = HashSet::from([l_head]);
                    for patchset in &lower.patchsets {
                        let head = patchset.head.as_str();
                        if head != l_head {
                            let desc = self.graph.as_ref().map(|graph| graph.descendants(head));
                            if self.commit_in_raw_range(ctx, head, desc.as_ref(), (l_base, l_head))
                            {
                                rewritten_anchors.insert(head);
                            }
                        }
                    }
                    for commit in &raw {
                        if commit != u_head {
                            let current = self.current_commit(commit);
                            if current != commit.as_str()
                                && rewritten_anchors.contains(current.as_str())
                            {
                                if let Some(prefix) = self.raw_range_commits(ctx, (u_base, commit))
                                {
                                    below.extend(prefix);
                                }
                            }
                        }
                    }
                }
            }

            // A lower change that moved forward with additional commits after
            // `state` was stacked on an earlier patchset head or explicit base
            // still owns the stacked prefix up to that anchor.
            if !matched_current {
                if let Some((l_base, l_head)) = commit_range(lower) {
                    let mut anchors: Vec<&str> = lower
                        .patchsets
                        .iter()
                        .map(|patchset| patchset.head.as_str())
                        .filter(|head| {
                            *head != u_head && *head != l_head && raw_set.contains(*head)
                        })
                        .collect();
                    if let Some(eb) = stacked_base
                        .filter(|eb| *eb != u_head && *eb != l_head && raw_set.contains(*eb))
                    {
                        if !anchors.contains(&eb) {
                            anchors.push(eb);
                        }
                    }
                    for anchor in anchors {
                        let desc = self.graph.as_ref().map(|graph| graph.descendants(anchor));
                        if self.commit_in_raw_range(ctx, anchor, desc.as_ref(), (l_base, l_head)) {
                            if let Some(prefix) = self.raw_range_commits(ctx, (l_base, anchor)) {
                                below.extend(prefix);
                            }
                        }
                    }
                }
            }
        }

        raw.into_iter()
            .filter(|commit| !below.contains(commit))
            .collect()
    }

    /// Own commits of `state`'s primary [`commit_range`], oldest first.
    fn own_primary_range(&self, ctx: &Ctx, state: &ChangeState) -> Vec<String> {
        commit_range(state)
            .map(|range| self.own_range_commits(ctx, state, range, explicit_base(state)))
            .unwrap_or_default()
    }

    /// Every commit `state` owns for noting and evidence export: its own
    /// primary range commits plus its integrated commit when outside that
    /// range and present in Git.
    fn own_commits_for(&self, ctx: &Ctx, state: &ChangeState) -> Vec<String> {
        let mut commits = self.own_primary_range(ctx, state);
        if let Some(integrated) = integrated_commit(state) {
            if self.commit_present(ctx, integrated)
                && !commits.iter().any(|commit| commit == integrated)
            {
                commits.push(integrated.to_string());
            }
        }
        commits
    }

    /// How far a lookup over these changes is authoritative: absent when every
    /// change and its commit history were read, otherwise its status and gaps.
    fn lookup(&self, matched: bool) -> Option<Value> {
        if self.unreadable.is_empty() && self.missing_history.is_empty() {
            return None;
        }
        let missing: Vec<&str> = self.missing_history.keys().map(String::as_str).collect();
        let statement = match (matched, !self.unreadable.is_empty(), !missing.is_empty()) {
            (true, true, false) => "a change whose state could not be read might also record this commit, so the match may not be unique",
            (true, false, true) => "a change whose commit history is missing from this repository might also record this commit, so the match may not be unique",
            (true, true, true) => "an unreadable change or a change whose commit history is missing from this repository might also record this commit, so the match may not be unique",
            (false, true, false) => "no readable change records this commit, and a change whose state could not be read might",
            (false, false, true) => "no change with readable history records this commit, and a change whose commit history is missing from this repository might",
            (false, true, true) => "no change with readable history records this commit, and an unreadable change or one with missing commit history might",
            _ => unreachable!(),
        };
        let mut out = json!({
            "status": if matched { "may-not-be-unique" } else { "unresolved" },
            "unreadable": self.unreadable,
            "statement": statement,
        });
        if !missing.is_empty() {
            out["missing_history"] = json!(missing);
        }
        Some(out)
    }

    /// The answer for a commit no readable change with complete history
    /// records: an authoritative no-match only when every change and its
    /// commit history were read.
    fn no_match(&self) -> String {
        let missing: Vec<&str> = self.missing_history.keys().map(String::as_str).collect();
        match (!self.unreadable.is_empty(), !missing.is_empty()) {
            (false, false) => "no change records this commit".to_string(),
            (true, false) => format!(
                "no readable change records this commit; unreadable changes might: {}",
                self.unreadable.join(", ")
            ),
            (false, true) => format!(
                "no change with readable history records this commit; changes with missing commit history might: {}",
                missing.join(", ")
            ),
            (true, true) => format!(
                "no change with readable history records this commit; unreadable changes might: {}; changes with missing commit history might: {}",
                self.unreadable.join(", "),
                missing.join(", ")
            ),
        }
    }

    fn note_no_match(&self, short_commit: &str) -> String {
        let missing: Vec<&str> = self.missing_history.keys().map(String::as_str).collect();
        match (!self.unreadable.is_empty(), !missing.is_empty()) {
            (false, false) => {
                format!("no change records {short_commit}: its note is left as it is")
            }
            (true, false) => format!(
                "no readable change records {short_commit}: its note is left as it is; unreadable changes might: {}",
                self.unreadable.join(", ")
            ),
            (false, true) => format!(
                "no change with readable history records {short_commit}: its note is left as it is; changes with missing commit history might: {}",
                missing.join(", ")
            ),
            (true, true) => format!(
                "no change with readable history records {short_commit}: its note is left as it is; unreadable changes might: {}; changes with missing commit history might: {}",
                self.unreadable.join(", "),
                missing.join(", ")
            ),
        }
    }

    /// Changes whose recorded revisions name `revision` directly (exact match
    /// or unique-prefix match of at least 7 hex characters) when `revision` is
    /// absent from Git.
    fn changes_naming_missing_revision(&self, revision: &str) -> Vec<&str> {
        let rev = revision.trim().to_ascii_lowercase();
        let hex_prefix = rev.len() >= 7 && rev.bytes().all(|b| b.is_ascii_hexdigit());
        let matches = |recorded: &str| -> bool {
            recorded.eq_ignore_ascii_case(&rev)
                || (hex_prefix && recorded.to_ascii_lowercase().starts_with(&rev))
        };
        let mut ids = Vec::new();
        for state in &self.states {
            let named = commit_range(state).is_some_and(|(b, h)| matches(b) || matches(h))
                || replayed_range(state).is_some_and(|(b, h)| matches(b) || matches(h))
                || integrated_commit(state).is_some_and(matches)
                || state.patchsets.iter().any(|patchset| {
                    matches(&patchset.head)
                        || matches(&patchset.base)
                        || patchset.merge_base.as_deref().is_some_and(matches)
                });
            if named {
                ids.push(state.change_id.as_str());
            }
        }
        ids
    }
}

/// How a caller-supplied revision resolved before ownership lookup.
enum TargetCommit {
    /// The commit exists in this repository.
    Present(String),
    /// The commit is missing from Git, but an admitted rewrite maps it to
    /// `successor`, which exists in this repository.
    MissingRewritten { original: String, successor: String },
}

fn resolve_target_commit(
    ctx: &Ctx,
    changes: &Changes,
    revision: &str,
    not_found_context: &str,
) -> Result<TargetCommit> {
    match gitio::rev_parse(&ctx.cwd, revision) {
        Ok(commit) => Ok(TargetCommit::Present(commit)),
        Err(git_error) => {
            if !changes.rewrites.is_empty() {
                match changes.rewrites.fate(revision)? {
                    Some(crate::rewrite::Fate::Rewritten(successor)) => {
                        match gitio::rev_parse(&ctx.cwd, &successor) {
                            Ok(resolved) => {
                                return Ok(TargetCommit::MissingRewritten {
                                    original: revision.to_string(),
                                    successor: resolved,
                                });
                            }
                            Err(_) => {
                                bail!(
                                    "commit {revision} was rewritten to {successor}, which is missing from this repository"
                                );
                            }
                        }
                    }
                    Some(crate::rewrite::Fate::Dropped) => {
                        bail!(
                            "commit {revision} was dropped by a recorded history rewrite and is not in this repository"
                        );
                    }
                    None => {}
                }
            }
            let recorded = changes.changes_naming_missing_revision(revision);
            if !recorded.is_empty() {
                bail!(
                    "commit {revision} is recorded by {} but its history is missing from this repository",
                    recorded.join(", ")
                );
            }
            Err(git_error).with_context(|| not_found_context.to_string())
        }
    }
}

fn bail_ambiguous(commit: &str, ids: &[&str]) -> anyhow::Error {
    let mut sorted: Vec<&str> = ids.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    anyhow::anyhow!(
        "commit {commit} belongs to several changes ({}); name one with `arc run cost show <change>`",
        sorted.join(", ")
    )
}

/// Resolve a commit present in Git to the one change that owns it, using the
/// shared own-commit ownership rule across primary ranges, replayed landing
/// ranges, admitted history rewrites, and earlier replaced patchsets.
fn locate_present(
    ctx: &Ctx,
    changes: &Changes,
    commit: &str,
    allow_rewrite: bool,
) -> Result<Option<Located>> {
    let descendants = changes
        .graph
        .as_ref()
        .map(|graph| graph.descendants(commit));

    // Tier 1: Own primary commits (current patchset or landed range, minus
    // standing lower stacked changes, plus integration commit).
    let mut primary: Vec<(&ChangeState, Vec<String>, Place)> = Vec::new();
    for state in &changes.states {
        let is_integrated = integrated_commit(state) == Some(commit);
        let in_raw = commit_range(state).is_some_and(|range| {
            changes.commit_in_raw_range(ctx, commit, descendants.as_ref(), range)
        });
        if !is_integrated && !in_raw {
            continue;
        }
        let own = changes.own_primary_range(ctx, state);
        if let Some(index) = own.iter().position(|held| held == commit) {
            primary.push((state, own, Place::Commit(index + 1)));
        } else if is_integrated {
            primary.push((state, own, Place::Integration));
        }
    }
    if primary.len() > 1 {
        let ids: Vec<&str> = primary
            .iter()
            .map(|(state, _, _)| state.change_id.as_str())
            .collect();
        return Err(bail_ambiguous(commit, &ids));
    }
    if let Some((state, commits, place)) = primary.pop() {
        return Ok(Some(Located {
            state: state.clone(),
            commits,
            place,
            metadata_commit: None,
        }));
    }

    // Tier 2: Own replayed commits (commits a landing replayed onto other
    // commits, with the same stack exclusion applied).
    let mut replayed: Vec<&ChangeState> = Vec::new();
    for state in &changes.states {
        let Some(range) = replayed_range(state) else {
            continue;
        };
        if !changes.commit_in_raw_range(ctx, commit, descendants.as_ref(), range) {
            continue;
        }
        let own_replayed = changes.own_range_commits(ctx, state, range, None);
        if own_replayed.iter().any(|held| held == commit) {
            replayed.push(state);
        }
    }
    if replayed.len() > 1 {
        let ids: Vec<&str> = replayed
            .iter()
            .map(|state| state.change_id.as_str())
            .collect();
        return Err(bail_ambiguous(commit, &ids));
    }
    if let Some(state) = replayed.pop() {
        let commits = changes.own_primary_range(ctx, state);
        return Ok(Some(Located {
            state: state.clone(),
            commits,
            place: Place::Replayed,
            metadata_commit: None,
        }));
    }

    // Tier 3: Admitted history rewrites (`arc rebase --parent`, `arc history
    // rewrite`, `arc rewrite`).
    if allow_rewrite && !changes.rewrites.is_empty() {
        if let Some(crate::rewrite::Fate::Rewritten(successor)) = changes.rewrites.fate(commit)? {
            match gitio::rev_parse(&ctx.cwd, &successor) {
                Ok(resolved) => {
                    if let Some(mut located) = locate_present(ctx, changes, &resolved, false)? {
                        located.place = Place::Rewritten {
                            successor: resolved,
                        };
                        return Ok(Some(located));
                    }
                }
                Err(_) => {
                    bail!(
                        "commit {commit} was rewritten to {successor}, which is missing from this repository"
                    );
                }
            }
        }
    }

    // Tier 4a: Earlier replaced patchset heads.
    let mut earlier_heads: Vec<&ChangeState> = changes
        .states
        .iter()
        .filter(|state| earlier_patchsets(state).any(|(_, head)| head == commit))
        .collect();
    if earlier_heads.len() > 1 {
        let ids: Vec<&str> = earlier_heads
            .iter()
            .map(|state| state.change_id.as_str())
            .collect();
        return Err(bail_ambiguous(commit, &ids));
    }
    if let Some(state) = earlier_heads.pop() {
        let commits = changes.own_primary_range(ctx, state);
        return Ok(Some(Located {
            state: state.clone(),
            commits,
            place: Place::Earlier,
            metadata_commit: None,
        }));
    }

    // Tier 4b: Earlier replaced patchset interior commits (for example after a
    // rebase that replaced a multi-commit patchset without a rewrite map).
    let mut earlier_ranges: Vec<&ChangeState> = Vec::new();
    for state in &changes.states {
        let matched = earlier_patchsets(state).any(|range| {
            if !changes.commit_in_raw_range(ctx, commit, descendants.as_ref(), range) {
                return false;
            }
            let own = changes.own_range_commits(ctx, state, range, None);
            if !own.iter().any(|held| held == commit) {
                return false;
            }
            // Exclude commits owned by another change's earlier patchset whose
            // head lies strictly inside this earlier patchset range.
            let (_, u_head) = range;
            let raw_set: HashSet<&str> = own.iter().map(String::as_str).collect();
            let below_earlier = changes.states.iter().any(|other| {
                if other.change_id == state.change_id || !stands(other) {
                    return false;
                }
                earlier_patchsets(other).any(|(l_base, l_head)| {
                    l_head != u_head
                        && raw_set.contains(l_head)
                        && changes.commit_in_raw_range(
                            ctx,
                            commit,
                            descendants.as_ref(),
                            (l_base, l_head),
                        )
                })
            });
            !below_earlier
        });
        if matched {
            earlier_ranges.push(state);
        }
    }
    if earlier_ranges.len() > 1 {
        let ids: Vec<&str> = earlier_ranges
            .iter()
            .map(|state| state.change_id.as_str())
            .collect();
        return Err(bail_ambiguous(commit, &ids));
    }
    if let Some(state) = earlier_ranges.pop() {
        let commits = changes.own_primary_range(ctx, state);
        return Ok(Some(Located {
            state: state.clone(),
            commits,
            place: Place::Earlier,
            metadata_commit: None,
        }));
    }

    Ok(None)
}

/// Resolve a commit (present in Git or rewritten to a surviving commit) to the
/// change that owns it.
fn locate_target(ctx: &Ctx, changes: &Changes, target: &TargetCommit) -> Result<Option<Located>> {
    match target {
        TargetCommit::Present(commit) => locate_present(ctx, changes, commit, true),
        TargetCommit::MissingRewritten {
            original,
            successor,
        } => {
            let Some(mut located) = locate_present(ctx, changes, successor, false)? else {
                return Ok(None);
            };
            eprintln!(
                "note: {} is missing from this repository and was rewritten to {}; reading commit metadata from the surviving commit",
                short(original),
                short(successor)
            );
            located.place = Place::Rewritten {
                successor: successor.clone(),
            };
            located.metadata_commit = Some(successor.clone());
            Ok(Some(located))
        }
    }
}

fn subject(message: &[u8]) -> String {
    String::from_utf8_lossy(message)
        .lines()
        .next()
        .unwrap_or_default()
        .to_string()
}

/// The role a session's own events give it that answers a trailer, beside the
/// executors bound to the change's runs in that role.
fn acting_role(trailer: &str) -> &'static str {
    match trailer {
        "Reviewed-by" => "reviewer",
        _ => "orchestrator",
    }
}

/// One session behind a trailer, with its whole figure as the change view
/// shares it and the status word the change's table gives its row.
fn session_entry(report: &Value, change_key: &str, key: &str, kind: &str) -> Value {
    let row = report["sessions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|row| row["key"] == key);
    let Some(row) = row else {
        return json!({"key": key, "kind": kind, "status": "unmeasured", "measurement": "unmeasured"});
    };
    let status = report["table"]["rows"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|row| row["key"] == key)
        .map_or(Value::Null, |row| row["status"].clone());
    let item = report["work"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|item| item["key"] == change_key);
    let listed = |field: &Value| {
        field
            .as_array()
            .is_some_and(|keys| keys.iter().any(|held| held == key))
    };
    let divided = item.is_some_and(|item| listed(&item["direct"]["shares"]));
    let shared = divided || item.is_some_and(|item| listed(&item["shared"]));
    let mut entry = json!({
        "key": key,
        "kind": row["kind"],
        "per_run": row["per_run"],
        "shared": shared,
        "status": status,
        "measurement": row["measurement"]["status"],
        "source": row["measurement"]["source"],
        "totals": row["totals"],
    });
    if divided {
        if let Some(share) = row["split"]["shares"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|share| share["work"] == change_key)
        {
            entry["share"] = share["totals"].clone();
        }
    }
    entry
}

/// The sessions the ledger records behind one role trailer.
fn trailer_row(trailer: &str, value: &str, cost: &CostView, change_key: &str) -> Value {
    let model = crate::trailers::coordinate_model(value);
    let mut keys: BTreeMap<String, &str> = BTreeMap::new();
    let mut unmeasured: BTreeMap<String, String> = BTreeMap::new();
    let mut sources: BTreeMap<String, &str> = BTreeMap::new();
    let mut unestablished: Vec<Value> = Vec::new();
    if let Some(model) = model {
        let executor_role = match trailer {
            "Implemented-by" => Some("implementer"),
            "Reviewed-by" => Some("reviewer"),
            _ => None,
        };
        for run in cost
            .runs
            .iter()
            .filter(|run| run.work == change_key && Some(run.role) == executor_role)
        {
            if run.model.as_deref() == Some(model) {
                for session in &run.sessions {
                    keys.insert(session.clone(), "executor");
                }
            }
        }
        if trailer != "Implemented-by" {
            let role = acting_role(trailer);
            let harness = value.trim().split_once(':').map(|(harness, _)| harness);
            for acting in cost
                .acting
                .iter()
                .filter(|acting| acting.roles.contains(role))
            {
                // An executor its binding already matched is listed once.
                if keys.contains_key(&acting.key) {
                    continue;
                }
                match acting_model(acting, role) {
                    Some((models, source)) if models.contains(model) => {
                        keys.insert(acting.key.clone(), acting.kind);
                        sources.insert(acting.key.clone(), source);
                        if let Some(reason) = &acting.unmeasured {
                            unmeasured.insert(acting.key.clone(), reason.clone());
                        }
                    }
                    None if harness
                        .is_some_and(|harness| acting.key.starts_with(&format!("{harness}:"))) =>
                    {
                        unestablished.push(json!({"key": acting.key, "reason": UNESTABLISHED}));
                    }
                    _ => {}
                }
            }
        }
    }
    let sessions: Vec<Value> = keys
        .iter()
        .map(|(key, kind)| {
            let mut entry = session_entry(&cost.report, change_key, key, kind);
            if let Some(reason) = unmeasured.get(key) {
                entry["reason"] = json!(reason);
            }
            if let Some(source) = sources.get(key) {
                entry["model_source"] = json!(source);
            }
            entry
        })
        .collect();
    let mut row = json!({
        "trailer": trailer,
        "value": value,
        "model": model,
        "status": if sessions.is_empty() { "no-session-recorded" } else { "recorded" },
        "sessions": sessions,
    });
    if !unestablished.is_empty() {
        row["unestablished"] = json!(unestablished);
    }
    row
}

/// Why a session holding a trailer's role by its events is not matched to it.
const UNESTABLISHED: &str = "no model of its own is established";

/// The models that answer for a session in `role`, with their source: those
/// its own events, or the subject recorded on its behalf, declared in the
/// role, else the one its recording says served it. The invoker's model on
/// an event recorded on its behalf is never its own.
fn acting_model<'a>(acting: &'a Acting, role: &str) -> Option<(BTreeSet<&'a str>, &'static str)> {
    match acting.models.get(role).filter(|models| !models.is_empty()) {
        Some(models) => Some((models.iter().map(String::as_str).collect(), "events")),
        None => acting
            .served
            .as_deref()
            .map(|served| (BTreeSet::from([served]), "recording")),
    }
}

fn shared_statement(commits: usize) -> String {
    format!("figures are shared by the change's {commits} commits; no figure is per commit")
}

/// The view of `commit`, one of `located`'s change's commits, over the
/// change's own cost read.
fn view_of(ctx: &Ctx, commit: &str, located: &Located, cost: &CostView) -> Result<Value> {
    let change_key = format!("change:{}", located.state.change_id);
    let metadata_commit = located.metadata_commit.as_deref().unwrap_or(commit);
    let revisions: Vec<&str> = std::iter::once(metadata_commit)
        .chain(located.commits.iter().map(String::as_str))
        .collect();
    let read = gitio::read_commits(&ctx.cwd, &revisions)?;
    let roles: Vec<Value> = crate::trailers::contribution_trailers(&read[0].message)
        .iter()
        .map(|(trailer, value)| trailer_row(trailer, value, cost, &change_key))
        .collect();
    let commits: Vec<Value> = located
        .commits
        .iter()
        .zip(&read[1..])
        .map(|(sha, held)| json!({"sha": sha, "subject": subject(&held.message)}))
        .collect();
    let of = located.commits.len();
    let position = match &located.place {
        Place::Commit(index) => json!({"index": index, "of": of}),
        Place::Integration => json!({"index": null, "of": of, "role": "integration"}),
        Place::Replayed => json!({"index": null, "of": of, "role": "replayed"}),
        Place::Rewritten { successor } => {
            json!({"index": null, "of": of, "role": "rewritten", "successor": successor})
        }
        Place::Earlier => json!({"index": null, "of": of, "role": "earlier-patchset"}),
    };
    Ok(json!({
        "schema": COMMIT_SCHEMA,
        "commit": commit,
        "subject": subject(&read[0].message),
        "change": {
            "id": located.state.change_id,
            "title": located.state.title,
            "status": change_status(&located.state),
            "integrated_commit": integrated_commit(&located.state),
        },
        "position": position,
        "commits": commits,
        "statement": shared_statement(of),
        "roles": roles,
        "cost": cost.report.clone(),
    }))
}

/// The view of any commit: the change's figures, or the answer that no
/// change records it.
fn commit_view(
    ctx: &Ctx,
    revision: &str,
    prices: Option<&std::path::Path>,
    output: CostOutput,
) -> Result<Value> {
    let changes = Changes::read(ctx)?;
    let target = resolve_target_commit(
        ctx,
        &changes,
        revision,
        &format!("{revision} is not a commit"),
    )?;
    let commit = match &target {
        TargetCommit::Present(commit) => commit.clone(),
        TargetCommit::MissingRewritten { original, .. } => original.clone(),
    };
    let mut view = match locate_target(ctx, &changes, &target)? {
        Some(located) => {
            let cost = read_cost(
                ctx,
                &located.state.change_id,
                prices,
                &Backends::default(),
                output,
            )?;
            view_of(ctx, &commit, &located, &cost)?
        }
        None => json!({
            "schema": COMMIT_SCHEMA,
            "commit": commit,
            "change": null,
            "answer": changes.no_match(),
        }),
    };
    if let Some(lookup) = changes.lookup(!view["change"].is_null()) {
        view["lookup"] = lookup;
    }
    Ok(view)
}

fn short(sha: &str) -> &str {
    &sha[..sha.len().min(12)]
}

/// What a note may say of a trailer value: one that is not portable text is
/// named and withheld.
fn trailer_value(value: &str, detail: bool) -> String {
    if detail || portable_cost_metadata(value) {
        value.to_string()
    } else {
        "(value withheld: not portable)".to_string()
    }
}

/// The text form of a commit view. Without `detail`, no free-form text of the
/// commit or the change (subjects, title) appears: a note rides with its
/// commit and carries only what the ledger's figures admit for transport.
fn view_text(view: &Value, detail: bool) -> String {
    let mut out = String::new();
    let sha = view["commit"].as_str().unwrap_or_default();
    let free = |value: &Value| match value.as_str() {
        Some(text) if detail => format!(" {text}"),
        _ => String::new(),
    };
    emit!(out, "commit {}{}", short(sha), free(&view["subject"]));
    if view["lookup"]["status"] == "may-not-be-unique" {
        let unreadable: Vec<&str> = view["lookup"]["unreadable"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let missing: Vec<&str> = view["lookup"]["missing_history"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let mut reasons = Vec::new();
        if !unreadable.is_empty() {
            reasons.push(format!(
                "unreadable changes might also record the commit: {}",
                unreadable.join(", ")
            ));
        }
        if !missing.is_empty() {
            reasons.push(format!(
                "changes with missing commit history might also record the commit: {}",
                missing.join(", ")
            ));
        }
        if !reasons.is_empty() {
            emit!(out, "this match may not be unique: {}", reasons.join("; "));
        }
    }
    if view["change"].is_null() {
        emit!(out, "{}", view["answer"].as_str().unwrap_or_default());
        return out;
    }
    let change = &view["change"];
    emit!(
        out,
        "change {} [{}]{}",
        change["id"].as_str().unwrap_or_default(),
        change["status"].as_str().unwrap_or_default(),
        free(&change["title"])
    );
    let of = view["position"]["of"].as_u64().unwrap_or_default();
    match (
        view["position"]["index"].as_u64(),
        view["position"]["role"].as_str(),
    ) {
        (Some(index), _) => emit!(out, "commit {index} of {of}"),
        (None, Some("integration")) => {
            emit!(out, "the integration commit of the change's {of} commits")
        }
        (None, Some("replayed")) => emit!(
            out,
            "a commit a landing replayed; the change landed as {of} commits"
        ),
        (None, Some("rewritten")) => {
            let successor = view["position"]["successor"].as_str().unwrap_or_default();
            emit!(
                out,
                "a commit rewritten to {}; the change now holds {of} commits",
                short(successor)
            );
        }
        _ => emit!(
            out,
            "a commit of an earlier patchset; the change now holds {of} commits"
        ),
    }
    for (index, held) in view["commits"].as_array().into_iter().flatten().enumerate() {
        let sibling = held["sha"].as_str().unwrap_or_default();
        emit!(
            out,
            "  {} {}{}{}",
            index + 1,
            short(sibling),
            free(&held["subject"]),
            if sibling == sha {
                "  (this commit)"
            } else {
                ""
            }
        );
    }
    emit!(out, "{}", view["statement"].as_str().unwrap_or_default());
    emit!(out, "roles");
    for role in view["roles"].as_array().into_iter().flatten() {
        emit!(
            out,
            "  {} {}",
            role["trailer"].as_str().unwrap_or_default(),
            trailer_value(role["value"].as_str().unwrap_or_default(), detail)
        );
        let sessions = role["sessions"].as_array().cloned().unwrap_or_default();
        let unestablished = role["unestablished"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if sessions.is_empty() && unestablished.is_empty() {
            emit!(out, "    no session recorded");
        }
        for unmatched in &unestablished {
            let key = &unmatched["key"];
            let kind = view["cost"]["sessions"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|row| &row["key"] == key)
                .and_then(|row| row["kind"].as_str())
                .unwrap_or("participant");
            emit!(
                out,
                "    {kind} {}  unmatched: {}",
                key.as_str().unwrap_or_default(),
                unmatched["reason"].as_str().unwrap_or_default()
            );
        }
        for session in &sessions {
            emit!(
                out,
                "    {} {}  {}{}",
                session["kind"].as_str().unwrap_or_default(),
                session["key"].as_str().unwrap_or_default(),
                session["status"].as_str().unwrap_or_default(),
                session["reason"]
                    .as_str()
                    .map_or(String::new(), |reason| format!(": {reason}"))
            );
            if session["model_source"] == "recording" {
                emit!(out, "      model from its recording");
            }
            if session["totals"].is_object() {
                write_totals(&mut out, "      ", "whole", &session["totals"]);
            }
            if session["share"].is_object() {
                write_totals(&mut out, "      ", "share of the change", &session["share"]);
            }
        }
    }
    emit!(out, "cost");
    out.push_str(&report_text(&view["cost"]));
    out
}

/// Print the cost view of a commit.
pub fn show_commit_cost(
    ctx: &Ctx,
    revision: &str,
    prices: Option<&std::path::Path>,
    json: bool,
) -> Result<()> {
    let view = commit_view(ctx, revision, prices, CostOutput::show(json))?;
    if json {
        println!("{}", serde_json::to_string_pretty(&view)?);
    } else {
        print!("{}", view_text(&view, true));
    }
    Ok(())
}

/// Each note line must pass the transport check for retained cost facts.
/// A refusal identifies the section and line number without quoting the line.
fn check_portable(text: &str) -> Result<()> {
    let mut section = "commit";
    for (index, line) in text.lines().enumerate() {
        if matches!(line, "roles" | "cost" | "union" | "sessions" | "coverage") {
            section = line;
        }
        if !portable_cost_metadata(line) {
            bail!("note text is not portable: {section} line {} carries a path separator, tilde or control character", index + 1);
        }
    }
    Ok(())
}

/// What a note holds past its opening line, which names when it was read.
fn note_body(view: &Value) -> String {
    let mut body = String::new();
    emit!(
        body,
        "a dollar figure is a harness-calculated estimate on the accounting basis shown beside it, never a charge; the ledger and its retained facts are the source, and this note is a cache of one read"
    );
    body.push_str(&view_text(view, false));
    body
}

fn note_text(view: &Value) -> Result<String> {
    let text = format!(
        "arc cost as of {} reader {TAPES_READER}\n{}",
        chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ"),
        note_body(view)
    );
    check_portable(&text)?;
    Ok(text)
}

/// The note's text past its opening line.
fn beyond_opening(text: &str) -> &str {
    text.split_once('\n')
        .map_or("", |(_, rest)| rest)
        .trim_end()
}

/// What noting one commit did.
enum Noted {
    Written,
    Unchanged,
    /// The note's text is not portable; the reason.
    Refused(String),
}

/// One scheduled note write for a commit.
struct NoteJob {
    change_id: String,
    refresh: bool,
    looked_up: bool,
    place: Place,
}

/// Per-change state and own commit range shared across all notes written for
/// that change.
struct NoteTarget {
    state: ChangeState,
    own_range: Vec<String>,
}

/// Note each change's commits from one read of its cost view, dropped before
/// the next change's is read, recording what noting each commit did. Every
/// change's view is read through the one set of tapes backends.
fn note_changes<'a>(
    ctx: &Ctx,
    backends: &Backends,
    by_change: &BTreeMap<&str, Vec<&'a str>>,
    jobs: &BTreeMap<String, NoteJob>,
    targets: &BTreeMap<String, NoteTarget>,
    changes: &Changes,
    outcomes: &mut BTreeMap<&'a str, Noted>,
) -> Result<()> {
    for (change_id, commits) in by_change {
        let cost = read_cost(ctx, change_id, None, backends, CostOutput::Note)?;
        let target = &targets[*change_id];
        for commit in commits {
            let job = &jobs[*commit];
            let located = Located {
                place: job.place.clone(),
                state: target.state.clone(),
                commits: target.own_range.clone(),
                metadata_commit: None,
            };
            let mut view = view_of(ctx, commit, &located, &cost)?;
            if let Some(lookup) = job.looked_up.then(|| changes.lookup(true)).flatten() {
                view["lookup"] = lookup;
            }
            let outcome = match note_text(&view) {
                Ok(text) => {
                    let unchanged = job.refresh
                        && gitio::read_note(&ctx.cwd, NOTES, commit)?
                            .is_some_and(|held| beyond_opening(&held) == beyond_opening(&text));
                    if unchanged {
                        Noted::Unchanged
                    } else {
                        gitio::set_note(&ctx.cwd, NOTES, commit, &text)?;
                        Noted::Written
                    }
                }
                Err(error) => Noted::Refused(error.to_string()),
            };
            outcomes.insert(commit, outcome);
        }
    }
    Ok(())
}

/// Write the note on each own commit a change holds, or, with `all`, refresh
/// every noted commit whose text a newer read changes.
pub fn note_cost(ctx: &Ctx, target: Option<&str>, all: bool) -> Result<()> {
    let store = ctx.store()?;
    crate::store::share_reads();
    let changes = Changes::read(ctx)?;
    let mut targets: BTreeMap<String, NoteTarget> = BTreeMap::new();
    let mut jobs: BTreeMap<String, NoteJob> = BTreeMap::new();
    if let Some(target) = target {
        let mut looked_up = false;
        let state = match store.resolve_change(target) {
            Ok(change_id) => match changes.state(&change_id) {
                Some(state) => state.clone(),
                None => store.read()?.state(&change_id)?,
            },
            Err(_) => {
                let resolved = resolve_target_commit(
                    ctx,
                    &changes,
                    target,
                    &format!("{target} is neither a change nor a commit"),
                )?;
                looked_up = true;
                match locate_target(ctx, &changes, &resolved)? {
                    Some(located) => located.state,
                    None => bail!("{}", changes.no_match()),
                }
            }
        };
        if let Some(reason) = changes.missing_primary_history.get(&state.change_id) {
            bail!(
                "cannot note {}: commit history is missing from this repository ({reason})",
                state.change_id
            );
        }
        let own_range = changes.own_primary_range(ctx, &state);
        for (index, commit) in own_range.iter().enumerate() {
            jobs.insert(
                commit.clone(),
                NoteJob {
                    change_id: state.change_id.clone(),
                    refresh: false,
                    looked_up,
                    place: Place::Commit(index + 1),
                },
            );
        }
        if let Some(integrated) = integrated_commit(&state) {
            if !own_range.iter().any(|commit| commit == integrated) {
                jobs.insert(
                    integrated.to_string(),
                    NoteJob {
                        change_id: state.change_id.clone(),
                        refresh: false,
                        looked_up,
                        place: Place::Integration,
                    },
                );
            }
        }
        targets.insert(state.change_id.clone(), NoteTarget { state, own_range });
    }
    if all {
        for commit in gitio::noted_commits(&ctx.cwd, NOTES)? {
            if jobs.contains_key(&commit) {
                continue;
            }
            match locate_present(ctx, &changes, &commit, true)? {
                Some(located) => {
                    let change_id = located.state.change_id.clone();
                    targets
                        .entry(change_id.clone())
                        .or_insert_with(|| NoteTarget {
                            state: located.state,
                            own_range: located.commits,
                        });
                    jobs.insert(
                        commit,
                        NoteJob {
                            change_id,
                            refresh: true,
                            looked_up: true,
                            place: located.place,
                        },
                    );
                }
                None => println!("{}", changes.note_no_match(short(&commit))),
            }
        }
    }
    // A change's view is read once and dropped once its commits are noted,
    // so the batch holds one view at a time.
    let mut by_change: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (commit, job) in &jobs {
        by_change.entry(&job.change_id).or_default().push(commit);
    }
    let mut outcomes = BTreeMap::new();
    let noting = note_changes(
        ctx,
        &Backends::for_notes(by_change.len()),
        &by_change,
        &jobs,
        &targets,
        &changes,
        &mut outcomes,
    );
    // Outcomes are reported in commit order, including those noted before
    // a failure.
    let mut refused = 0usize;
    for (commit, outcome) in &outcomes {
        match outcome {
            Noted::Refused(error) => {
                eprintln!("{}: {error}", short(commit));
                refused += 1;
            }
            Noted::Unchanged => println!("unchanged: {}", short(commit)),
            Noted::Written => println!("written: {}", short(commit)),
        }
    }
    noting?;
    if refused > 0 {
        bail!("{refused} notes refused: their text is not portable");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn note_text_with_a_path_separator_or_control_character_is_refused() {
        assert!(check_portable("a line\nanother line\n").is_ok());
        for line in ["a/b", "a\\b", "~", "a\u{7}b"] {
            assert!(
                check_portable(&format!("fine\n{line}\n")).is_err(),
                "{line:?}"
            );
        }
    }

    #[test]
    fn a_trailer_value_that_is_not_portable_text_is_withheld_from_a_note() {
        assert_eq!(trailer_value("pi:model#high", false), "pi:model#high");
        assert_eq!(
            trailer_value("pi:vendor/model#high", false),
            "(value withheld: not portable)"
        );
        assert_eq!(
            trailer_value("pi:vendor/model#high", true),
            "pi:vendor/model#high"
        );
    }
}
