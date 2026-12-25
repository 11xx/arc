//! Exact local links for the full startup read. Every index is relative to
//! its recorded parent. Local sources expose only validated bare artifact
//! filenames (<= 96 B); titles, paths and bodies stay off the wire.

use super::{event_id, gitio, Anchor, ChangeState, Ctx, Fact, States, Store, View};
use crate::commands::progress::reader::{recorded_stage, ItemRow};
use crate::commands::run::{self, RunSubject};
use crate::config;
use crate::ids;
use crate::journal::{self, milestone, series, JournalEvent};
use crate::model::{Closure, DebtImportance, Payload};
use anyhow::Result;
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

const MAX_IDENTIFIER_BYTES: usize = 96;

fn valid_slug(value: &str) -> bool {
    if value.is_empty() || value.len() > MAX_IDENTIFIER_BYTES {
        return false;
    }
    let mut prev_hyphen = true;
    for b in value.bytes() {
        if b == b'-' {
            if prev_hyphen {
                return false;
            }
            prev_hyphen = true;
        } else if b.is_ascii_lowercase() || b.is_ascii_digit() {
            prev_hyphen = false;
        } else {
            return false;
        }
    }
    !prev_hyphen
}

fn valid_artifact_file(file: &str) -> Option<&str> {
    if file.len() > MAX_IDENTIFIER_BYTES || series::bare_artifact_kind(file).is_none() {
        return None;
    }
    let (ts, topic, kind) = journal::parse_artifact_name(file)?;
    let valid_ts = !ts.is_empty()
        && ts.len() <= 24
        && ts
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'T' | b'Z'));
    (valid_ts && valid_slug(&topic) && valid_slug(&kind)).then_some(file)
}

fn valid_series_file(file: &str) -> Option<&str> {
    valid_artifact_file(file)
        .filter(|f| series::bare_artifact_kind(f).as_deref() == Some(series::KIND))
}

fn valid_question_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 32
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn valid_session_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

pub(super) fn valid_branch_name(value: &str) -> Option<&str> {
    if value.is_empty()
        || value.len() > MAX_IDENTIFIER_BYTES
        || value.contains("..")
        || value.contains("://")
        || value.starts_with(['/', '.'])
        || value.ends_with(['/', '.'])
    {
        return None;
    }
    value
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/'))
        .then_some(value)
}

#[derive(Default)]
pub(super) struct BranchRef {
    pub(super) upstream_track: Option<(usize, usize)>,
}

/// Batched local ref, upstream-tracking, fork, and merge-base drift snapshot
/// populated from one `git for-each-ref` pass (plus at most one extra pass per
/// additional distinct open-change target branch).
#[derive(Default)]
pub(super) struct RefSnapshot {
    pub(super) origin_head: Option<String>,
    pub(super) branches: BTreeMap<String, BranchRef>,
    /// Map of `target_branch -> (branch -> commits behind target)`.
    pub(super) drift_by_target: BTreeMap<String, BTreeMap<String, usize>>,
}

pub(super) fn parse_upstream_track(upstream: &str, track: &str) -> Option<(usize, usize)> {
    if upstream.is_empty() {
        return None;
    }
    let track = track.trim();
    if track == "gone" {
        return None;
    }
    if track.is_empty() {
        return Some((0, 0));
    }
    let mut ahead = 0usize;
    let mut behind = 0usize;
    let mut matched = false;
    for part in track.split(',') {
        let part = part.trim();
        if let Some(n) = part.strip_prefix("ahead ") {
            ahead = n.trim().parse().ok()?;
            matched = true;
        } else {
            let n = part.strip_prefix("behind ")?;
            behind = n.trim().parse().ok()?;
            matched = true;
        }
    }
    matched.then_some((ahead, behind))
}

pub(super) fn parse_ahead_behind(field: &str) -> Option<(usize, usize)> {
    let mut parts = field.split_whitespace();
    let ahead = parts.next()?.parse().ok()?;
    let behind = parts.next()?.parse().ok()?;
    parts.next().is_none().then_some((ahead, behind))
}

impl RefSnapshot {
    pub(super) fn parse(out: &str, primary_target: Option<&str>) -> Self {
        let mut snapshot = Self::default();
        for line in out.lines() {
            let mut fields = line.split('\0');
            let Some(refname) = fields.next() else {
                continue;
            };
            let _oid = fields.next();
            let symref_short = fields.next().unwrap_or_default();
            let upstream = fields.next().unwrap_or_default();
            let track = fields.next().unwrap_or_default();
            let ab = fields.next();
            if refname == "refs/remotes/origin/HEAD" {
                if let Some(target) = symref_short
                    .strip_prefix("origin/")
                    .filter(|s| !s.is_empty())
                {
                    snapshot.origin_head = Some(target.to_owned());
                }
            } else if let Some(branch) = refname.strip_prefix("refs/heads/") {
                let upstream_track = parse_upstream_track(upstream, track);
                snapshot
                    .branches
                    .insert(branch.to_owned(), BranchRef { upstream_track });
                if let (Some(target), Some(ab)) = (primary_target, ab) {
                    if let Some((_, behind)) = parse_ahead_behind(ab) {
                        snapshot
                            .drift_by_target
                            .entry(target.to_owned())
                            .or_default()
                            .insert(branch.to_owned(), behind);
                    }
                }
            }
        }
        snapshot
    }

    pub(super) fn read(cwd: &Path, needed_targets: &[&str]) -> Self {
        let base_fmt = "--format=%(refname)%00%(objectname)%00%(symref:short)%00%(upstream)%00%(upstream:track,nobracket)";
        let primary_target = needed_targets.iter().copied().find_map(valid_branch_name);
        let mut snapshot = if let Some(target) = primary_target {
            let fmt = format!("{base_fmt}%00%(ahead-behind:refs/heads/{target})");
            match gitio::git(
                cwd,
                &[
                    "for-each-ref",
                    &fmt,
                    "refs/heads/",
                    "refs/remotes/origin/HEAD",
                ],
            ) {
                Ok(out) => Self::parse(&out, Some(target)),
                Err(_) => gitio::git(
                    cwd,
                    &[
                        "for-each-ref",
                        base_fmt,
                        "refs/heads/",
                        "refs/remotes/origin/HEAD",
                    ],
                )
                .map(|out| Self::parse(&out, None))
                .unwrap_or_default(),
            }
        } else {
            gitio::git(
                cwd,
                &[
                    "for-each-ref",
                    base_fmt,
                    "refs/heads/",
                    "refs/remotes/origin/HEAD",
                ],
            )
            .map(|out| Self::parse(&out, None))
            .unwrap_or_default()
        };

        for &raw_target in needed_targets {
            let Some(target) = valid_branch_name(raw_target) else {
                continue;
            };
            if snapshot.drift_by_target.contains_key(target)
                || !snapshot.branches.contains_key(target)
            {
                continue;
            }
            let fmt = format!("--format=%(refname:short)%00%(ahead-behind:refs/heads/{target})");
            if let Ok(out) = gitio::git(cwd, &["for-each-ref", &fmt, "refs/heads/"]) {
                let entry = snapshot
                    .drift_by_target
                    .entry(target.to_owned())
                    .or_default();
                for line in out.lines() {
                    let mut fields = line.split('\0');
                    if let (Some(branch), Some(ab)) = (fields.next(), fields.next()) {
                        if let Some((_, behind)) = parse_ahead_behind(ab) {
                            entry.insert(branch.to_owned(), behind);
                        }
                    }
                }
            }
        }
        snapshot
    }

    pub(super) fn default_branch(
        &self,
        states: &States,
        checkout_branch: Option<&str>,
        is_primary: bool,
    ) -> Option<String> {
        let working = |branch: &str| {
            crate::commands::fork::is_fork_branch(branch)
                || branch.starts_with("arc/")
                || states.values().any(|s| s.branch == branch)
        };
        if let Some(origin) = self
            .origin_head
            .as_deref()
            .filter(|b| !working(b) && self.branches.contains_key(*b))
        {
            return Some(origin.to_owned());
        }
        if is_primary {
            if let Some(branch) =
                checkout_branch.filter(|b| !working(b) && self.branches.contains_key(*b))
            {
                return Some(branch.to_owned());
            }
        }
        for candidate in ["master", "main"] {
            if self.branches.contains_key(candidate) && !working(candidate) {
                return Some(candidate.to_owned());
            }
        }
        let mut non_working = self.branches.keys().filter(|b| !working(b));
        let first = non_working.next()?;
        non_working.next().is_none().then(|| first.clone())
    }

    pub(super) fn repo_upstream_state(
        &self,
        default_branch: Option<&str>,
        checkout_branch: Option<&str>,
    ) -> Option<Value> {
        let branch = default_branch.or(checkout_branch)?;
        let safe_branch = valid_branch_name(branch)?;
        let (ahead, behind) = self.branches.get(branch)?.upstream_track?;
        Some(json!({
            "branch": safe_branch,
            "upstream_ahead": ahead,
            "upstream_behind": behind,
        }))
    }

    pub(super) fn drift_behind(&self, state: &ChangeState) -> Option<usize> {
        if state.is_closed() {
            return None;
        }
        self.drift_by_target
            .get(&state.target_branch)?
            .get(&state.branch)
            .copied()
    }
}

pub(super) fn choice_is_stale(
    state: &ChangeState,
    age_days: i64,
    drift: Option<usize>,
    now: DateTime<Utc>,
) -> bool {
    !state.is_closed()
        && (age_days >= 14
            || drift.is_some_and(|d| d >= 10)
            || state
                .claim
                .as_ref()
                .is_some_and(|c| crate::state::claim_timing_at(c, now).stale))
}

#[derive(Default)]
pub(super) struct ExitsInfo {
    /// Active series bare filename (validated <= 96 B) per linked local change ID.
    pub(super) change_series: BTreeMap<String, String>,
    /// True when active planning context exists (series, workbenches, open items,
    /// open questions, or active lanes).
    pub(super) has_planning_context: bool,
}

fn item_complete(item: &series::Item, states: &States) -> bool {
    if let Some(id) = local_change(item) {
        states
            .get(id)
            .and_then(|s| s.closure.as_ref())
            .is_some_and(|c| c.outcome == Closure::Integrated)
    } else {
        item.change.is_none() && item.state == series::ItemState::Done
    }
}

fn series_rows(
    local: &Local,
    states: &States,
    view: &mut View,
) -> (usize, BTreeMap<String, String>) {
    let (active, retired): (Vec<_>, Vec<_>) = series::series_files(&local.events)
        .iter()
        .filter_map(|file| series::replay(&local.events, file))
        .partition(|plan| plan.retired.is_none());
    let consumed = journal::consumed_files(&local.events);
    let total_active = active.len();
    let mut last_activity: BTreeMap<&str, (Option<DateTime<Utc>>, usize)> = BTreeMap::new();
    for (idx, event) in local.events.iter().enumerate() {
        if !event.known() {
            continue;
        }
        if let Some(file) = event.file.as_deref() {
            let ts = event.timestamp();
            last_activity
                .entry(file)
                .and_modify(|(best_ts, best_idx)| {
                    *best_ts = (*best_ts).max(ts);
                    *best_idx = idx;
                })
                .or_insert((ts, idx));
        }
    }
    let mut entries: Vec<_> = active
        .iter()
        .map(|plan| {
            let mut total = 0usize;
            let mut open = 0usize;
            let mut consumed_open = 0usize;
            for item in plan.items.iter().filter(|i| i.stands()) {
                total += 1;
                if !item_complete(item, states) {
                    open += 1;
                    if item.source.as_ref().is_some_and(|src| {
                        src.project.is_none() && consumed.contains(src.file.as_str())
                    }) {
                        consumed_open += 1;
                    }
                }
            }
            let (ts, idx) = last_activity
                .get(plan.file.as_str())
                .copied()
                .unwrap_or((None, 0));
            (plan, open, total, ts, idx, consumed_open)
        })
        .collect();
    entries.sort_by(|a, b| {
        (a.1 == 0)
            .cmp(&(b.1 == 0))
            .then_with(|| b.3.cmp(&a.3))
            .then_with(|| b.4.cmp(&a.4))
            .then_with(|| a.0.file.cmp(&b.0.file))
    });
    let mut change_series: BTreeMap<String, String> = BTreeMap::new();
    for (plan, ..) in &entries {
        if let Some(file) = valid_series_file(&plan.file) {
            for item in plan.items.iter().filter(|i| i.stands()) {
                if let Some(id) = local_change(item) {
                    change_series
                        .entry(id.to_owned())
                        .or_insert_with(|| file.to_owned());
                }
            }
        }
    }
    let rows = entries
        .into_iter()
        .map(|(plan, open, total, _, _, consumed_open)| {
            valid_series_file(&plan.file).map_or(Value::Null, |file| {
                let mut obj = json!({
                    "file": file,
                    "open": open,
                    "open_with_consumed_source": consumed_open,
                    "total": total,
                });
                if open == 0 {
                    let topic = journal::parse_artifact_name(file)
                        .map(|(_, t, _)| t)
                        .filter(|t| valid_slug(t))
                        .unwrap_or_else(|| file.to_owned());
                    obj["ready_to_retire"] = Value::Bool(true);
                    obj["retire_hint"] = Value::String(format!("arc progress retire {topic}"));
                }
                obj
            })
        });
    if total_active > 0 {
        view.rows("series", rows);
    }
    // Retirement alone does not establish delivery. Count only standing items
    // with independent completion evidence, even in a retired series.
    // Deduplicate by conclusion so one conclusion does not consume all 4 slots.
    let mut recent: Vec<_> = retired
        .iter()
        .filter_map(|plan| {
            let retirement = plan.retired.as_ref()?;
            let at = DateTime::parse_from_rfc3339(&retirement.at).ok()?;
            Some((at, plan, retirement))
        })
        .collect();
    recent.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.file.cmp(&b.1.file)));
    if !recent.is_empty() {
        let mut deduped: Vec<(&series::Series, Option<&str>, usize)> = Vec::new();
        let mut by_conclusion: BTreeMap<&str, usize> = BTreeMap::new();
        for (_, plan, retirement) in recent {
            let conclusion = retirement
                .by
                .as_deref()
                .and_then(valid_artifact_file)
                .filter(|name| name.ends_with("-conclusion.md"));
            if let Some(c) = conclusion {
                if let Some(&pos) = by_conclusion.get(c) {
                    deduped[pos].2 += 1;
                    continue;
                }
                if deduped.len() == 4 {
                    continue;
                }
                by_conclusion.insert(c, deduped.len());
                deduped.push((plan, Some(c), 1));
            } else if deduped.len() < 4 {
                deduped.push((plan, None, 1));
            }
        }
        let rows = deduped.into_iter().map(|(plan, conclusion, series_count)| {
            let Some(file) = valid_series_file(&plan.file) else {
                return Value::Null;
            };
            let mut counts = Counts::default();
            for item in plan.items.iter().filter(|item| item.stands()) {
                counts.observe(Some(item), states);
            }
            let mut obj = json!({
                "file": file,
                "total": counts.satisfied + counts.pending + counts.unknown,
                "complete": counts.satisfied,
                "unknown": counts.unknown,
                "conclusion": conclusion
            });
            if series_count > 1 {
                obj["series_count"] = json!(series_count);
            }
            obj
        });
        view.rows("recent_retirements", rows);
    }
    (total_active, change_series)
}

pub(super) struct PlanningCounts {
    pub(super) open_items: usize,
    pub(super) unconcluded_items: usize,
    pub(super) open_questions: usize,
    pub(super) active_lanes: usize,
    pub(super) recent_session_ts: Option<DateTime<Utc>>,
}

/// Replay compact planning signals from in-memory local journal events only:
/// open primary actionable items, unanswered questions, live lanes, latest
/// conclusion, and the most recent writing session. Never reads artifact
/// bodies or walks workbenches.
fn planning_signals(local: &Local, view: &mut View) -> PlanningCounts {
    struct SessionAcc<'a> {
        last_ts: Option<DateTime<Utc>>,
        last_idx: usize,
        artifacts: BTreeSet<&'a str>,
        workbenches: BTreeSet<String>,
    }

    struct PosedQuestion {
        ts: Option<DateTime<Utc>>,
        idx: usize,
        settle_by: &'static str,
    }

    struct OpenQuestionRow<'a> {
        file: &'a str,
        qid: String,
        ts: Option<DateTime<Utc>>,
        idx: usize,
        settle_by: &'static str,
    }

    struct OpenItemRow<'a> {
        file: &'a str,
        kind: String,
        ts: Option<DateTime<Utc>>,
        idx: usize,
        concluded_by: Option<&'a str>,
    }

    let consumed = journal::consumed_files(&local.events);
    let answered = journal::answered_questions_in(&local.events);
    let mut created_at: BTreeMap<&str, (Option<DateTime<Utc>>, usize)> = BTreeMap::new();
    let mut last_activity: BTreeMap<&str, (Option<DateTime<Utc>>, usize)> = BTreeMap::new();
    let mut archived: BTreeSet<&str> = BTreeSet::new();
    let mut pinned: BTreeSet<&str> = BTreeSet::new();
    let mut relocated: BTreeSet<&str> = BTreeSet::new();
    let mut parked: BTreeSet<&str> = BTreeSet::new();
    let mut notes: BTreeSet<&str> = BTreeSet::new();
    let mut transitions: Vec<&str> = Vec::new();
    let mut published_transitions: BTreeSet<String> = BTreeSet::new();
    let mut posed_questions: BTreeMap<(&str, String), PosedQuestion> = BTreeMap::new();
    let mut sessions: BTreeMap<(&str, &str), SessionAcc<'_>> = BTreeMap::new();

    for (idx, event) in local.events.iter().enumerate() {
        if !event.known() {
            continue;
        }
        let ts = event.timestamp();
        if let Some(file) = event.file.as_deref() {
            last_activity
                .entry(file)
                .and_modify(|(best_ts, best_idx)| {
                    *best_ts = (*best_ts).max(ts);
                    *best_idx = idx;
                })
                .or_insert((ts, idx));
            match event.event.as_str() {
                "note" => {
                    notes.insert(file);
                    created_at.entry(file).or_insert((ts, idx));
                }
                "transition" => {
                    transitions.push(file);
                    created_at.entry(file).or_insert((ts, idx));
                }
                "archived" => {
                    archived.insert(file);
                }
                "unarchived" => {
                    archived.remove(file);
                }
                "pinned" => {
                    pinned.insert(file);
                }
                "unpinned" => {
                    pinned.remove(file);
                }
                "relocated" => {
                    relocated.insert(file);
                }
                "parked" => {
                    parked.insert(file);
                }
                "unparked" => {
                    parked.remove(file);
                }
                "storage-completed" => {
                    if let Ok(raw) = serde_json::to_value(event) {
                        match raw.get("storage_operation").and_then(Value::as_str) {
                            Some("archive") => {
                                archived.insert(file);
                            }
                            Some("unarchive") => {
                                archived.remove(file);
                            }
                            _ => {}
                        }
                    }
                }
                "consumed" => {
                    if let Ok(raw) = serde_json::to_value(event) {
                        if raw.get("outcome").and_then(Value::as_str) == Some("superseded") {
                            if let Some(target) = raw
                                .get("note")
                                .and_then(Value::as_str)
                                .and_then(|n| n.strip_prefix("transitioned to "))
                            {
                                published_transitions.insert(target.to_owned());
                            }
                        }
                    }
                }
                "question" => {
                    if let Ok(raw) = serde_json::to_value(event) {
                        if let Some(qid) = raw.get("question_id").and_then(Value::as_str) {
                            let settle_by = match event.settle_by.as_deref() {
                                None | Some("person") => "person",
                                Some("anyone") => "anyone",
                                Some(by) if by.starts_with("delegate:") => "delegate",
                                _ => "unknown",
                            };
                            posed_questions.insert(
                                (file, qid.to_owned()),
                                PosedQuestion { ts, idx, settle_by },
                            );
                        }
                    }
                }
                _ => {}
            }
        }
        if let (Some(harness), Some(session)) = (event.harness(), event.session()) {
            let acc = sessions
                .entry((harness, session))
                .or_insert_with(|| SessionAcc {
                    last_ts: ts,
                    last_idx: idx,
                    artifacts: BTreeSet::new(),
                    workbenches: BTreeSet::new(),
                });
            acc.last_ts = acc.last_ts.max(ts);
            acc.last_idx = idx;
            if matches!(event.event.as_str(), "note" | "transition") {
                if let Some(file) = event.file.as_deref() {
                    acc.artifacts.insert(file);
                }
            } else if matches!(
                event.event.as_str(),
                "workbench-opened" | "workbench-adopted" | "workbench-linked"
            ) {
                if let Ok(raw) = serde_json::to_value(event) {
                    if let Some(wb) = raw.get("workbench").and_then(Value::as_str) {
                        acc.workbenches.insert(wb.to_owned());
                    }
                }
            }
        }
    }

    for file in transitions {
        if published_transitions.contains(file) {
            notes.insert(file);
        }
    }

    // Track the newest local conclusion per exact topic (so open plans sharing
    // a topic with a newer conclusion are flagged) and overall (for takeover).
    let mut latest_conclusion: BTreeMap<String, (Option<DateTime<Utc>>, usize, &str)> =
        BTreeMap::new();
    let mut newest_conclusion: Option<(Option<DateTime<Utc>>, usize, &str)> = None;
    for &file in &notes {
        if relocated.contains(file) {
            continue;
        }
        let Some(valid_file) = valid_artifact_file(file) else {
            continue;
        };
        let Some((_, topic, kind)) = journal::parse_artifact_name(valid_file) else {
            continue;
        };
        if kind != "conclusion" {
            continue;
        }
        let (ts, idx) = created_at
            .get(file)
            .copied()
            .or_else(|| last_activity.get(file).copied())
            .unwrap_or((None, 0));
        let candidate = (ts, idx, valid_file);
        latest_conclusion
            .entry(topic)
            .and_modify(|best| {
                if candidate > *best {
                    *best = candidate;
                }
            })
            .or_insert(candidate);
        if !archived.contains(file) && newest_conclusion.is_none_or(|best| candidate > best) {
            newest_conclusion = Some(candidate);
        }
    }
    if let Some((ts, _, file)) = newest_conclusion {
        let mut obj = json!({
            "file": file,
            "show": format!("arc journal show {file}"),
        });
        if let Some(ts) = ts {
            obj["timestamp"] = Value::String(ts.to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
        }
        view.facts.insert("latest_conclusion", obj);
    }

    // 1. Open actionable items (unconsumed handoffs first, unconcluded ahead of
    // concluded plans, newest first, cap 6).
    let mut open_items: Vec<OpenItemRow<'_>> = notes
        .into_iter()
        .filter(|file| {
            !consumed.contains(file)
                && !archived.contains(file)
                && !pinned.contains(file)
                && !relocated.contains(file)
                && !parked.contains(file)
        })
        .filter_map(|file| {
            let (_, topic, kind) = journal::parse_artifact_name(file)?;
            if !matches!(
                kind.as_str(),
                "discussion" | "plan" | "handoff" | "todo" | "inbox"
            ) {
                return None;
            }
            let (ts, idx) = last_activity.get(file).copied().unwrap_or((None, 0));
            let concluded_by = if kind == "plan" {
                let (plan_ts, plan_idx) = created_at.get(file).copied().unwrap_or((ts, idx));
                latest_conclusion
                    .get(&topic)
                    .filter(|(c_ts, c_idx, _)| (*c_ts, *c_idx) > (plan_ts, plan_idx))
                    .map(|(_, _, c_file)| *c_file)
            } else {
                None
            };
            Some(OpenItemRow {
                file,
                kind,
                ts,
                idx,
                concluded_by,
            })
        })
        .collect();
    open_items.sort_by(|a, b| {
        a.concluded_by
            .is_some()
            .cmp(&b.concluded_by.is_some())
            .then_with(|| (a.kind != "handoff").cmp(&(b.kind != "handoff")))
            .then_with(|| b.ts.cmp(&a.ts))
            .then_with(|| b.idx.cmp(&a.idx))
            .then_with(|| b.file.cmp(a.file))
    });
    let open_items_count = open_items.len();
    let unconcluded_items_count = open_items
        .iter()
        .filter(|row| row.concluded_by.is_none())
        .count();
    if open_items_count > 0 {
        view.rows_capped(
            "open_items",
            6,
            open_items.into_iter().map(|row| {
                valid_artifact_file(row.file).map_or(Value::Null, |f| {
                    let mut obj = json!({
                        "kind": row.kind,
                        "file": f,
                    });
                    if let Some(conclusion) = row.concluded_by {
                        obj["concluded_by"] = Value::String(conclusion.to_owned());
                    }
                    obj
                })
            }),
        );
    }

    // 2. Open unanswered questions on open artifacts (newest first, cap 6).
    let mut open_questions: Vec<OpenQuestionRow<'_>> = posed_questions
        .into_iter()
        .filter(|((file, qid), _)| {
            !consumed.contains(file)
                && !archived.contains(file)
                && !relocated.contains(file)
                && !answered.contains(&(*file, qid.as_str()))
        })
        .map(|((file, qid), posed)| OpenQuestionRow {
            file,
            qid,
            ts: posed.ts,
            idx: posed.idx,
            settle_by: posed.settle_by,
        })
        .collect();
    open_questions.sort_by(|a, b| {
        b.ts.cmp(&a.ts)
            .then_with(|| b.idx.cmp(&a.idx))
            .then_with(|| a.file.cmp(b.file))
            .then_with(|| a.qid.cmp(&b.qid))
    });
    let open_questions_count = open_questions.len();
    if open_questions_count > 0 {
        view.rows_capped(
            "open_questions",
            6,
            open_questions.into_iter().map(|row| {
                match (valid_artifact_file(row.file), valid_question_id(&row.qid)) {
                    (Some(f), true) => json!({
                        "id": row.qid,
                        "file": f,
                        "settle_by": row.settle_by,
                    }),
                    _ => Value::Null,
                }
            }),
        );
    }

    // 3. Active live lanes (validated bare slugs, newest activity first, cap 6).
    let mut lanes = journal::live_lanes_in(&local.events, local.now);
    lanes.sort_by(|a, b| {
        b.last_activity
            .cmp(&a.last_activity)
            .then_with(|| a.topic.cmp(&b.topic))
    });
    let active_lanes_count = lanes.len();
    if active_lanes_count > 0 {
        view.rows_capped(
            "active_lanes",
            6,
            lanes.into_iter().map(|lane| {
                if valid_slug(&lane.topic) {
                    Value::String(lane.topic)
                } else {
                    Value::Null
                }
            }),
        );
    }

    // 4. Most recent writing session from journal events (strictly typed, validated IDs).
    let mut recent_session_ts = None;
    if let Some(((harness, session), acc)) = sessions.into_iter().max_by(|a, b| {
        a.1.last_ts
            .cmp(&b.1.last_ts)
            .then_with(|| a.1.last_idx.cmp(&b.1.last_idx))
            .then_with(|| a.0.cmp(&b.0))
    }) {
        if valid_slug(harness) && valid_session_id(session) {
            if let Some(ts) = acc.last_ts {
                recent_session_ts = Some(ts);
                let ts_str = ts.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
                view.facts.insert(
                    "recent_session",
                    json!({
                        "harness": harness,
                        "session": session,
                        "last_journal_write": ts_str,
                        "last_activity": ts_str,
                        "artifacts": acc.artifacts.len(),
                        "workbenches": acc.workbenches.len(),
                    }),
                );
            }
        }
    }

    PlanningCounts {
        open_items: open_items_count,
        unconcluded_items: unconcluded_items_count,
        open_questions: open_questions_count,
        active_lanes: active_lanes_count,
        recent_session_ts,
    }
}

pub(super) fn active_memory_count(events: &[JournalEvent]) -> usize {
    let consumed = journal::consumed_files(events);
    let mut notes: BTreeSet<&str> = BTreeSet::new();
    let mut transitions: Vec<&str> = Vec::new();
    let mut published_transitions: BTreeSet<String> = BTreeSet::new();
    let mut archived: BTreeSet<&str> = BTreeSet::new();
    let mut relocated: BTreeSet<&str> = BTreeSet::new();
    for event in events {
        if !event.known() {
            continue;
        }
        let Some(file) = event.file.as_deref() else {
            continue;
        };
        match event.event.as_str() {
            "note" => {
                notes.insert(file);
            }
            "transition" => {
                transitions.push(file);
            }
            "archived" => {
                archived.insert(file);
            }
            "unarchived" => {
                archived.remove(file);
            }
            "relocated" => {
                relocated.insert(file);
            }
            "storage-completed" => {
                if let Ok(raw) = serde_json::to_value(event) {
                    match raw.get("storage_operation").and_then(Value::as_str) {
                        Some("archive") => {
                            archived.insert(file);
                        }
                        Some("unarchive") => {
                            archived.remove(file);
                        }
                        _ => {}
                    }
                }
            }
            "consumed" => {
                if let Ok(raw) = serde_json::to_value(event) {
                    if raw.get("outcome").and_then(Value::as_str) == Some("superseded") {
                        if let Some(target) = raw
                            .get("note")
                            .and_then(Value::as_str)
                            .and_then(|n| n.strip_prefix("transitioned to "))
                        {
                            published_transitions.insert(target.to_owned());
                        }
                    }
                }
            }
            _ => {}
        }
    }
    for file in transitions {
        if published_transitions.contains(file) {
            notes.insert(file);
        }
    }
    notes
        .into_iter()
        .filter(|file| {
            !consumed.contains(file)
                && !archived.contains(file)
                && !relocated.contains(file)
                && journal::parse_artifact_name(file).is_some_and(|(_, _, kind)| kind == "memory")
        })
        .count()
}

fn active_fork_count(local: Option<&Local>, refs: Option<&RefSnapshot>) -> usize {
    let mut active_slugs: BTreeSet<String> = BTreeSet::new();
    let mut all_marker_slugs: BTreeSet<String> = BTreeSet::new();
    if let Some(local) = local {
        let consumed = journal::consumed_files(&local.events);
        let mut archived: BTreeSet<&str> = BTreeSet::new();
        let mut relocated: BTreeSet<&str> = BTreeSet::new();
        let mut notes: BTreeSet<&str> = BTreeSet::new();
        for event in &local.events {
            if !event.known() {
                continue;
            }
            let Some(file) = event.file.as_deref() else {
                continue;
            };
            match event.event.as_str() {
                "note" => {
                    notes.insert(file);
                }
                "archived" => {
                    archived.insert(file);
                }
                "unarchived" => {
                    archived.remove(file);
                }
                "relocated" => {
                    relocated.insert(file);
                }
                "storage-completed" => {
                    if let Ok(raw) = serde_json::to_value(event) {
                        match raw.get("storage_operation").and_then(Value::as_str) {
                            Some("archive") => {
                                archived.insert(file);
                            }
                            Some("unarchive") => {
                                archived.remove(file);
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        for file in notes {
            if let Some((_, topic, kind)) = journal::parse_artifact_name(file) {
                if kind == "plan" {
                    if let Some(slug) = topic.strip_prefix("fork-") {
                        all_marker_slugs.insert(slug.to_owned());
                        if !consumed.contains(file)
                            && !archived.contains(file)
                            && !relocated.contains(file)
                        {
                            active_slugs.insert(slug.to_owned());
                        }
                    }
                }
            }
        }
    }
    if let Some(refs) = refs {
        for branch in refs.branches.keys() {
            if let Some(slug) = crate::commands::fork::fork_slug_of_branch(branch) {
                if !all_marker_slugs.contains(&slug) || active_slugs.contains(&slug) {
                    active_slugs.insert(slug);
                }
            }
        }
    }
    active_slugs.len()
}

/// Replay open workbenches from recorded local journal events only, never
/// walking workbench directories or exposing free-form purpose prose.
/// Returns `(total_open, paired_rows)` where each pair is `(name_val, detail_opt)`
/// so `workbenches` and `workbench_details` stay strictly 1:1 when capped.
fn open_workbench_rows(local: &Local) -> (usize, Vec<(Value, Option<Value>)>) {
    struct Entry {
        name: String,
        open: bool,
        opened_idx: usize,
        last_act: Option<DateTime<Utc>>,
        last_idx: usize,
        links: BTreeSet<String>,
    }
    let collect_links = |raw: &Value, links: &mut BTreeSet<String>| {
        for (prefix, field) in [("c:", "changes"), ("a:", "artifacts")] {
            if let Some(arr) = raw.get(field).and_then(Value::as_array) {
                for item in arr.iter().filter_map(Value::as_str) {
                    links.insert(format!("{prefix}{item}"));
                }
            }
        }
    };
    let mut entries: Vec<Entry> = Vec::new();
    let mut at: BTreeMap<String, usize> = BTreeMap::new();
    for (idx, event) in local.events.iter().enumerate() {
        if !matches!(
            event.event.as_str(),
            "workbench-opened"
                | "workbench-adopted"
                | "workbench-linked"
                | "workbench-closed"
                | "workbench-archived"
                | "workbench-unarchived"
        ) || !event.known()
        {
            continue;
        }
        let Ok(raw) = serde_json::to_value(event) else {
            continue;
        };
        let Some(name) = raw.get("workbench").and_then(Value::as_str) else {
            continue;
        };
        if matches!(
            event.event.as_str(),
            "workbench-opened" | "workbench-adopted"
        ) {
            if at.contains_key(name) {
                continue;
            }
            let mut links = BTreeSet::new();
            collect_links(&raw, &mut links);
            at.insert(name.to_owned(), entries.len());
            entries.push(Entry {
                name: name.to_owned(),
                open: true,
                opened_idx: idx,
                last_act: event.timestamp(),
                last_idx: idx,
                links,
            });
            continue;
        }
        let Some(&pos) = at.get(name) else {
            continue;
        };
        let entry = &mut entries[pos];
        if event.event == "workbench-closed" && entry.open {
            entry.open = false;
        }
        if event.event == "workbench-linked" {
            collect_links(&raw, &mut entry.links);
        }
        entry.last_act = entry.last_act.max(event.timestamp());
        entry.last_idx = idx;
    }
    let mut open: Vec<Entry> = entries.into_iter().filter(|e| e.open).collect();
    let total_open = open.len();
    open.sort_by(|a, b| {
        b.last_act
            .cmp(&a.last_act)
            .then_with(|| b.last_idx.cmp(&a.last_idx))
            .then_with(|| b.opened_idx.cmp(&a.opened_idx))
            .then_with(|| a.name.cmp(&b.name))
    });
    let pairs = open
        .into_iter()
        .map(|entry| {
            if valid_slug(&entry.name) {
                let mut detail = json!({
                    "name": entry.name,
                    "links": entry.links.len(),
                    "show": format!("arc journal workbench show {}", entry.name),
                });
                if let Some(ts) = entry.last_act {
                    detail["last_activity"] =
                        Value::String(ts.to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
                }
                (Value::String(entry.name), Some(detail))
            } else {
                (Value::Null, None)
            }
        })
        .collect();
    (total_open, pairs)
}

fn emit_workbenches(pairs: Vec<(Value, Option<Value>)>, view: &mut View) {
    let mut shown_names = Vec::new();
    let mut shown_details = Vec::new();
    for (name_val, detail_opt) in pairs {
        if name_val.is_null() || shown_names.len() == 12 {
            *view.omitted.entry("workbenches").or_default() += 1;
            view.incomplete = true;
        } else {
            shown_names.push(name_val);
            if let Some(detail) = detail_opt {
                shown_details.push(detail);
            }
        }
    }
    view.facts.insert("workbenches", Value::Array(shown_names));
    if !shown_details.is_empty() {
        view.facts
            .insert("workbench_details", Value::Array(shown_details));
    }
}

pub(super) fn exits(
    ctx: &Ctx,
    direct_dir: Option<PathBuf>,
    refs: Option<&RefSnapshot>,
    checkout_branch: Option<&str>,
    view: &mut View,
    states: &States,
) -> ExitsInfo {
    let dir = match direct_dir {
        Some(dir) => Ok(Some(dir)),
        None => journal::resolve_dir(&ctx.cwd).map(Some),
    };
    let local = match dir.and_then(|dir| dir.map_or(Ok(None), Local::read)) {
        Ok(Some(local)) => {
            view.journal = "local";
            Some(local)
        }
        Ok(None) => {
            view.journal = "missing";
            None
        }
        Err(_) => {
            view.journal = "inaccessible";
            view.gap("journal-inaccessible");
            None
        }
    };
    let mut info = ExitsInfo::default();
    let (
        active_series,
        open_workbenches,
        open_items,
        open_questions,
        active_lanes,
        project_memories,
        recent_session_ts,
    ) = match (&local, view.journal) {
        (Some(local), _) => {
            let (series_count, change_series) = series_rows(local, states, view);
            info.change_series = change_series;
            let (workbench_count, workbench_pairs) = open_workbench_rows(local);
            if workbench_count > 0 {
                emit_workbenches(workbench_pairs, view);
            }
            let planning = planning_signals(local, view);
            let memories = active_memory_count(&local.events);
            info.has_planning_context = series_count > 0
                || workbench_count > 0
                || planning.unconcluded_items > 0
                || planning.open_questions > 0
                || planning.active_lanes > 0;
            (
                Some(series_count),
                Some(workbench_count),
                Some(planning.open_items),
                Some(planning.open_questions),
                Some(planning.active_lanes),
                Some(memories),
                planning.recent_session_ts,
            )
        }
        (None, "missing") => (Some(0), Some(0), Some(0), Some(0), Some(0), Some(0), None),
        (None, _) => (None, None, None, None, None, None, None),
    };
    let global_memories = config::global_journal_dir()
        .and_then(Local::read)
        .ok()
        .map(|opt| opt.map_or(0, |g| active_memory_count(&g.events)));
    let now = Utc::now();
    let open = states.values().filter(|state| !state.is_closed());
    let review_debt = states.values().filter(|s| s.debt_outstanding()).count();
    let review_debt_high = states
        .values()
        .filter(|s| {
            s.debt_outstanding()
                && s.debt.as_ref().is_some_and(|d| {
                    matches!(
                        d.importance.rank,
                        DebtImportance::Critical | DebtImportance::High
                    )
                })
        })
        .count();
    let deferred_findings: usize = states
        .values()
        .map(|s| {
            s.findings
                .values()
                .chain(s.audit_findings.values())
                .filter(|f| f.current_deferral().is_some())
                .count()
        })
        .sum();
    // Read configured intake count only; never execute operator intake commands.
    let intake_count = config::load().map(|cfg| cfg.intake.len()).unwrap_or(0);
    let forks_count = active_fork_count(local.as_ref(), refs);
    let day_ago = now - chrono::Duration::hours(24);
    let week_ago = now - chrono::Duration::days(7);
    let landing_cutoff = recent_session_ts
        .map(|ts| ts.max(week_ago).min(day_ago))
        .unwrap_or(day_ago);
    let mut landed: Vec<_> = states
        .values()
        .filter_map(|s| {
            let c = s.closure.as_ref()?;
            (c.outcome == Closure::Integrated
                && c.created_at >= landing_cutoff
                && ids::validate_id_component(&s.change_id).is_ok())
            .then_some((c.created_at, s.change_id.as_str()))
        })
        .collect();
    landed.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
    let recent_landings_count = landed.len();
    if recent_landings_count > 0 {
        view.rows_capped(
            "recent_landings",
            6,
            landed
                .into_iter()
                .map(|(_, id)| Value::String(id.to_owned())),
        );
    }
    if let Some(refs) = refs {
        if let Some(repo) =
            refs.repo_upstream_state(view.default_branch.as_deref(), checkout_branch)
        {
            view.facts.insert("repo", repo);
        }
    }
    view.facts.insert(
        "exits",
        json!({
            "open_changes": open.clone().count(),
            "active_claims": open
                .filter_map(|s| s.claim.as_ref())
                .filter(|c| crate::state::claim_timing_at(c, now).active)
                .count(),
            "active_series": active_series,
            "open_workbenches": open_workbenches,
            "open_items": open_items,
            "open_questions": open_questions,
            "active_lanes": active_lanes,
            "project_memories": project_memories,
            "global_memories": global_memories,
            "review_debt": review_debt,
            "review_debt_high": review_debt_high,
            "deferred_findings": deferred_findings,
            "intake": intake_count,
            "forks": forks_count,
            "recent_landings": recent_landings_count,
            "progress": "progress",
            "coordinate": "coordinate",
            "workbenches": "journal workbench list",
            "lanes": "journal lane list",
            "questions": "journal questions",
            "artifacts": "journal open",
            "memories": "journal list --kind memory --active",
            "operator_memories": "journal --global list --kind memory --active",
            "debt": "list --debt",
            "deferrals": "catchup",
            "intakes": "catchup",
            "fork_list": "fork list",
        }),
    );
    info
}

#[cfg(test)]
pub(super) fn test_series_rows(
    events: Vec<JournalEvent>,
    states: &States,
    view: &mut View,
    now: DateTime<Utc>,
) -> (usize, BTreeMap<String, String>) {
    let local = Local::from_events(events, now);
    series_rows(&local, states, view)
}

#[cfg(test)]
pub(super) fn test_planning_signals(
    events: Vec<JournalEvent>,
    view: &mut View,
    now: DateTime<Utc>,
) -> PlanningCounts {
    let local = Local::from_events(events, now);
    planning_signals(&local, view)
}

#[cfg(test)]
pub(super) fn test_emit_workbenches(
    events: Vec<JournalEvent>,
    view: &mut View,
    now: DateTime<Utc>,
) -> usize {
    let local = Local::from_events(events, now);
    let (count, pairs) = open_workbench_rows(&local);
    if count > 0 {
        emit_workbenches(pairs, view);
    }
    count
}

struct Local {
    dir: PathBuf,
    events: Vec<JournalEvent>,
    now: DateTime<Utc>,
}

impl Local {
    fn read(dir: PathBuf) -> Result<Option<Self>> {
        Ok(journal::local_events(&dir)?.map(|events| Self {
            dir,
            events,
            now: Utc::now(),
        }))
    }

    #[cfg(test)]
    pub(super) fn from_events(events: Vec<JournalEvent>, now: DateTime<Utc>) -> Self {
        Self {
            dir: PathBuf::from("/nonexistent-startup-test-journal"),
            events,
            now,
        }
    }

    fn file<'a>(&self, reference: &'a str) -> Option<&'a str> {
        let file = match journal::split_qualified(reference) {
            Some((dir, file)) if Path::new(dir) == self.dir => file,
            Some(_) => return None,
            None => reference,
        };
        series::bare_artifact_kind(file).map(|_| file)
    }

    fn body(&self, file: &str) -> Result<Option<(&'static str, String)>> {
        journal::ensure_storage_settled(&self.dir, &self.events, file)?;
        let Some(handle) = journal::open_artifact_body_nofollow(&self.dir, file)? else {
            return Ok(None);
        };
        let storage = if self.dir.join(file).try_exists()? {
            "hot"
        } else {
            "archived"
        };
        Ok(Some((storage, journal::body_digest_file(handle)?)))
    }
}

fn show_handoff(view: &mut View, handoff: journal::handoffs::Advisory) {
    let mut row = json!(handoff);
    if valid_artifact_file(&handoff.file).is_none() {
        view.gap("source-name-omitted");
        row["file"] = Value::Null;
    }
    view.facts.insert("advisory_handoff", row);
}

pub(super) fn inspect(ctx: &Ctx, anchor: Anchor<'_>, view: &mut View) {
    view.selection = "invalid-subject";
    view.safe_read = "journal";
    let item = match anchor {
        Anchor::Artifact(file) if series::bare_artifact_kind(file).is_none() => return,
        Anchor::Artifact(_) => None,
        Anchor::Item(spec) => {
            let Some((name, id)) = spec
                .split_once(':')
                .filter(|(name, id)| !name.is_empty() && series::valid_item_id(id))
            else {
                return;
            };
            Some((name, id))
        }
    };
    // No registry search for relocated projects, even for an explicit read.
    let store = Store::discover_existing_for_reading(&ctx.cwd);
    let outside = store
        .as_ref()
        .is_err_and(super::super::not_inside_git_repository);
    let dir = if outside {
        super::direct_journal(&ctx.cwd)
    } else {
        journal::resolve_dir(&ctx.cwd).map(Some)
    };
    let local = match dir.and_then(|dir| dir.map_or(Ok(None), Local::read)) {
        Ok(Some(local)) => local,
        Ok(None) => {
            view.selection = "journal-missing";
            view.journal = "missing";
            view.gap("no-journal-log");
            return;
        }
        Err(_) => {
            view.selection = "journal-inaccessible";
            view.journal = "inaccessible";
            view.gap("journal-inaccessible");
            return;
        }
    };
    view.journal = "local";
    let selected = if let Some((name, id)) = item {
        let Ok(plan) = series::named_in(&local.events, &local.dir, name) else {
            return;
        };
        if plan.item(id).is_none() {
            return;
        }
        Some((plan, id))
    } else {
        None
    };
    view.selection = if selected.is_some() {
        "item"
    } else {
        "artifact"
    };
    view.safe_read = view.selection;
    view.read_target = match (anchor, item) {
        (Anchor::Artifact(file), _) => valid_artifact_file(file).map(str::to_owned),
        (Anchor::Item(_), Some((name, _))) => {
            (valid_slug(name) || valid_series_file(name).is_some()).then(|| name.to_owned())
        }
        _ => None,
    };
    view.incomplete = false;
    let store = match store {
        Ok(store) => store,
        Err(_) if outside => None,
        Err(_) => {
            view.gap("ledger-inaccessible");
            None
        }
    };
    let subject = match (anchor, &selected) {
        (Anchor::Artifact(file), _) => (file, None),
        (_, Some((plan, id))) => (plan.file.as_str(), Some(*id)),
        _ => return,
    };
    view.evidence.subject(&(
        view.selection,
        local.dir.as_os_str().as_encoded_bytes(),
        subject,
    ));
    let mut states = States::new();
    if let (Some(store), Some((plan, id))) = (&store, &selected) {
        // Explicit item lookup has no reverse change search. A damaged
        // unrelated change cannot remove the selected item's local facts.
        let item = plan.item(id).expect("validated item");
        let mut ids = BTreeSet::new();
        let mut collect = |item: Option<&series::Item>| {
            if let Some(id) = item.and_then(local_change) {
                ids.insert(id.to_owned());
            }
        };
        collect(Some(item));
        visit_requirements(&local, plan, item, |_, edge| collect(edge));
        if !ids.is_empty() {
            match store.read() {
                Ok(read) => {
                    for id in ids {
                        match read.state(&id) {
                            Ok(state) if state.change_id == id => {
                                states.insert(id, state);
                            }
                            _ => view.gap("linked-change-unavailable"),
                        }
                    }
                }
                Err(_) => view.gap("ledger-inaccessible"),
            }
        }
    } else if let Some(store) = &store {
        match store.read_orientation_states_readonly() {
            Ok((read, warnings)) => {
                states = read;
                if !warnings.is_empty() {
                    view.gap("unreadable-changes");
                    view.omitted.insert("changes", warnings.len());
                }
            }
            Err(_) => view.gap("ledger-inaccessible"),
        }
    }
    let mut links = Links::default();
    if let Anchor::Artifact(file) = anchor {
        links.source(&local, file, None, json!({"at":"artifact","index":0}), view);
        if let Some(store) = store.as_ref().filter(|_| {
            links
                .files
                .get(file)
                .is_some_and(|body| body.digest.is_some())
        }) {
            let handoffs = journal::handoffs::Index::new(&local.events, &store.repository_id);
            if let Some(id) = handoffs.subject(file) {
                if let Some(state) = states.get(id) {
                    let head = super::change_head(&ctx.cwd, state);
                    if let Some(link) = handoffs.advisory(file, head.as_deref()) {
                        links.changes.insert(id.to_owned());
                        show_handoff(view, link);
                    }
                } else {
                    view.gap("linked-change-unavailable");
                }
            }
        }
        let mut evidence = std::mem::take(&mut view.evidence);
        view.rows(
            "questions",
            journal::question_facts_in(&local.events, file).map(|facts| {
                evidence.question(&facts);
                json!(facts)
            }),
        );
        view.evidence = evidence;
        for state in states
            .values()
            .filter(|state| ids::validate_id_component(&state.change_id).is_ok())
        {
            if crate::operator_corrections::names_discussion(state, file)
                || origins(state).iter().any(|source| {
                    source
                        .local(&local)
                        .is_some_and(|f| links.files.contains_key(f))
                })
            {
                links.changes.insert(state.change_id.clone());
            }
        }
    }
    links.items(
        &local,
        &states,
        selected.as_ref().map(|(s, id)| (s, *id)),
        None,
        view,
    );
    let mut linked = Vec::new();
    for id in &links.changes {
        if let Some(state) = states.get(id) {
            linked.push(state);
        } else {
            view.gap("linked-change-unavailable");
        }
    }
    linked.sort_by(|a, b| {
        a.is_closed()
            .cmp(&b.is_closed())
            .then_with(|| super::latest_activity(b).cmp(&super::latest_activity(a)))
            .then_with(|| a.change_id.cmp(&b.change_id))
    });
    for state in &linked {
        view.evidence.claim(state);
        links.provenance(&local, state, view);
    }
    if !linked.is_empty() {
        let open = linked.iter().filter(|state| !state.is_closed()).count();
        let total = linked.len();
        view.facts.insert(
            "linked_changes_summary",
            json!({
                "open": open,
                "closed": total - open,
                "total": total,
            }),
        );
    }
    view.rows(
        "linked_changes",
        linked.into_iter().map(|state| {
            let claim = state
                .claim
                .as_ref()
                .map(|claim| crate::state::claim_timing_at(claim, local.now));
            json!({
                "change_id": state.change_id,
                "closed": state.is_closed(),
                "assigned": state.assigned_to.is_some(),
                "active_claim": claim.as_ref().is_some_and(|c| c.active),
                "stale": claim.map(|c| c.stale),
            })
        }),
    );
    links.finish(Some(&local), store.as_ref(), &states, view);
}

pub(super) fn collect_child_changes(
    refs: &RefSnapshot,
    states: &States,
    parent: &ChangeState,
    now: DateTime<Utc>,
) -> Vec<Value> {
    let mut children: Vec<&ChangeState> = states
        .values()
        .filter(|s| {
            !s.is_closed()
                && s.change_id != parent.change_id
                && s.target_branch == parent.branch
                && ids::validate_id_component(&s.change_id).is_ok()
        })
        .collect();
    children.sort_by(|a, b| {
        super::latest_activity(b)
            .cmp(&super::latest_activity(a))
            .then_with(|| a.change_id.cmp(&b.change_id))
    });
    children
        .into_iter()
        .map(|child| {
            let age_days = (now - child.opened_at).num_days().max(0);
            let drift = refs.drift_behind(child);
            let stale = choice_is_stale(child, age_days, drift, now);
            json!({
                "change_id": child.change_id,
                "stage": super::choice_stage(child),
                "has_patchset": child.latest_patchset().is_some(),
                "age_days": age_days,
                "drift": drift,
                "stale": stale,
            })
        })
        .collect()
}

pub(super) fn collect_unconsumed_handoffs(
    events: &[JournalEvent],
    repository_id: &str,
    change_id: &str,
    caller_harness: Option<&str>,
    caller_session: Option<&str>,
) -> Vec<Value> {
    fn valid_caller(s: Option<&str>) -> Option<&str> {
        s.map(str::trim)
            .filter(|v| !v.is_empty() && !crate::coordinate::is_placeholder(v))
    }
    let caller_pair = valid_caller(caller_harness).zip(valid_caller(caller_session));
    let handoffs = journal::handoffs::Index::new(events, repository_id);
    let consumed = journal::consumed_files(events);
    let mut archived: BTreeSet<&str> = BTreeSet::new();
    let mut relocated: BTreeSet<&str> = BTreeSet::new();
    for event in events {
        if !event.known() {
            continue;
        }
        let Some(file) = event.file.as_deref() else {
            continue;
        };
        match event.event.as_str() {
            "archived" => {
                archived.insert(file);
            }
            "unarchived" => {
                archived.remove(file);
            }
            "relocated" => {
                relocated.insert(file);
            }
            "storage-completed" => {
                if let Ok(raw) = serde_json::to_value(event) {
                    match raw.get("storage_operation").and_then(Value::as_str) {
                        Some("archive") => {
                            archived.insert(file);
                        }
                        Some("unarchive") => {
                            archived.remove(file);
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    struct HandoffMatch {
        ts: Option<DateTime<Utc>>,
        idx: usize,
        by_change: bool,
        by_session: bool,
    }
    let mut matched: BTreeMap<&str, HandoffMatch> = BTreeMap::new();
    for (idx, event) in events.iter().enumerate() {
        if !event.known() || event.event != "note" {
            continue;
        }
        let Some(file) = event.file.as_deref().and_then(valid_artifact_file) else {
            continue;
        };
        if consumed.contains(file)
            || archived.contains(file)
            || relocated.contains(file)
            || series::bare_artifact_kind(file).as_deref() != Some("handoff")
        {
            continue;
        }
        let by_change = handoffs.subject(file) == Some(change_id);
        let by_session = caller_pair
            .is_some_and(|(h, s)| event.harness() == Some(h) && event.session() == Some(s));
        if !by_change && !by_session {
            continue;
        }
        let ts = event.timestamp();
        matched
            .entry(file)
            .and_modify(|acc| {
                acc.ts = acc.ts.max(ts);
                acc.idx = acc.idx.max(idx);
                acc.by_change |= by_change;
                acc.by_session |= by_session;
            })
            .or_insert(HandoffMatch {
                ts,
                idx,
                by_change,
                by_session,
            });
    }
    let mut rows: Vec<_> = matched.into_iter().collect();
    rows.sort_by(|a, b| {
        b.1.ts
            .cmp(&a.1.ts)
            .then_with(|| b.1.idx.cmp(&a.1.idx))
            .then_with(|| b.0.cmp(a.0))
    });
    rows.into_iter()
        .map(|(file, acc)| {
            let match_kind = match (acc.by_change, acc.by_session) {
                (true, true) => "change+session",
                (true, false) => "change",
                (false, true) => "session",
                (false, false) => "none",
            };
            let mut obj = json!({
                "file": file,
                "match": match_kind,
                "show": format!("arc journal show {file}"),
            });
            if let Some(ts) = acc.ts {
                obj["timestamp"] =
                    Value::String(ts.to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
            }
            obj
        })
        .collect()
}

pub(super) fn change(
    ctx: &Ctx,
    store: &Store,
    states: &States,
    state: &ChangeState,
    checkout_branch: Option<&str>,
    is_primary: bool,
    view: &mut View,
) {
    let mut links = Links::default();
    links.changes.insert(state.change_id.clone());
    let has_children = states.values().any(|s| {
        !s.is_closed()
            && s.change_id != state.change_id
            && s.target_branch == state.branch
            && ids::validate_id_component(&s.change_id).is_ok()
    });
    let needed: Vec<&str> = if has_children {
        vec![state.branch.as_str()]
    } else {
        Vec::new()
    };
    let refs = RefSnapshot::read(&ctx.cwd, &needed);
    let default_branch = refs.default_branch(states, checkout_branch, is_primary);
    if let Some(repo) = refs.repo_upstream_state(default_branch.as_deref(), checkout_branch) {
        view.facts.insert("repo", repo);
    }
    if has_children {
        let child_rows = collect_child_changes(&refs, states, state, Utc::now());
        if !child_rows.is_empty() {
            view.rows_capped("child_changes", 12, child_rows.into_iter());
        }
    }
    let local = match journal::resolve_dir(&ctx.cwd).and_then(Local::read) {
        Ok(Some(local)) => {
            let handoffs = journal::handoffs::Index::new(&local.events, &store.repository_id);
            let head = view.facts.get("head").and_then(Value::as_str);
            if let Some(link) = handoffs.latest(&local.dir, &state.change_id, head) {
                show_handoff(view, link);
            }
            let unconsumed = collect_unconsumed_handoffs(
                &local.events,
                &store.repository_id,
                &state.change_id,
                ctx.harness.as_deref(),
                ctx.session.as_deref(),
            );
            if !unconsumed.is_empty() {
                view.rows_capped("unconsumed_handoffs", 6, unconsumed.into_iter());
            }
            links.provenance(&local, state, view);
            links.items(&local, states, None, Some(&state.change_id), view);
            Some(local)
        }
        Ok(None) => {
            view.gap("no-journal-log");
            None
        }
        Err(_) => {
            view.gap("journal-inaccessible");
            None
        }
    };
    if local.is_none() {
        // A damaged journal cannot erase pointers held by the ledger.
        view.rows(
            "sources",
            origins(state).into_iter().map(|origin| {
                let mut row = origin.pointer;
                row["kind"] = json!(super::source_kind(origin.file));
                row["storage"] = json!("unchecked");
                row["digest"] = json!(digest_status(origin.digest, None));
                row
            }),
        );
    }
    links.finish(local.as_ref(), Some(store), states, view);
}

struct Origin<'a> {
    file: &'a str,
    dir: Option<&'a str>,
    digest: Option<&'a str>,
    pointer: Value,
}

impl<'a> Origin<'a> {
    fn local(&self, local: &Local) -> Option<&'a str> {
        if self.dir.is_some_and(|dir| Path::new(dir) != local.dir) {
            return None;
        }
        local.file(self.file)
    }
}

fn origins(state: &ChangeState) -> Vec<Origin<'_>> {
    let mut refs = Vec::new();
    if let Some(file) = &state.journal_ref {
        refs.push(Origin {
            file,
            dir: None,
            digest: state.journal_ref_digest.as_deref(),
            pointer: json!({"at":"opening","index":0}),
        });
    }
    for (index, brief) in state.briefs.iter().enumerate().rev() {
        let (file, dir, digest) = if let Some(plan) = &brief.plan_source {
            (
                &plan.filename,
                Some(plan.journal_dir.as_str()),
                Some(plan.sha256.as_str()),
            )
        } else if let Some(file) = &brief.plan_ref {
            (file, None, None)
        } else {
            continue;
        };
        refs.push(Origin {
            file,
            dir,
            digest,
            pointer: json!({"at":"brief","index":index,"history":index+1 != state.briefs.len()}),
        });
    }
    for (version, p) in state.patchsets.iter().enumerate().rev() {
        for (index, r) in p.journal_refs.iter().enumerate() {
            refs.push(Origin {
                file: &r.file,
                dir: None,
                digest: Some(&r.digest),
                pointer: json!({
                    "at": "snapshot", "index": index, "version": version + 1,
                    "via": r.via, "history": version + 1 != state.patchsets.len()
                }),
            });
        }
    }
    refs
}

/// Follow both directions only while publication defines a unique chain.
/// Disagreement anywhere in the component leaves the original pointer intact.
fn lineage(
    local: &Local,
    file: &str,
    view: &mut View,
) -> (std::collections::VecDeque<String>, bool) {
    let mut chain = std::collections::VecDeque::from([file.to_owned()]);
    let mut pending = false;
    for backwards in [true, false] {
        loop {
            let at = if backwards {
                chain.front()
            } else {
                chain.back()
            }
            .expect("source");
            let mut predecessors = BTreeSet::new();
            let mut successors = BTreeSet::new();
            for (from, to, published) in
                journal::transition_neighbors(&local.dir, &local.events, at)
            {
                if !published {
                    view.gap("pending-transition");
                    pending = true;
                } else if to == at {
                    predecessors.insert(from.to_owned());
                } else {
                    successors.insert(to.to_owned());
                }
            }
            if predecessors.len() > 1 || successors.len() > 1 {
                view.gap("lineage-conflict");
                return ([file.to_owned()].into(), pending);
            }
            let Some(next) = (if backwards { predecessors } else { successors }).pop_first() else {
                break;
            };
            if chain.contains(&next) {
                view.gap("lineage-conflict");
                return ([file.to_owned()].into(), pending);
            }
            if backwards {
                chain.push_front(next);
            } else {
                chain.push_back(next);
            }
        }
    }
    (chain, pending)
}

struct Body {
    storage: &'static str,
    digest: Option<String>,
    consumed: bool,
    active: bool,
}

impl Body {
    fn read(local: &Local, name: &str, view: &mut View) -> Self {
        let (storage, digest) = match local.body(name) {
            Ok(Some((at, digest))) => (at, Some(digest)),
            Ok(None) => {
                view.gap("source-missing");
                ("missing", None)
            }
            Err(_) => {
                view.gap("source-inaccessible");
                ("inaccessible", None)
            }
        };
        let claim = journal::active_artifact_claim(&local.events, name, local.now);
        view.evidence.add(Fact::Sources, &(name, &digest));
        if let Some(c) = &claim {
            view.evidence
                .add(Fact::Claim, &(name, &c.owner, &c.at, c.expires_at));
        }
        Self {
            storage,
            digest,
            consumed: journal::is_consumed(&local.events, name),
            active: claim.is_some(),
        }
    }
}

#[derive(Default)]
struct Links {
    changes: BTreeSet<String>,
    files: BTreeMap<String, Body>,
    sources: Vec<Value>,
}

impl Links {
    fn provenance(&mut self, local: &Local, state: &ChangeState, view: &mut View) {
        for source in origins(state) {
            let file = source.local(local);
            let mut pointer = source.pointer;
            if view.change_id.is_none() {
                pointer["change_id"] = json!(state.change_id);
            }
            if let Some(file) = file {
                self.source(local, file, source.digest, pointer, view);
            } else {
                view.gap("nonlocal-source-unchecked");
                pointer["storage"] = json!("unchecked");
                self.sources.push(pointer);
            }
        }
    }

    fn source(
        &mut self,
        local: &Local,
        file: &str,
        expected: Option<&str>,
        mut row: Value,
        view: &mut View,
    ) {
        let valid_file = valid_artifact_file(file);
        if valid_file.is_none() {
            view.gap("source-name-omitted");
        }
        row["file"] = json!(valid_file);
        let (chain, pending) = lineage(local, file, view);
        let before = chain
            .iter()
            .position(|f| f == file)
            .expect("source in lineage");
        row["predecessors"] = json!(before);
        row["successors"] = json!(chain.len() - before - 1);
        row["pending_transition"] = json!(pending);
        row["kind"] = json!(super::source_kind(file));
        let mut archived = 0;
        let mut consumed = 0;
        let mut claims = 0;
        for name in chain {
            let body = self
                .files
                .entry(name.clone())
                .or_insert_with(|| Body::read(local, &name, view));
            consumed += usize::from(body.consumed);
            claims += usize::from(body.active);
            archived += usize::from(body.storage == "archived");
            if name == file {
                row["storage"] = json!(body.storage);
                row["consumed"] = json!(body.consumed);
                row["digest"] = json!(digest_status(expected, body.digest.as_deref()));
                if row["digest"] == "changed" {
                    view.gap("source-changed");
                }
                if let Some(basis) =
                    journal::artifact_decision_basis_view(&local.dir, &local.events, file)
                {
                    let decision_ref = basis
                        .decision
                        .as_deref()
                        .filter(|d| *d != file)
                        .and_then(valid_artifact_file);
                    let resolves_ref = basis
                        .resolves
                        .as_deref()
                        .filter(|r| *r != file)
                        .and_then(valid_artifact_file);
                    let proposer_distinct = basis.proposer.as_ref().map(|proposer| {
                        let auth = basis
                            .authority
                            .on_behalf_of
                            .as_deref()
                            .or(basis.authority.effective_actor.as_deref());
                        let prop = proposer
                            .on_behalf_of
                            .as_deref()
                            .or(proposer.actor.as_deref())
                            .or(proposer.participant.as_deref());
                        match (auth, prop) {
                            (Some(a), Some(p)) => a != p,
                            _ => true,
                        }
                    });
                    let basis_json = json!({
                        "basis": basis.basis.as_str(),
                        "decision": decision_ref,
                        "resolves": resolves_ref,
                        "accepted_position": basis.accepted_position.as_ref().map(|p| &p.id),
                        "accepted_revision": basis.accepted_position.as_ref().map(|p| &p.revision),
                        "accepted_status": basis.accepted_position_status,
                        "rounds": basis.rounds,
                        "scope": basis.scope.as_deref().map(journal::startup_decision_scope),
                        "authorizing_actor_recorded": basis.authority.effective_actor.is_some(),
                        "delegated": basis.authority.on_behalf_of.is_some(),
                        "proposer_distinct": proposer_distinct,
                        "corrected": !basis.corrections.is_empty(),
                        "open_questions": basis.remaining_open_questions.len(),
                        "caveats": basis.caveats,
                    });
                    view.evidence.add(Fact::Sources, &(file, &basis_json));
                    row["decision_basis"] = basis_json;
                }
            }
        }
        row["archived_in_lineage"] = json!(archived);
        row["consumed_in_lineage"] = json!(consumed);
        row["active_claims"] = json!(claims);
        self.sources.push(row);
    }

    fn items(
        &mut self,
        local: &Local,
        states: &States,
        selected: Option<(&series::Series, &str)>,
        change: Option<&str>,
        view: &mut View,
    ) {
        // Freeze the lookup keys before following any item source. Two
        // independent items can share a plan without sharing a change.
        let subjects: BTreeSet<_> = self.files.keys().cloned().collect();
        let active;
        let plans = match selected {
            Some((plan, _)) => std::slice::from_ref(plan),
            None => {
                active = series::active_in(&local.events);
                &active
            }
        };
        let lanes = journal::live_lanes_in(&local.events, local.now);
        let milestones = milestone::active_in(&local.events);
        struct MatchedItem<'a> {
            plan: &'a series::Series,
            position: Option<usize>,
            item: &'a series::Item,
            source: Option<&'a series::ItemSource>,
            id: Option<&'a str>,
            stage: &'static str,
            standing: bool,
            order: u8,
        }
        let mut matched = Vec::new();
        for plan in plans {
            let position = local
                .events
                .iter()
                .position(|e| e.event == "note" && e.file.as_ref() == Some(&plan.file));
            for item in &plan.items {
                let source = item.source.as_ref().filter(|s| s.project.is_none());
                let id = local_change(item);
                let matches = if let Some((_, wanted)) = selected {
                    item.id == wanted
                } else if let Some(change) = change {
                    id == Some(change)
                } else {
                    subjects.contains(&plan.file)
                        || source.is_some_and(|s| subjects.contains(&s.file))
                        || item
                            .waits_on
                            .as_ref()
                            .is_some_and(|w| subjects.contains(&w.file))
                        || item
                            .resolved_by
                            .as_ref()
                            .is_some_and(|r| r.kind != "checkpoint" && subjects.contains(&r.target))
                        || plan.follows.as_ref().is_some_and(|s| subjects.contains(s))
                };
                if !matches {
                    continue;
                }
                let standing = plan.retired.is_none() && item.stands();
                let mut recorded = ItemRow::of(item);
                let stage = if item.stands() && item.change.is_some() {
                    id.and_then(|id| states.get(id))
                        .map_or("unknown", |s| recorded_stage(s, &mut recorded))
                } else {
                    recorded.stage
                };
                // Order standing unfinished items ahead of completed and inactive rows
                // before source indexing so `sources[].index` stays bound to `items`.
                let order = if !standing {
                    2
                } else if matches!(stage, "integrated" | "done") {
                    1
                } else {
                    0
                };
                matched.push(MatchedItem {
                    plan,
                    position,
                    item,
                    source,
                    id,
                    stage,
                    standing,
                    order,
                });
            }
        }
        let total = matched.len();
        let open = matched.iter().filter(|m| m.order == 0).count();
        let done = matched.iter().filter(|m| m.order == 1).count();
        let inactive = total - open - done;
        matched.sort_by_key(|m| m.order);

        let mut rows = Vec::new();
        for MatchedItem {
            plan,
            position,
            item,
            source,
            id,
            stage,
            standing,
            ..
        } in matched
        {
            if item.project.is_some() || item.source.as_ref().is_some_and(|s| s.project.is_some()) {
                view.gap("foreign-item-unchecked");
            }
            if let Some(id) = id {
                self.changes.insert(id.to_owned());
            }
            if item.id.len() > 32 {
                view.gap("item-id-omitted");
            }
            if item.change.is_some() && item.project.is_none() && id.is_none() {
                view.gap("linked-change-unavailable");
            }
            let at = rows.len();
            if let Some(source) = source {
                self.source(
                    local,
                    &source.file,
                    None,
                    json!({"at":"item","index":at}),
                    view,
                );
            }
            if let Some(file) = &plan.follows {
                if let Some(file) = local.file(file) {
                    self.source(local, file, None, json!({"at":"series","index":at}), view);
                } else {
                    view.gap("nonlocal-source-unchecked");
                }
            }
            if let Some(home) = item.resolved_by.as_ref().filter(|r| r.kind != "checkpoint") {
                self.source(
                    local,
                    &home.target,
                    None,
                    json!({"at":"resolution","index":at}),
                    view,
                );
            }
            let live = lanes
                .iter()
                .filter(|l| {
                    l.item
                        .as_ref()
                        .is_some_and(|target| target.file == plan.file && target.item == item.id)
                })
                .inspect(|l| {
                    view.evidence.add(
                        Fact::Claim,
                        &(&l.owner, &l.opened_at, &l.last_activity, l.ttl_seconds),
                    )
                })
                .count();
            let wait = item.waits_on.as_ref().map(|w| {
                let facts = journal::question_facts(&local.events, &w.file, &w.question);
                view.evidence.add(Fact::Waits, &w);
                if let Some(q) = &facts {
                    view.evidence.question(q);
                } else {
                    view.gap("question-unavailable");
                }
                facts
            });
            let (prereqs, waves) = requirements(local, states, plan, item, view);
            let gates = milestone_gates(local, &milestones, plan, item, view);
            let key = (&plan.file, &item.id);
            view.evidence.add(
                Fact::Items,
                &(
                    key,
                    stage,
                    &item.state,
                    plan.retired.is_some(),
                    id,
                    &item.source,
                    &item.resolved_by,
                    plan.effective_proof(item),
                    live,
                ),
            );
            view.evidence.add(
                Fact::Prerequisites,
                &(key, &item.wave, &item.depends_on, &prereqs, &waves, &gates),
            );
            rows.push(json!({
                "stage":stage, "series_note":position,"id":(item.id.len()<=32).then_some(&item.id),
                "state":item.state,"retired":plan.retired.is_some(),"change_id":id,
                "standing":standing,
                "live_lanes":live,"wait":wait,"wave":item.wave.is_some(),
                "prerequisites":prereqs, "earlier_wave":waves, "milestones":gates,
                "proof_required":item.stands() && plan.item_requires_proof(item),
                "resolution":item.resolved_by.as_ref().map(|r| match r.kind.as_str() {
                    "decision" => "decision","conclusion"=>"conclusion","checkpoint"=>"checkpoint",_=>"unknown"
                })
            }));
        }
        if total > 0 {
            view.facts.insert(
                "items_summary",
                json!({
                    "open": open,
                    "done": done,
                    "inactive": inactive,
                    "total": total,
                }),
            );
        }
        view.rows("items", rows.into_iter());
    }

    fn finish(
        self,
        local: Option<&Local>,
        store: Option<&Store>,
        states: &States,
        view: &mut View,
    ) {
        if local.is_some() {
            view.rows("sources", self.sources.into_iter());
        }
        let Some(store) = store else {
            view.gap("no-run-ledger");
            return;
        };
        let Ok(events) = store.load_repository_events() else {
            view.gap("runs-inaccessible");
            return;
        };
        let deferrals = run::open_deferrals(&events);
        let mut rows = Vec::new();
        let (mut open, mut unbound, mut conflicts, mut deferred) = (0, 0, 0, 0);
        let rounds = run::rounds(&events);
        let mut corrections = Vec::new();
        let mut affected = BTreeMap::<String, Vec<_>>::new();
        for state in self.changes.iter().filter_map(|id| states.get(id)) {
            for c in crate::operator_corrections::derive(
                state,
                &rounds,
                local.map(|l| (l.dir.as_path(), l.events.as_slice())),
                false,
            ) {
                if matches!(
                    c.standing,
                    "unavailable" | "withdrawn-or-changed" | "imported"
                ) {
                    view.gap("operator-ruling-unconfirmed");
                }
                view.evidence.add(
                    Fact::CorrectionStanding,
                    &(&state.change_id, &c.brief, &c.source.previous, c.standing),
                );
                let mut pending = 0;
                let mut stale = 0;
                let mut uncertain = 0;
                for a in &c.assignments {
                    let key = (&state.change_id, &c.brief, &a.dispatch);
                    view.evidence
                        .add(Fact::CorrectionDelivery, &(key, a.delivery));
                    view.evidence.add(Fact::CorrectionResult, &(key, a.result));
                    pending += usize::from(a.delivery != "acknowledged" && a.result == "open");
                    stale += usize::from(a.result == "stale");
                    uncertain += usize::from(
                        matches!(a.result, "unconfirmed" | "unknown")
                            || matches!(
                                a.delivery,
                                "unconfirmed"
                                    | "unreached"
                                    | "unknown-brief"
                                    | "unbound"
                                    | "conflict"
                                    | "imported"
                            ),
                    );
                    affected.entry(a.dispatch.clone()).or_default().push(json!({
                        "brief":event_id(&c.brief),"standing":c.standing,"delivery":a.delivery,"result":a.result
                    }));
                }
                if c.standing == "operative" && (pending > 0 || stale > 0 || uncertain > 0) {
                    view.gap("correction-follow-up");
                }
                corrections.push(
                    json!({"change_id":state.change_id,"brief":event_id(&c.brief),
                    "previous":event_id(&c.source.previous),"standing":c.standing,
                    "assignments":c.assignments.len(),"pending":pending,"stale":stale,"uncertain":uncertain}),
                );
            }
        }
        if !corrections.is_empty() {
            view.rows("operator_corrections", corrections.into_iter());
        }
        for round in rounds {
            let dispatch = round.dispatch;
            let Payload::RunDispatched {
                journal,
                brief_event_id,
                ..
            } = &dispatch.payload
            else {
                continue;
            };
            let mut digest = None;
            let mut brief = None;
            let mut change_id = None;
            let subject = match &round.subject {
                Some(RunSubject::Change { id }) if self.changes.contains(id) => {
                    change_id = Some(id);
                    if let Some(event) = brief_event_id {
                        brief = Some(match states.get(id) {
                            Some(s) if s.latest_brief().is_some_and(|b| b.event_id == *event) => {
                                "current"
                            }
                            Some(s) if s.briefs.iter().any(|b| b.event_id == *event) => "prior",
                            _ => "unknown",
                        });
                    }
                    "change"
                }
                Some(RunSubject::Journal { file }) => {
                    let Some(actual) = local
                        .and_then(|l| l.file(file))
                        .and_then(|f| self.files.get(f))
                    else {
                        continue;
                    };
                    digest = Some(digest_status(
                        journal.as_ref().map(|j| j.digest.as_str()),
                        actual.digest.as_deref(),
                    ));
                    if digest == Some("changed") {
                        view.gap("dispatch-source-changed");
                    }
                    "journal"
                }
                Some(RunSubject::Fork { slug })
                    if self
                        .changes
                        .iter()
                        .filter_map(|id| states.get(id))
                        .any(|s| s.from_fork.as_ref().is_some_and(|f| f.slug == *slug)) =>
                {
                    "fork"
                }
                _ => continue,
            };
            view.evidence.add(
                Fact::Activity,
                &(
                    &dispatch.event_id,
                    round.binding.as_ref().map(|b| &b.event.event_id),
                    round.ending.as_ref().map(|e| &e.event.event_id),
                ),
            );
            let binding = match round.binding {
                None => {
                    unbound += 1;
                    "unbound"
                }
                Some(b) if !b.conflicts.is_empty() => {
                    conflicts += 1;
                    "conflict"
                }
                Some(_) => "bound",
            };
            let end = round.ending.as_ref();
            let count = deferrals
                .iter()
                .filter(|d| d.dispatch_event_id == dispatch.event_id)
                .count();
            deferred += count;
            open += usize::from(end.is_none());
            let priority = end.is_none() || count > 0 || binding == "conflict";
            let mut row = json!({
                "event": event_id(&dispatch.event_id), "subject": subject, "round": round.round,
                "change_id": change_id, "binding": binding, "brief": brief, "digest": digest,
                "liveness": "unknown", "outcome": end.map(|e| e.outcome),
                "ending": end.and_then(|e| event_id(&e.event.event_id)), "open_deferrals": count
            });
            view.evidence.add(Fact::Activity, &row);
            if let Some(links) = affected.remove(&dispatch.event_id) {
                row["operator_correction"] = links[0].clone();
                if links.len() > 1 {
                    *view.omitted.entry("run_corrections").or_default() += links.len() - 1;
                    view.incomplete = true;
                }
            }
            rows.push((!priority, row));
        }
        if conflicts > 0 {
            view.gap("binding-conflict");
        }
        if open > 0 {
            view.gap("liveness-unknown");
        }
        let forks = self
            .changes
            .iter()
            .filter_map(|id| states.get(id))
            .filter(|state| state.from_fork.is_some())
            .count();
        view.facts.insert(
            "activity",
            json!({
                "dispatches": rows.len(), "open": open, "ended": rows.len() - open,
                "unbound": unbound, "conflicts": conflicts, "open_deferrals": deferred,
                "fork_provenance": forks,
            }),
        );
        rows.sort_by_key(|(history, _)| *history);
        view.rows("runs", rows.into_iter().map(|(_, row)| row));
    }
}

fn digest_status(expected: Option<&str>, actual: Option<&str>) -> &'static str {
    match (expected, actual) {
        (None, _) => "unrecorded",
        (_, None) => "unavailable",
        (Some(e), Some(a)) if e == a || a.strip_prefix("sha256:") == Some(e) => "matched",
        _ => "changed",
    }
}

#[derive(Default, serde::Serialize)]
struct Counts {
    satisfied: usize,
    pending: usize,
    unknown: usize,
}

impl Counts {
    fn observe(&mut self, item: Option<&series::Item>, states: &States) {
        let fulfilled = item.and_then(|item| {
            if !item.stands() || item.project.is_some() {
                return None;
            }
            if let Some(id) = &item.change {
                let state = states.get(id)?;
                return Some(
                    state
                        .closure
                        .as_ref()
                        .is_some_and(|c| c.outcome == Closure::Integrated),
                );
            }
            Some(item.state == series::ItemState::Done)
        });
        match fulfilled {
            Some(true) => self.satisfied += 1,
            Some(false) => self.pending += 1,
            None => self.unknown += 1,
        }
    }
}

fn local_change(item: &series::Item) -> Option<&str> {
    item.change
        .as_deref()
        .filter(|id| item.project.is_none() && ids::validate_id_component(id).is_ok())
}

/// The same direct links drive both selected ledger reads and the counts.
/// A missing target occupies its own unknown slot.
fn visit_requirements(
    local: &Local,
    plan: &series::Series,
    item: &series::Item,
    mut observe: impl FnMut(bool, Option<&series::Item>),
) -> bool {
    for edge in &item.depends_on {
        let other;
        let target = if edge.project.is_some() {
            None
        } else if let Some(file) = &edge.series {
            other = series::replay(&local.events, file);
            other.as_ref().and_then(|s| s.item(&edge.item))
        } else {
            plan.item(&edge.item)
        };
        observe(false, target);
    }
    let gated = item
        .wave
        .as_ref()
        .and_then(|name| plan.waves.iter().position(|w| w.id == *name))
        .filter(|&i| plan.waves[i].gated);
    if let Some(i) = gated {
        for earlier in &plan.items {
            if earlier.stands()
                && plan.waves[..i]
                    .iter()
                    .any(|w| Some(&w.id) == earlier.wave.as_ref())
            {
                observe(true, Some(earlier));
            }
        }
    }
    gated.is_some()
}

fn requirements(
    local: &Local,
    states: &States,
    plan: &series::Series,
    item: &series::Item,
    view: &mut View,
) -> (Counts, Option<Counts>) {
    let mut direct = Counts::default();
    let mut wave = Counts::default();
    let gated = visit_requirements(local, plan, item, |earlier, target| {
        let counts = if earlier { &mut wave } else { &mut direct };
        counts.observe(target, states);
    });
    let wave = gated.then_some(wave);
    if direct.unknown > 0 || wave.as_ref().is_some_and(|w| w.unknown > 0) {
        view.gap("prerequisites-unchecked");
    }
    (direct, wave)
}

fn milestone_gates(
    local: &Local,
    milestones: &[milestone::Milestone],
    plan: &series::Series,
    item: &series::Item,
    view: &mut View,
) -> Value {
    let mut tracks = 0;
    let mut questions = Counts::default();
    for ms in milestones {
        let Some(track) = ms
            .tracks
            .iter()
            .find(|track| track.reference.project.is_none() && track.reference.file == plan.file)
        else {
            continue;
        };
        tracks += 1;
        let Some(index) = ms
            .waves
            .iter()
            .position(|wave| Some(&wave.id) == item.wave.as_ref())
        else {
            continue;
        };
        let gated = |wave: &milestone::Wave| wave.gated.unwrap_or(!ms.advisory_waves);
        if track.role != milestone::TrackRole::Critical || !gated(&ms.waves[index]) {
            continue;
        }
        if index > 0 {
            view.gap("milestone-tracks-unchecked");
        }
        for question in ms.waves[..=index]
            .iter()
            .filter(|w| gated(w))
            .filter_map(|w| w.after_question.as_ref())
        {
            let facts = journal::question_facts(&local.events, &question.file, &question.question);
            view.evidence
                .add(Fact::Waits, &(&question.file, &question.question));
            if let Some(q) = &facts {
                view.evidence.question(q);
            }
            match facts {
                Some(q) if matches!(q.delivery, journal::DeliveryState::Answered) => {
                    questions.satisfied += 1
                }
                Some(_) => questions.pending += 1,
                None => {
                    view.gap("question-unavailable");
                    questions.unknown += 1;
                }
            }
        }
    }
    json!({"tracks":tracks,"question_gates":questions})
}
