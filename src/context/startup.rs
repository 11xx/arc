//! Private startup context. Only typed facts, validated bare local
//! identifiers, and local references cross the output boundary. Neither an
//! assignment nor permission follows from a match.

use super::{commands, gitio, journal, ChangeState, Ctx, Store};
use crate::{config, ids, slots, status, ExecutionRole};
use anyhow::Result;
use serde::Serialize;
use serde_json::{json, Value};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::fs;
use std::path::Path;

mod activity;
mod delta;

pub(crate) use delta::Comparison;
use delta::Fact;

#[derive(Clone, Copy)]
pub(crate) enum Anchor<'a> {
    Artifact(&'a str),
    Item(&'a str),
}

const SCHEMA: &str = "arc-startup/1";
const LIMIT: usize = 8192;
const SUBJECT_LIMIT: usize = 32;
type States = BTreeMap<String, ChangeState>;

#[derive(Serialize)]
struct View {
    #[serde(skip)]
    evidence: delta::Evidence,
    #[serde(skip)]
    subject_only: bool,
    #[serde(skip)]
    read_target: Option<String>,
    schema: &'static str,
    selection: &'static str,
    role: &'static str,
    change_id: Option<String>,
    safe_read: &'static str,
    incomplete: bool,
    journal: &'static str,
    gaps: Vec<&'static str>,
    omitted: BTreeMap<&'static str, usize>,
    choices: Vec<Value>,
    #[serde(flatten)]
    facts: BTreeMap<&'static str, Value>,
}

impl View {
    fn new(role: ExecutionRole, subject_only: bool) -> Self {
        Self {
            evidence: delta::Evidence::default(),
            subject_only,
            read_target: None,
            schema: SCHEMA,
            selection: "ledger-inaccessible",
            role: role.as_str(),
            change_id: None,
            safe_read: "orient",
            incomplete: true,
            journal: "unchecked",
            gaps: Vec::new(),
            omitted: BTreeMap::new(),
            choices: Vec::new(),
            facts: BTreeMap::new(),
        }
    }

    fn gap(&mut self, reason: &'static str) {
        self.incomplete = true;
        if !self.gaps.contains(&reason) {
            self.gaps.push(reason);
        }
    }

    fn rows(&mut self, key: &'static str, rows: impl Iterator<Item = Value>) {
        self.rows_capped(key, 12, rows);
    }

    fn rows_capped(&mut self, key: &'static str, cap: usize, rows: impl Iterator<Item = Value>) {
        let mut shown = Vec::new();
        for row in rows {
            if row.is_null() || shown.len() == cap {
                *self.omitted.entry(key).or_default() += 1;
                self.incomplete = true;
            } else {
                shown.push(row);
            }
        }
        self.facts.insert(key, Value::Array(shown));
    }

    fn render(&self, json: bool) -> String {
        if json {
            return serde_json::to_string(self).expect("startup contains JSON values");
        }
        let mut out = format!(
            "{}  {}  {}  (role {})\n",
            self.schema,
            self.selection,
            self.change_id
                .as_deref()
                .unwrap_or(if matches!(self.selection, "artifact" | "item") {
                    "local journal"
                } else {
                    "no selection"
                }),
            self.role
        );
        let read: Cow<'_, str> = match self.safe_read {
            "log" => match self.change_id.as_deref() {
                Some(id) => Cow::Owned(format!("arc log {id}")),
                None => Cow::Borrowed("arc log <CHANGE>"),
            },
            "choose" => Cow::Borrowed("arc resume --startup <CHANGE>"),
            "journal" => Cow::Borrowed("arc journal dir --explain"),
            "artifact" => match self.read_target.as_deref() {
                Some(file) => Cow::Owned(format!("arc journal show {file}")),
                None => Cow::Borrowed("arc journal show <FILE>"),
            },
            "item" => match self.read_target.as_deref() {
                Some(series) => Cow::Owned(format!("arc progress {series}")),
                None => Cow::Borrowed("arc progress <SERIES>"),
            },
            "planning" => match self
                .facts
                .get("recent_session")
                .and_then(|s| s["session"].as_str())
            {
                Some(id) => Cow::Owned(format!(
                    "arc resume  (or arc catchup; arc rescue --session {id})"
                )),
                None => Cow::Borrowed("arc resume  (or arc catchup)"),
            },
            _ => Cow::Borrowed("arc guide orient"),
        };
        let _ = writeln!(out, "Inspect only: {read}");
        if self.incomplete {
            let reason = if !self.gaps.is_empty() {
                self.gaps.join(", ")
            } else if !self.omitted.is_empty() {
                let keys: Vec<&str> = self.omitted.keys().copied().collect();
                format!("references omitted ({})", keys.join(", "))
            } else if self.safe_read == "planning" {
                "no open change; active planning context present".to_string()
            } else {
                self.selection.to_string()
            };
            let _ = writeln!(out, "Context incomplete: {reason}");
        }
        render_choices(&self.choices, &mut out);
        for key in [
            "comparison",
            "claim",
            "checkout",
            "head",
            "snapshot",
            "advisory_handoff",
            "status",
            "recovery",
            "guards",
            "brief",
            "probes",
            "findings",
            "kept",
            "sources",
            "items_summary",
            "items",
            "questions",
            "linked_changes_summary",
            "linked_changes",
            "operator_corrections",
            "activity",
            "runs",
            "recent_retirements",
            "series",
            "workbenches",
            "open_items",
            "open_questions",
            "active_lanes",
            "recent_session",
            "exits",
        ] {
            if let Some(value) = self.facts.get(key) {
                if key == "open_items" {
                    let rendered = value
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|row| {
                            let kind = row["kind"].as_str().unwrap_or_default();
                            let file = row["file"].as_str().unwrap_or_default();
                            match row["concluded_by"].as_str() {
                                Some(conclusion) => {
                                    format!("{kind} {file} [concluded: {conclusion}]")
                                }
                                None => format!("{kind} {file}"),
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(", ");
                    if !rendered.is_empty() {
                        let _ = writeln!(out, "open_items: {rendered}");
                    }
                    continue;
                }
                if key == "open_questions" {
                    let rendered = value
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|row| {
                            format!(
                                "{} ({}, {})",
                                row["id"].as_str().unwrap_or_default(),
                                row["file"].as_str().unwrap_or_default(),
                                row["settle_by"].as_str().unwrap_or("person")
                            )
                        })
                        .collect::<Vec<_>>()
                        .join(", ");
                    if !rendered.is_empty() {
                        let _ = writeln!(out, "open_questions: {rendered}");
                    }
                    continue;
                }
                if matches!(key, "recent_retirements" | "series") {
                    let title = if key == "series" {
                        "Active series"
                    } else {
                        "Recently retired series (local evidence)"
                    };
                    let _ = writeln!(out, "{title}:");
                    for row in value.as_array().into_iter().flatten() {
                        let file = row["file"].as_str().unwrap_or_default();
                        if key == "series" {
                            let _ = write!(
                                out,
                                "  {file}  open={}  total={}",
                                row["open"], row["total"]
                            );
                            if let Some(n) =
                                row["open_with_consumed_source"].as_u64().filter(|n| *n > 0)
                            {
                                let _ = write!(out, "  ({n} open rows have consumed sources, check before starting)");
                            }
                        } else {
                            let _ = write!(
                                out,
                                "  {file}  {}/{} confirmed complete",
                                row["complete"], row["total"]
                            );
                            if let Some(n) = row["unknown"].as_u64().filter(|n| *n > 0) {
                                let _ = write!(out, "  {n} unchecked — arc progress {file}");
                            }
                            if let Some(conclusion) = row["conclusion"].as_str() {
                                let _ = write!(out, "\n    arc journal show {conclusion}");
                            }
                        }
                        out.push('\n');
                    }
                    continue;
                }
                let _ = writeln!(out, "{key}: {}", text_fact(key, value));
            }
        }
        let _ = write!(out, "Journal: {}", self.journal);
        for (key, n) in &self.omitted {
            let _ = write!(out, "\nOmitted {key}: {n}");
        }
        out
    }

    // Item references index the emitted rows. Both the row cap and the
    // wire budget can shorten that array independently of the sources.
    fn omit_hidden_item_sources(&mut self) {
        if !self.omitted.contains_key("items") {
            return;
        }
        let visible = self
            .facts
            .get("items")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        if let Some(sources) = self.facts.get_mut("sources").and_then(Value::as_array_mut) {
            let before = sources.len();
            sources.retain(|source| {
                !matches!(
                    source["at"].as_str(),
                    Some("item" | "series" | "resolution")
                ) || source["index"].as_u64().is_some_and(|i| i < visible as u64)
            });
            if sources.len() < before {
                *self.omitted.entry("sources").or_default() += before - sources.len();
            }
        }
    }

    fn bounded(mut self, json: bool) -> String {
        // Budget the actual wire form including the final newline. Drop whole
        // references, retaining their counts and the higher priority facts.
        loop {
            self.omit_hidden_item_sources();
            let body = self.render(json);
            if body.len() < LIMIT {
                if json && self.facts.contains_key("observation") {
                    return delta::bind_output(&self);
                }
                return body;
            }
            self.incomplete = true;
            let sections = [
                "sources",
                "kept",
                "findings",
                "probes",
                "linked_changes",
                "questions",
                "items",
                "runs",
                "operator_corrections",
                "open_questions",
                "open_items",
                "active_lanes",
                "workbenches",
                "recent_retirements",
                "series",
            ];
            // Retain a pointer in each section until every longer list
            // has been shortened. A long run history can crowd out intent.
            if let Some(key) = [usize::from(!self.subject_only), 0]
                .into_iter()
                .find_map(|floor| {
                    sections.into_iter().find(|key| {
                        self.facts
                            .get_mut(key)
                            .and_then(Value::as_array_mut)
                            .filter(|rows| rows.len() > floor)
                            .and_then(Vec::pop)
                            .is_some()
                    })
                })
            {
                *self.omitted.entry(key).or_default() += 1;
            } else if self.choices.pop().is_some() {
                *self.omitted.entry("choices").or_default() += 1;
            } else if self.facts.remove("recent_session").is_some() {
                *self.omitted.entry("recent_session").or_default() += 1;
            } else {
                if self.subject_only {
                    return if json {
                        r#"{"schema":"arc-startup/1","selection":"oversize","change_id":null,"incomplete":true,"safe_read":"orient","gaps":["peer-changes-unchecked"]}"#.into()
                    } else {
                        "arc-startup/1  Context incomplete (oversize, peer-changes-unchecked). Inspect only: arc guide orient".into()
                    };
                }
                return if json {
                    r#"{"schema":"arc-startup/1","selection":"oversize","change_id":null,"incomplete":true,"safe_read":"orient"}"#.into()
                } else {
                    "arc-startup/1  Context incomplete (oversize). Inspect only: arc guide orient"
                        .into()
                };
            }
        }
    }
}

fn render_choice_line(row: &Value, indent: &str, out: &mut String) {
    let id = row["change_id"].as_str().unwrap_or_default();
    let status = match (row["stage"].as_str(), row["has_patchset"].as_bool()) {
        (Some("opened"), _) | (_, Some(false)) => Some("no-patchset"),
        (Some(stage), _) => Some(stage),
        (None, _) => None,
    };
    let mut flags = Vec::new();
    if row["branch_matches"] == Value::Bool(true) {
        flags.push("branch=true");
    }
    if row["worktree_matches"] == Value::Bool(true) {
        flags.push("worktree=true");
    }
    if row["lease_names_change"] == Value::Bool(true) {
        flags.push("lease=true");
    }
    let _ = write!(out, "{indent}{id}");
    if let Some(status) = status {
        let _ = write!(out, "  [{status}]");
    }
    if !flags.is_empty() {
        let _ = write!(out, "  {}", flags.join(" "));
    }
    out.push('\n');
}

fn render_choices(choices: &[Value], out: &mut String) {
    if choices.is_empty() {
        return;
    }
    let has_series = choices.iter().any(|row| row["series"].as_str().is_some());
    if !has_series {
        for row in choices {
            render_choice_line(row, "  ", out);
        }
        return;
    }
    let mut order: Vec<&str> = Vec::new();
    let mut slug_counts: BTreeMap<String, usize> = BTreeMap::new();
    for row in choices {
        if let Some(file) = row["series"].as_str() {
            if !order.contains(&file) {
                order.push(file);
                if let Some((_, topic, _)) = journal::parse_artifact_name(file) {
                    *slug_counts.entry(topic).or_default() += 1;
                }
            }
        }
    }
    for file in order {
        let label = journal::parse_artifact_name(file)
            .map(|(_, topic, _)| topic)
            .filter(|topic| slug_counts.get(topic).copied().unwrap_or(0) == 1)
            .unwrap_or_else(|| file.to_owned());
        let _ = writeln!(out, "series {label}:");
        for row in choices
            .iter()
            .filter(|row| row["series"].as_str() == Some(file))
        {
            render_choice_line(row, "  ", out);
        }
    }
    let ungrouped: Vec<&Value> = choices
        .iter()
        .filter(|row| row["series"].as_str().is_none())
        .collect();
    if !ungrouped.is_empty() {
        let _ = writeln!(out, "ungrouped:");
        for row in ungrouped {
            render_choice_line(row, "  ", out);
        }
    }
}

pub(super) fn choice_stage(state: &ChangeState) -> &'static str {
    if let Some(closure) = &state.closure {
        return if closure.outcome == crate::model::Closure::Integrated {
            "integrated"
        } else {
            "closed"
        };
    }
    let Some(patchset) = state.latest_patchset() else {
        return "opened";
    };
    if let Some(verdict) = state
        .latest_verdict()
        .filter(|verdict| verdict.patchset_id == patchset.id)
    {
        return match verdict.verdict {
            crate::model::Verdict::Approved => "approved",
            crate::model::Verdict::ChangesRequested => "changes-requested",
            crate::model::Verdict::CommentOnly => "comment-only",
        };
    }
    if verified_at_head(state, &patchset.head) {
        "verified"
    } else {
        "snapshotted"
    }
}

fn verified_at_head(state: &ChangeState, head: &str) -> bool {
    let mut latest: BTreeMap<&str, crate::model::VerifyResult> = BTreeMap::new();
    for entry in &state.verifications {
        let Some(gate) = entry.gate.as_deref() else {
            continue;
        };
        if entry.recorded_revision != head
            || entry.probe.is_some()
            || entry.result == crate::model::VerifyResult::NotAdmitted
        {
            continue;
        }
        latest.insert(gate, entry.result);
    }
    !latest.is_empty()
        && latest
            .values()
            .all(|result| *result == crate::model::VerifyResult::Pass)
}

fn is_zero(value: &Value) -> bool {
    value.as_u64() == Some(0) || value.as_i64() == Some(0)
}

fn is_false(value: &Value) -> bool {
    value.as_bool() == Some(false)
}

fn omit_text_field(
    section: &str,
    key: &str,
    value: &Value,
    object: &serde_json::Map<String, Value>,
) -> bool {
    // Linked items complete via their change's closure (`stage`); omit
    // redundant raw `state` in text output only while keeping JSON unchanged.
    if section == "items" && key == "state" && object.get("change_id").is_some_and(|v| !v.is_null())
    {
        return true;
    }
    match (section, key) {
        (
            "sources",
            "predecessors"
            | "successors"
            | "archived_in_lineage"
            | "consumed_in_lineage"
            | "active_claims",
        )
        | ("items", "live_lanes")
        | ("items_summary", "inactive")
        | ("questions" | "wait", "deliveries")
        | ("runs", "open_deferrals")
        | ("operator_corrections", "pending" | "stale" | "uncertain")
        | (
            "activity",
            "open" | "ended" | "unbound" | "conflicts" | "open_deferrals" | "fork_provenance",
        )
        | ("exits", "active_claims" | "open_items" | "open_questions" | "active_lanes")
        | ("recent_session", "artifacts" | "workbenches")
        | ("brief", "required_probes" | "required_reads")
        | ("guards", "history_count")
        | ("status", "holds" | "open_findings" | "blocking_findings" | "unproved_items")
        | ("recovery", "holds" | "unproved_items")
        | ("milestones", "tracks")
        | ("counts", "satisfied" | "pending" | "unknown")
        | ("decision_basis", "open_questions") => is_zero(value),

        ("sources", "pending_transition" | "consumed" | "history")
        | ("items", "retired" | "wave" | "proof_required")
        | ("linked_changes", "closed" | "assigned" | "active_claim")
        | ("probes", "undischargeable")
        | ("findings", "contested")
        | ("claim", "stale" | "expired")
        | ("snapshot", "claim_changed")
        | ("brief", "plan")
        | ("guards", "round_limit" | "scope_growth")
        | ("status", "landing_pending" | "provisional_pending" | "needs_rebase" | "contested")
        | ("recovery", "landing_pending" | "provisional_pending" | "blocked_by_changes")
        | ("comparison", "reader_changed" | "prior_incomplete")
        | ("decision_basis", "delegated" | "corrected") => is_false(value),

        ("linked_changes", "stale") => value.is_null() || is_false(value),
        ("sources", "file")
        | ("items", "id" | "change_id" | "wait" | "earlier_wave" | "resolution")
        | ("runs", "round" | "change_id" | "brief" | "digest" | "outcome" | "ending")
        | ("claim", "stage")
        | ("checkout", "lease_names_change")
        | ("snapshot", "brief_version")
        | ("brief", "slice")
        | ("guards", "decision" | "round_decision" | "growth_decision" | "unavailable")
        | ("status", "brief_drift" | "verdict")
        | (
            "decision_basis",
            "decision" | "resolves" | "accepted_position" | "accepted_revision" | "accepted_status"
            | "rounds" | "scope" | "proposer_distinct",
        ) => value.is_null(),

        ("status", "blockers")
        | ("comparison", "no_longer_observed" | "newly_observed")
        | ("decision_basis", "caveats") => value.as_array().is_some_and(Vec::is_empty),
        _ => false,
    }
}

fn child_section<'a>(section: &'a str, key: &str) -> &'a str {
    match (section, key) {
        ("items", "prerequisites" | "earlier_wave") => "counts",
        ("items", "milestones") => "milestones",
        ("items", "wait") => "wait",
        ("milestones", "question_gates") => "counts",
        ("sources", "decision_basis") => "decision_basis",
        _ => section,
    }
}

fn text_object_opt(section: &str, map: &serde_json::Map<String, Value>) -> Option<String> {
    let mut parts = Vec::new();
    for (k, v) in map {
        if omit_text_field(section, k, v, map) {
            continue;
        }
        let child = child_section(section, k);
        let rendered = match v {
            Value::Object(inner) => match text_object_opt(child, inner) {
                Some(s) => s,
                None => continue,
            },
            _ => text_fact(child, v),
        };
        parts.push(format!("{}={rendered}", k.replace('_', " ")));
    }
    (!parts.is_empty()).then(|| parts.join("  "))
}

fn text_fact(section: &str, value: &Value) -> String {
    match value {
        Value::Null => "—".to_string(),
        Value::String(s) => s.clone(),
        Value::Array(a) if a.is_empty() => "none".to_string(),
        Value::Array(a) => a
            .iter()
            .map(|v| text_fact(section, v))
            .collect::<Vec<_>>()
            .join(", "),
        Value::Object(map) => text_object_opt(section, map).unwrap_or_else(|| "none".to_string()),
        _ => value.to_string(),
    }
}

pub(crate) fn print(
    ctx: &Ctx,
    role: ExecutionRole,
    (arg, flag): (Option<&str>, Option<&str>),
    anchor: Option<Anchor<'_>>,
    subject_only: bool,
    json: bool,
    comparison: Comparison,
) {
    // A status read must not refresh a checkout's index.
    std::env::set_var("GIT_OPTIONAL_LOCKS", "0");
    let mut view = View::new(role, subject_only);
    view.evidence = comparison.start(ctx, role, subject_only);
    if let Some(anchor) = anchor {
        activity::inspect(ctx, anchor, &mut view);
    } else if observe(ctx, arg, flag, &mut view).is_err() {
        view.gap("ledger-inaccessible");
    }
    if subject_only {
        view.gap("peer-changes-unchecked");
    }
    if comparison.requested() {
        comparison.finish(&mut view, json);
    }
    println!("{}", view.bounded(json));
}

// Without Git, resolve only the local binding and explicit scopes. Looking
// for a relocated binding belongs to journal dir, which can walk the registry.
fn direct_journal(cwd: &Path) -> Result<Option<std::path::PathBuf>> {
    let cfg = config::load()?;
    if std::env::var_os("ARC_JOURNAL_DIR").is_some_and(|v| !v.is_empty())
        || cfg
            .journal_dirs
            .keys()
            .filter_map(|s| config::expand_tilde(s).ok())
            .filter(|p| p.is_absolute())
            .filter_map(|p| fs::canonicalize(p).ok())
            .any(|p| cwd.starts_with(p))
    {
        return journal::resolve_dir(cwd).map(Some);
    }
    let dir = crate::registry::journals_root(&cfg).join(config::path_slug(cwd));
    Ok(
        (dir.is_dir() && journal::recorded_anchor(&dir)?.is_none_or(|a| Path::new(&a) == cwd))
            .then_some(dir),
    )
}

/// Only direct blockers need supersession resolution. Repository replay
/// already supplies the entire local landing component. A failed or truncated
/// traversal must never supply a partial map to dependency_status.
fn subject_states(store: &Store, id: &str, view: &mut View) -> Result<Option<States>> {
    let read = store.read()?;
    // A directory with a missing events subtree is damaged. Only a
    // negative membership check needs a listing, shared by all misses.
    let mut listing = None;
    let mut exact_state = |id: &str| -> Result<Option<ChangeState>> {
        if !store.holds_change(id)? {
            let all = match &listing {
                Some(all) => all,
                None => listing.insert(read.change_ids()?),
            };
            anyhow::ensure!(!all.iter().any(|listed| listed == id), "missing events");
            return Ok(None);
        }
        let state = read.state(id)?;
        anyhow::ensure!(state.change_id == id, "mismatched change");
        Ok(Some(state))
    };
    let Some(subject) = exact_state(id)? else {
        view.selection = "invalid-subject";
        return Ok(None);
    };
    let mut seen = BTreeSet::from([id.to_owned()]);
    let mut states = States::new();
    for (edges, follow) in [(&subject.blocked_by, true), (&subject.lands_with, false)] {
        for edge in edges {
            let mut next = Some(edge.clone());
            while let Some(key) = next.take() {
                if !seen.insert(key.clone()) {
                    break;
                }
                if seen.len() > SUBJECT_LIMIT {
                    view.selection = "subject-limit";
                    view.gap("forward-limit");
                    return Ok(None);
                }
                let state = match exact_state(&key) {
                    Ok(Some(state)) => state,
                    Ok(None) => break,
                    Err(_) => {
                        view.gap("forward-change-inaccessible");
                        return Ok(None);
                    }
                };
                if follow {
                    next = state
                        .closure
                        .as_ref()
                        .filter(|c| c.outcome == crate::model::Closure::Superseded)
                        .and_then(|c| c.superseded_by.clone());
                }
                states.insert(key, state);
            }
        }
    }
    states.insert(id.to_owned(), subject);
    Ok(Some(states))
}

struct Checkout<'a> {
    root: Option<&'a Path>,
    branch: Option<String>,
    slot: Option<slots::SlotState>,
}

impl<'a> Checkout<'a> {
    fn read(cwd: &Path, root: Option<&'a Path>) -> Self {
        Self {
            root,
            branch: gitio::current_branch(cwd).ok().flatten(),
            slot: root.and_then(local_slot),
        }
    }

    fn holder(&self) -> Option<&str> {
        self.slot.as_ref()?.lease.as_ref()?.change_id.as_deref()
    }

    fn matches(&self, state: &ChangeState) -> (Option<bool>, Option<bool>) {
        let branch = self.branch.as_ref().map(|b| b == &state.branch);
        let path = state
            .worktree
            .as_deref()
            .map(Path::new)
            .filter(|p| p.is_absolute())
            .and_then(|path| fs::canonicalize(path).ok())
            .zip(self.root)
            .map(|(p, root)| p == root);
        (branch, path)
    }

    fn candidate(&self, state: &ChangeState) -> bool {
        let (branch, path) = self.matches(state);
        branch == Some(true)
            || path == Some(true)
            || self.holder() == Some(state.change_id.as_str())
    }

    fn confirmed(&self, state: &ChangeState) -> bool {
        self.matches(state) == (Some(true), Some(true))
            && owned(self.root, state, self.slot.as_ref())
    }
}

/// A durable derived link requires the same checkout agreement as automatic startup.
pub(crate) fn handoff_subject(cwd: &Path, root: &Path) -> Option<(String, ChangeState)> {
    let root = fs::canonicalize(root).ok()?;
    let checkout = Checkout::read(cwd, Some(&root));
    let store = Store::discover_existing_for_reading(cwd).ok()??;
    let (states, warnings) = store.read_orientation_states_readonly().ok()?;
    let mut candidates = states
        .into_values()
        .filter(|s| !s.is_closed() && checkout.candidate(s));
    let state = candidates.next()?;
    (warnings.is_empty() && candidates.next().is_none() && checkout.confirmed(&state))
        .then_some((store.repository_id, state))
}

fn observe(ctx: &Ctx, arg: Option<&str>, flag: Option<&str>, view: &mut View) -> Result<()> {
    let cwd = &ctx.cwd;
    let mut store = match Store::discover_existing_for_reading(cwd) {
        Ok(Some(store)) => store,
        Ok(None) => {
            view.selection = "no-ledger";
            if !view.subject_only && arg.or(flag).is_none() {
                let info = activity::exits(ctx, None, view, &States::new());
                if info.has_planning_context {
                    view.safe_read = "planning";
                }
            }
            return Ok(());
        }
        Err(e) if super::not_inside_git_repository(&e) => {
            let mut bound = None;
            view.selection = match direct_journal(cwd) {
                Ok(Some(dir)) => {
                    bound = Some(dir);
                    "journal-only"
                }
                Ok(None) => "unbound",
                Err(_) => "journal-inaccessible",
            };
            view.safe_read = "journal";
            if let Some(dir) = bound {
                if !view.subject_only && arg.or(flag).is_none() {
                    let info = activity::exits(ctx, Some(dir), view, &States::new());
                    if info.has_planning_context {
                        view.safe_read = "planning";
                    }
                }
            }
            return Ok(());
        }
        Err(e) => return Err(e),
    };
    let root = gitio::toplevel(cwd)
        .ok()
        .and_then(|path| fs::canonicalize(path).ok());
    if let Some(top) = &root {
        store.review_clearance = crate::policy::load(top)
            .map(|p| p.policy.review_clearance)
            .unwrap_or(crate::policy::ReviewClearance::Assessed);
    }
    let states = if view.subject_only {
        let Some(id) = arg
            .or(flag)
            .filter(|id| ids::validate_id_component(id).is_ok() && flag.is_none_or(|f| f == *id))
        else {
            view.selection = "invalid-subject";
            return Ok(());
        };
        let Some(states) = subject_states(&store, id, view)? else {
            return Ok(());
        };
        states
    } else {
        // Aggregate readers normally print per-change warnings with private
        // paths. An unreadable peer can also hide a second checkout match.
        let (states, warnings) = store.read_orientation_states_readonly()?;
        if !warnings.is_empty() {
            view.gap("unreadable-changes");
            view.omitted.insert("changes", warnings.len());
            return Ok(());
        }
        states
    };
    let checkout = Checkout::read(cwd, root.as_deref());
    let holder = checkout.holder();
    let mut candidates = Vec::new();
    let selected = if view.subject_only {
        view.selection = "explicit";
        arg.or(flag).and_then(|id| states.get(id))
    } else if let Some(subject) = arg.or(flag) {
        let resolve = |s: &str| {
            store
                .resolve_change(s)
                .ok()
                .filter(|id| states.contains_key(id))
        };
        let id = resolve(subject);
        if id.is_none() || arg.is_some() && flag.is_some_and(|s| resolve(s) != id) {
            view.selection = "invalid-subject";
            if ids::validate_id_component(subject).is_ok() {
                candidates.extend(states.values().filter(|s| s.change_id.starts_with(subject)));
            }
            None
        } else {
            view.selection = "explicit";
            id.and_then(|id| states.get(&id))
        }
    } else {
        let open = || states.values().filter(|s| !s.is_closed());
        candidates.extend(open().filter(|s| checkout.candidate(s)));
        match candidates.as_slice() {
            [s] if checkout.confirmed(s) => {
                view.selection = "checkout";
                Some(*s)
            }
            [] => {
                view.selection = "no-match";
                candidates.extend(open());
                None
            }
            _ => {
                view.selection = "checkout-conflict";
                None
            }
        }
    };
    let Some(state) = selected else {
        let exits_info = if !view.subject_only && arg.or(flag).is_none() {
            activity::exits(ctx, None, view, &states)
        } else {
            activity::ExitsInfo::default()
        };
        let mut full_candidates: Vec<ChangeState> = Vec::new();
        if !candidates.is_empty() {
            view.safe_read = "choose";
            // Reload full state only for closed prefix-match candidates so
            // `latest_activity` matches full-history ordering exactly.
            let any_closed = candidates.iter().any(|s| s.is_closed());
            if any_closed {
                for s in &candidates {
                    if s.is_closed() {
                        if let Ok(full) = store.state(&s.change_id) {
                            full_candidates.push(full);
                            continue;
                        }
                    }
                    full_candidates.push((*s).clone());
                }
                full_candidates.sort_by(|a, b| {
                    latest_activity(b)
                        .cmp(&latest_activity(a))
                        .then_with(|| a.change_id.cmp(&b.change_id))
                });
                candidates = full_candidates.iter().collect();
            } else {
                candidates.sort_by(|a, b| {
                    latest_activity(b)
                        .cmp(&latest_activity(a))
                        .then_with(|| a.change_id.cmp(&b.change_id))
                });
            }
        } else if exits_info.has_planning_context {
            view.safe_read = "planning";
        }
        for s in candidates {
            if view.choices.len() == 24 || ids::validate_id_component(&s.change_id).is_err() {
                *view.omitted.entry("choices").or_default() += 1;
                continue;
            }
            let (branch, path) = checkout.matches(s);
            let mut row = json!({
                "change_id": s.change_id,
                "stage": choice_stage(s),
                "has_patchset": s.latest_patchset().is_some(),
                "branch_matches": branch,
                "worktree_matches": path,
                "lease_names_change": holder.map(|id| id == s.change_id),
            });
            if let Some(series) = exits_info.change_series.get(&s.change_id) {
                row["series"] = Value::String(series.clone());
            }
            view.choices.push(row);
        }
        return Ok(());
    };
    // An explicit closed subject may have been loaded via the compact
    // orientation summary; load its full state so `describe` sees every
    // verification, message, and changelog entry.
    let full_selected;
    let state = if !view.subject_only && state.is_closed() {
        full_selected = store.state(&state.change_id)?;
        &full_selected
    } else {
        state
    };
    ids::validate_id_component(&state.change_id)?;
    let (branch, path) = checkout.matches(state);
    let agreed = !state.is_closed() && checkout.confirmed(state);
    view.change_id = Some(state.change_id.clone());
    view.evidence.subject(&(
        "change",
        &store.repository_id,
        &state.change_id,
        &state.review_round_origin,
    ));
    view.evidence.change(state);
    view.safe_read = "log";
    view.incomplete = false;
    if state.is_closed() {
        view.selection = "closed";
    } else if !agreed {
        view.gap("checkout-unconfirmed");
    }
    view.facts.insert(
        "checkout",
        json!({
            "branch_matches": branch, "worktree_matches": path, "confirmed": agreed,
            "lease_names_change": holder.map(|id| id == state.change_id),
        }),
    );
    describe(ctx, &store, &states, state, agreed, view);
    if !view.subject_only {
        activity::change(ctx, &store, &states, state, view);
    } else if crate::operator_corrections::applies(state) {
        view.gap("operator-corrections-unchecked");
    }
    Ok(())
}

pub(super) fn latest_activity(state: &ChangeState) -> chrono::DateTime<chrono::Utc> {
    let mut latest = state.opened_at;
    let mut bump = |at: chrono::DateTime<chrono::Utc>| {
        if at > latest {
            latest = at;
        }
    };
    for p in &state.patchsets {
        bump(p.created_at);
    }
    for b in &state.briefs {
        bump(b.ts);
    }
    if let Some(c) = &state.changelog {
        bump(c.created_at);
    }
    for m in &state.messages {
        bump(m.created_at);
    }
    for v in &state.verdicts {
        bump(v.created_at);
    }
    for v in &state.external_verdicts {
        bump(v.created_at);
    }
    for v in &state.audit_verdicts {
        bump(v.created_at);
    }
    for v in &state.verifications {
        bump(v.created_at);
    }
    for v in &state.post_integration_verifications {
        bump(v.created_at);
    }
    for r in &state.verification_runs {
        bump(r.created_at);
    }
    for k in &state.kept {
        bump(k.created_at);
    }
    if let Some(claim) = &state.claim {
        bump(claim.claimed_at);
        bump(claim.last_activity_at);
        if let Some(progress) = &claim.progress {
            bump(progress.changed_at);
        }
    }
    for h in state.holds.values() {
        bump(h.created_at);
    }
    if let Some(c) = &state.closure {
        bump(c.created_at);
    }
    for e in state
        .provisional_integrations
        .iter()
        .chain(&state.provisional_resolutions)
    {
        bump(e.created_at);
    }
    latest
}

/// Pool::existing takes a creating lock. Read just this checkout's pool
/// metadata and reuse the slot reader and Git owner checks without a lock.
fn local_slot(root: &Path) -> Option<slots::SlotState> {
    let name = root.file_name()?.to_str()?;
    let parent = root.parent()?;
    if !name.starts_with("slot-") || !slots::owned_here(root, parent) {
        return None;
    }
    let record: Value = serde_json::from_slice(&fs::read(parent.join("pool.json")).ok()?).ok()?;
    let pool = slots::Pool {
        root: parent.to_owned(),
        id: record["id"].as_str()?.to_owned(),
        size: u32::try_from(record["size"].as_u64()?).ok()?,
    };
    let current = pool.read(name).ok()?;
    pool.require_owned(root, &current).ok()?;
    Some(current)
}

fn owned(root: Option<&Path>, state: &ChangeState, current: Option<&slots::SlotState>) -> bool {
    let Some(root) = root else {
        return false;
    };
    match (&state.slot, current) {
        (Some(slot), Some(current)) => {
            slot.held()
                && slot.slot == current.name
                && fs::canonicalize(&slot.root).ok().as_deref() == root.parent()
                && fs::canonicalize(&slot.path).ok().as_deref() == Some(root)
                && current.phase == slots::Phase::Recorded
                && current.lease.as_ref().is_some_and(|lease| {
                    lease.token == slot.token
                        && lease.change_id.as_ref() == Some(&state.change_id)
                        && lease.branch.as_ref() == Some(&state.branch)
                })
        }
        (None, None) => {
            state.worktree_owner_token.is_none()
                || gitio::worktree_owner_matches(
                    root,
                    &state.change_id,
                    state.worktree_owner_token.as_deref(),
                )
        }
        _ => false,
    }
}

fn change_head(cwd: &Path, state: &ChangeState) -> Option<String> {
    if state.is_closed() {
        state.closed_head().map(str::to_owned)
    } else {
        gitio::branch_head(cwd, &state.branch).ok()
    }
    .filter(|h| gitio::is_full_object_id(h))
}

fn describe(
    ctx: &Ctx,
    store: &Store,
    states: &States,
    state: &ChangeState,
    agreed: bool,
    view: &mut View,
) {
    let cwd = &ctx.cwd;
    let claim = state.claim.as_ref().map(|held| {
        let timing = crate::state::claim_timing_at(held, chrono::Utc::now());
        let caller = (
            ctx.actor.trim(),
            ctx.harness.as_deref().unwrap_or("").trim(),
            ctx.session.as_deref().unwrap_or("").trim(),
        );
        let recorded = (
            held.owner.actor.as_str(),
            held.owner.harness.as_str(),
            held.owner.session.as_str(),
        );
        let known = |s: &str| !s.is_empty() && !crate::coordinate::is_placeholder(s);
        let owner = if ![caller.0, caller.1, caller.2].into_iter().all(known) {
            view.gap("caller-unknown");
            "unknown"
        } else if ![recorded.0, recorded.1, recorded.2].into_iter().all(known) {
            view.gap("owner-unknown");
            "unknown"
        } else if caller == recorded {
            "caller"
        } else {
            "other"
        };
        view.evidence.add(
            Fact::Claim,
            &(timing.active, timing.stale, timing.expired, &timing.stage),
        );
        json!({
            "owner": owner, "active": timing.active, "stale": timing.stale,
            "expired": timing.expired, "stage": timing.stage
        })
    });
    view.facts.insert("claim", json!(claim));
    let head = change_head(cwd, state);
    if head.is_none() {
        view.gap("head-unavailable");
    }
    view.facts.insert("head", json!(head));
    let snapshot = state.latest_patchset().map(|p| {
        let id =
            p.id.strip_prefix("ps-")
                .filter(|n| !n.is_empty() && n.len() <= 20 && n.bytes().all(|b| b.is_ascii_digit()))
                .map(|_| &p.id);
        let revision = gitio::is_full_object_id(&p.head).then_some(&p.head);
        if revision.is_none() || id.is_none() {
            view.gap("snapshot-reference-unavailable");
        }
        let claim = state.claim.as_ref().map(|c| &c.claim_id);
        json!({
            "id": id, "head": revision,
            "matches_head": head.as_ref().zip(revision).map(|(h,p)| h == p),
            "brief_version": p.brief_version,
            "claim_changed": p.claim_id.as_ref() != claim,
        })
    });
    if snapshot.is_none() {
        view.gap("no-snapshot");
    }
    view.facts.insert("snapshot", json!(snapshot));
    references(state, view);

    let report = match local_status(cwd, store, states, state, agreed, view) {
        Ok(report) => report,
        Err(_) => {
            view.gap("status-inaccessible");
            None
        }
    };
    let dirty = if agreed {
        match &report {
            Some((report, _)) => report.worktree_dirty,
            None => gitio::is_clean(cwd).ok().map(|clean| !clean),
        }
    } else {
        None
    };
    if agreed && dirty.is_none() {
        view.gap("edits-unknown");
    }
    view.facts.get_mut("checkout").expect("selected checkout")["dirty"] = json!(dirty);
    if let Some((report, projection)) = &report {
        view.journal = if state.is_closed() {
            "unchecked"
        } else if report.proof_check_error.is_some() {
            view.gap("journal-proof-unavailable");
            "inaccessible"
        } else if journal::resolve_dir(cwd).is_ok_and(|dir| dir.join("events.jsonl").is_file()) {
            "proof-checked"
        } else {
            view.gap("no-journal-log");
            "missing"
        };
        project_references(state, report, view);
        if matches!(projection, Projection::Routed) {
            project_status(report, view);
            return;
        }
    } else {
        view.gap("live-evidence-unknown");
    }
    view.facts.insert("status", Value::Null);
    let pending = store
        .provisional_intent(&state.change_id)
        .ok()
        .map(|i| i.is_some());
    if view.subject_only && pending.is_none() {
        view.gap("provisional-intent-inaccessible");
    }
    let mut recovery = json!({
        "holds": state.holds.len(), "landing_pending": state.pending_landing.is_some(),
        "provisional_pending": pending,
        "blocked_by_changes": commands::dependency_status(state, states).blocked,
    });
    if let Some((report, _)) = report {
        recovery["unproved_items"] = json!(unproved_count(&report));
    }
    view.facts.insert("recovery", recovery);
}

fn references(state: &ChangeState, view: &mut View) {
    let brief = state.latest_brief().map(|b| {
        json!({
            "version": state.briefs.len(), "event": event_id(&b.event_id),
            "plan": b.plan_ref.is_some() || b.plan_source.is_some(),
            "slice": b.plan_slice.as_ref().map(|_| "brief.plan_slice")
                .or_else(|| b.plan_source.as_ref().map(|_| "brief.plan_source.slice")),
            "required_probes": b.acceptance_probes.len(), "required_reads": b.must_read.len(),
        })
    });
    if brief.is_none() {
        view.gap("no-brief");
    }
    view.facts.insert("brief", json!(brief));
    use crate::model::KeptKind::*;
    view.rows(
        "kept",
        [Rejected, Constraint, Verified, Hypothesis]
            .into_iter()
            .flat_map(|kind| {
                state
                    .kept
                    .iter()
                    .rev()
                    .filter(move |k| k.kind == kind)
                    .map(|k| {
                        event_id(&k.event_id)
                            .map_or(Value::Null, |id| json!({"kind":k.kind,"event":id}))
                    })
            }),
    );
    if !view.subject_only {
        return;
    }
    // Subject-only reads skip journal joins: the source slot identifies the
    // exact record on local drill-down without putting filenames, paths,
    // titles or bodies into automatic context.
    let source = |file: &str, at: &str, index: usize| {
        let kind = source_kind(file);
        json!({"kind":kind,"at":at,"index":index})
    };
    view.rows(
        "sources",
        state
            .journal_ref
            .iter()
            .map(|file| source(file, "opening", 0))
            .chain(
                state
                    .latest_patchset()
                    .into_iter()
                    .flat_map(|p| p.journal_refs.iter().enumerate())
                    .map(|(i, r)| source(&r.file, "snapshot", i)),
            ),
    );
}

fn source_kind(file: &str) -> &'static str {
    match journal::parse_artifact_name(file)
        .map(|(_, _, kind)| kind)
        .as_deref()
    {
        Some("memory") => "memory",
        Some("handoff") => "handoff",
        Some("plan") => "plan",
        _ => "artifact",
    }
}

fn event_id(id: &str) -> Option<&str> {
    id.parse::<ulid::Ulid>().is_ok().then_some(id)
}

enum Projection {
    Routed,
    EvidenceOnly,
}

/// Use the status derivation on held inputs. A live report can execute a
/// declared environment probe, synthesize a merge tree, or discover foreign
/// partners. When those reads are unsafe, retain only replayable guard facts.
fn local_status(
    cwd: &Path,
    store: &Store,
    states: &States,
    state: &ChangeState,
    agreed: bool,
    view: &mut View,
) -> Result<Option<(status::StatusReport, Projection)>> {
    // Even a closed, unrelated change can carry a provisional merge.
    // Signature substitution independently needs global history.
    let evidence_only = view.subject_only
        && state.latest_patchset().is_some_and(|snapshot| {
            let rewritten = snapshot.head != snapshot.approved_head;
            if !state.is_closed() {
                view.gap("provisional-ancestry-unchecked");
            }
            if rewritten {
                view.gap("replay-substitution-unchecked");
            }
            !state.is_closed() || rewritten
        });
    let declarations = crate::declarations::for_change(cwd, state)?;
    let mut selected = Cow::Borrowed(state);
    if !agreed && state.worktree.is_some() {
        selected.to_mut().worktree = None;
    }
    let state = selected.as_ref();
    let head = gitio::branch_head(cwd, &state.branch).ok();
    let target = gitio::branch_head(cwd, &state.target_branch).ok();
    if let Some(target) = &target {
        view.evidence
            .add(Fact::Target, &(&state.target_branch, target));
    } else if view.evidence.enabled() {
        view.gap("target-unavailable");
    }
    let mut defer = false;
    if declarations
        .gates
        .required_for(&state.profile)
        .iter()
        .any(|(_, gate)| gate.environment.is_some())
    {
        view.gap("environment-probe-required");
        defer = true;
    }
    if !state.is_closed() {
        if let (Some(head), Some(target)) = (&head, &target) {
            if !gitio::is_ancestor(cwd, target, head)? && !gitio::is_ancestor(cwd, head, target)? {
                view.gap("merge-preview-required");
                defer = true;
            }
        }
        if !state.cross_repo_lands_with.is_empty() {
            view.gap("foreign-partners-unchecked");
            defer = true;
        }
    }
    let dependencies = commands::dependency_status(state, states);
    // Incoming edges populate only StatusReport.blocks, which startup
    // never publishes. Never export this private report to a wider caller.
    let blocks = if view.subject_only {
        Vec::new()
    } else {
        commands::changes_blocked_by(&state.change_id, states)
    };
    let fork = commands::fork::fork_slug_of_branch(&state.branch);
    if defer {
        selected
            .to_mut()
            .set_review_context(declarations.review_context);
        let replay = status::build_as_of(
            &selected,
            &declarations.gates,
            &declarations.policy,
            declarations.target_unreadable,
            dependencies,
            blocks,
            chrono::Utc::now(),
            None,
            fork,
        )?;
        guards(&replay, "recorded", view);
        return Ok(None);
    }
    let mut report = status::build(state, cwd, &declarations, dependencies, blocks, fork)?;
    guards(&report, "live", view);
    if evidence_only {
        return Ok(Some((report, Projection::EvidenceOnly)));
    }
    if !view.subject_only {
        report
            .require_provisional_replay(crate::provisional::obsolete_ancestry(cwd, state, states)?);
    }
    if state.cross_repo_lands_with.is_empty() {
        report.require_lands_with(commands::land::lands_with_report(state, states));
    }
    if !view.subject_only {
        report.require_replay_snapshot(crate::provisional::needs_replay_snapshot(
            cwd, store, state,
        )?);
    }
    report.select_mode(
        crate::integration::Mode::Authoritative,
        crate::replica::integration_refusal(store)?,
    );
    commands::provisional::attach_pending_transition(&mut report, cwd, store, &state.change_id)?;
    Ok(Some((report, Projection::Routed)))
}

fn guards(report: &status::StatusReport, basis: &str, view: &mut View) {
    let rounds = report.at_review_round_limit();
    let growth = report.closure.is_none() && report.scope_growth_tripped();
    let measured = report.latest_patchset.is_none() || report.scope_drift.is_some();
    if !measured && report.closure.is_none() {
        view.gap("scope-drift-unavailable");
    }
    let decisions = report.review_guards.as_ref();
    let project = |entry: &crate::review_guards::Entry| {
        json!({
            "state": entry.state, "event": entry.event_id.as_deref().and_then(event_id),
            "action": entry.action, "prerequisite": entry.prerequisite,
            "conflicting_history": entry.conflicting_history,
        })
    };
    if let Some(d) = decisions {
        view.evidence.add(Fact::GuardBasis, &d.basis);
    }
    let round = decisions.and_then(|d| d.round_limit.as_ref());
    let scope = decisions.and_then(|d| d.scope_growth.as_ref());
    let pending = (rounds && round.is_none_or(|e| e.state != "decided"))
        || (growth && scope.is_none_or(|e| e.state != "decided"));
    view.facts.insert("guards", json!({
        "basis": basis, "round_limit": rounds, "scope_growth": measured.then_some(growth),
        "completed": report.review_rounds_completed, "routing_limit": report.routing_review_rounds,
        "declared_limit": report.review_rounds,
        "decision": (rounds || growth).then_some(if pending { "lead-pending" } else { "lead-decided" }),
        "round_decision": round.map(project), "growth_decision": scope.map(project),
        "history_count": decisions.map_or(0, |d| d.history.len()),
        "unavailable": decisions.and_then(|d| d.unavailable)
    }));
}

fn unproved_count(report: &status::StatusReport) -> Option<usize> {
    report
        .proof_check_error
        .is_none()
        .then_some(report.unproved_items.len())
}

fn project_status(report: &status::StatusReport, view: &mut View) {
    // Action operands can be gate names, paths, branch names or arbitrary
    // rejection prose. Only the fixed action class is fit for this channel.
    let code = report.next_action.as_str();
    let action = if report.approval_rejection_reason.as_deref() == Some(code) {
        "approval-rejected"
    } else {
        match code {
            "none:closed"
            | "wait_for:blockers"
            | "repair_blockers:metadata"
            | "iterating:clear" => code,
            _ => code.split(':').next().unwrap_or_default(),
        }
    };
    view.facts.insert(
        "status",
        json!({
            "action": action, "blockers": report.blockers(), "holds": report.holds.len(),
            "landing_pending": report.pending_landing.is_some(),
            "provisional_pending": !report.unfinished_provisional_integrations.is_empty(),
            "target_head": report.observed_target_head, "needs_rebase": report.needs_rebase,
            "adopted_fork_markers": "unchecked",
            "brief_drift": report.brief.as_ref().and_then(|b| b.base_drift.as_ref()),
            "gates_required": report.gates.len(),
            "gates_green": report.gates.iter().filter(|g| g.green_at_head).count(),
            "unproved_items": unproved_count(report),
            "verdict": report.verdict.as_ref().map(|v| v.verdict),
            "contested": report.verdict_contested, "approval_at_head": report.has_valid_approval,
            "open_findings": report.blocker_summary.open_findings,
            "blocking_findings": report.open_blocking_findings.len(),
        }),
    );
}

fn project_references(state: &ChangeState, report: &status::StatusReport, view: &mut View) {
    view.evidence.report(report);
    view.rows("probes", report.probes.iter().enumerate().map(|(i,p)| {
        json!({
            "index": i, "brief_version": p.brief_version,
            "discriminating_at_snapshot": p.discriminating_at_head,
            "discriminating_at_head": report.current_head.as_ref().map(|h| h == &p.final_revision && p.discriminating_at_head),
            "undischargeable": p.undischargeable
        })
    }));
    let unresolved = report.findings.iter().filter(|f| {
        state.findings.get(&f.id).is_some_and(|finding| {
            status::finding_currently_open(finding, f.resolution_commit_status.as_ref())
        })
    });
    view.rows(
        "findings",
        unresolved.map(|f| {
            if f.id.strip_prefix('f').and_then(event_id).is_none() {
                return Value::Null;
            }
            json!({
                "id": f.id, "blocking": f.blocking, "severity": f.severity, "contested": f.contested
            })
        }),
    );
}
