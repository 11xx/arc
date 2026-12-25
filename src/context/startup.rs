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
    #[serde(skip)]
    default_branch: Option<String>,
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
            default_branch: None,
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
            "choose" => Cow::Borrowed("arc catchup --startup <CHANGE>"),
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
                Some(id) => Cow::Owned(format!("arc catchup  (or arc catchup --session {id})")),
                None => Cow::Borrowed("arc catchup"),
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
        render_choices(&self.choices, self.default_branch.as_deref(), &mut out);
        for key in [
            "comparison",
            "repo",
            "claim",
            "checkout",
            "head",
            "snapshot",
            "advisory_handoff",
            "unconsumed_handoffs",
            "child_changes",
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
            "latest_conclusion",
            "recent_landings",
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
                if key == "latest_conclusion" {
                    let file = value["file"].as_str().unwrap_or_default();
                    let ts = value["timestamp"].as_str();
                    let show = value["show"].as_str().unwrap_or_default();
                    match ts {
                        Some(ts) => {
                            let _ = writeln!(out, "latest_conclusion: {file} ({ts})  {show}");
                        }
                        None => {
                            let _ = writeln!(out, "latest_conclusion: {file}  {show}");
                        }
                    }
                    continue;
                }
                if key == "unconsumed_handoffs" {
                    let rows = value.as_array().into_iter().flatten();
                    let mut rendered = Vec::new();
                    for row in rows {
                        let file = row["file"].as_str().unwrap_or_default();
                        let matched = row["match"].as_str().unwrap_or_default();
                        let show = row["show"].as_str().unwrap_or_default();
                        rendered.push(format!("{file} [{matched}] ({show})"));
                    }
                    if !rendered.is_empty() {
                        let _ = writeln!(out, "unconsumed_handoffs: {}", rendered.join(", "));
                    }
                    continue;
                }
                if key == "child_changes" {
                    let rows = value.as_array().into_iter().flatten();
                    let items: Vec<&Value> = rows.collect();
                    if !items.is_empty() {
                        let _ = writeln!(out, "Child changes:");
                        for row in items {
                            render_choice_line(row, "  ", None, &mut out);
                        }
                    }
                    continue;
                }
                if key == "workbenches" {
                    if let Some(details) = self
                        .facts
                        .get("workbench_details")
                        .and_then(Value::as_array)
                        .filter(|arr| !arr.is_empty())
                    {
                        let rendered = details
                            .iter()
                            .map(|row| {
                                let name = row["name"].as_str().unwrap_or_default();
                                let mut meta = Vec::new();
                                if let Some(ts) = row["last_activity"].as_str() {
                                    meta.push(ts.to_owned());
                                }
                                if let Some(links) = row["links"].as_u64().filter(|n| *n > 0) {
                                    meta.push(format!("links={links}"));
                                }
                                if let Some(show) = row["show"].as_str() {
                                    meta.push(show.to_owned());
                                }
                                if meta.is_empty() {
                                    name.to_owned()
                                } else {
                                    format!("{name} ({})", meta.join("; "))
                                }
                            })
                            .collect::<Vec<_>>()
                            .join(", ");
                        if !rendered.is_empty() {
                            let _ = writeln!(out, "workbenches: {rendered}");
                        }
                        continue;
                    }
                }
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
                            if row["ready_to_retire"] == Value::Bool(true) {
                                if let Some(hint) = row["retire_hint"].as_str() {
                                    let _ = write!(out, "  ready to retire: {hint}");
                                }
                            }
                        } else {
                            let _ = write!(
                                out,
                                "  {file}  {}/{} confirmed complete",
                                row["complete"], row["total"]
                            );
                            if let Some(n) = row["series_count"].as_u64().filter(|n| *n > 1) {
                                let _ = write!(out, "  ({n} series)");
                            }
                            if let Some(n) = row["unknown"].as_u64().filter(|n| *n > 0) {
                                let _ = write!(out, "  {n} unchecked: arc progress {file}");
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
                "unconsumed_handoffs",
                "child_changes",
                "active_lanes",
                "workbenches",
                "recent_landings",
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
                if key == "workbenches" {
                    let empty = if let Some(details) = self
                        .facts
                        .get_mut("workbench_details")
                        .and_then(Value::as_array_mut)
                    {
                        details.pop();
                        details.is_empty()
                    } else {
                        false
                    };
                    if empty {
                        self.facts.remove("workbench_details");
                    }
                }
                *self.omitted.entry(key).or_default() += 1;
            } else if self.choices.pop().is_some() {
                *self.omitted.entry("choices").or_default() += 1;
            } else if self.facts.remove("recent_session").is_some() {
                *self.omitted.entry("recent_session").or_default() += 1;
            } else if self.facts.remove("latest_conclusion").is_some() {
                *self.omitted.entry("latest_conclusion").or_default() += 1;
            } else if self.facts.remove("repo").is_some() {
                *self.omitted.entry("repo").or_default() += 1;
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

fn render_choice_line(row: &Value, indent: &str, default_branch: Option<&str>, out: &mut String) {
    let id = row["change_id"].as_str().unwrap_or_default();
    let status = match (row["stage"].as_str(), row["has_patchset"].as_bool()) {
        (Some("opened"), _) | (_, Some(false)) => Some("no-patchset"),
        (Some(stage), _) => Some(stage),
        (None, _) => None,
    };
    let mut flags: Vec<String> = Vec::new();
    if row["branch_matches"] == Value::Bool(true) {
        flags.push("branch=true".to_owned());
    }
    if row["worktree_matches"] == Value::Bool(true) {
        flags.push("worktree=true".to_owned());
    }
    if row["lease_names_change"] == Value::Bool(true) {
        flags.push("lease=true".to_owned());
    }
    if let Some(target) = row["target_branch"]
        .as_str()
        .filter(|t| default_branch.is_some_and(|def| def != *t))
    {
        flags.push(format!("target={target}"));
    }
    if let Some(days) = row["age_days"].as_i64().filter(|d| *d > 0) {
        flags.push(format!("age={days}d"));
    }
    if let Some(drift) = row["drift"].as_u64().filter(|d| *d > 0) {
        flags.push(format!("drift=+{drift}"));
    }
    if row["stale"] == Value::Bool(true) {
        flags.push("stale=true".to_owned());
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

fn render_choices(choices: &[Value], default_branch: Option<&str>, out: &mut String) {
    if choices.is_empty() {
        return;
    }
    let has_series = choices.iter().any(|row| row["series"].as_str().is_some());
    if !has_series {
        for row in choices {
            render_choice_line(row, "  ", default_branch, out);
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
            render_choice_line(row, "  ", default_branch, out);
        }
    }
    let ungrouped: Vec<&Value> = choices
        .iter()
        .filter(|row| row["series"].as_str().is_none())
        .collect();
    if !ungrouped.is_empty() {
        let _ = writeln!(out, "ungrouped:");
        for row in ungrouped {
            render_choice_line(row, "  ", default_branch, out);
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
    if section == "recent_session"
        && key == "last_activity"
        && object.contains_key("last_journal_write")
    {
        return true;
    }
    if section == "exits" {
        let count_empty = |k: &str| object.get(k).is_none_or(|v| v.is_null() || is_zero(v));
        match key {
            "memories" => return count_empty("project_memories"),
            "operator_memories" => return count_empty("global_memories"),
            "debt" => return count_empty("review_debt"),
            "deferrals" => return count_empty("deferred_findings"),
            "intakes" => return count_empty("intake"),
            "fork_list" => return count_empty("forks"),
            "project_memories" | "global_memories" => return value.is_null() || is_zero(value),
            _ => {}
        }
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
        | (
            "exits",
            "active_claims" | "open_items" | "open_questions" | "active_lanes" | "review_debt"
            | "review_debt_high" | "deferred_findings" | "intake" | "forks" | "recent_landings",
        )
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
                let empty = States::new();
                let refs = activity::RefSnapshot::read(cwd, &[]);
                view.default_branch = refs.default_branch(&empty, None, cwd.join(".git").is_dir());
                let info = activity::exits(ctx, None, Some(&refs), None, view, &empty);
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
                    let info = activity::exits(ctx, Some(dir), None, None, view, &States::new());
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
    let is_primary = root.as_deref().is_some_and(|r| r.join(".git").is_dir());
    let Some(state) = selected else {
        // Order open candidate target branches by frequency so the dominant
        // target piggybacks on the single `for-each-ref` pass.
        let mut target_counts: BTreeMap<&str, usize> = BTreeMap::new();
        for s in &candidates {
            if !s.is_closed() {
                *target_counts.entry(s.target_branch.as_str()).or_default() += 1;
            }
        }
        let mut target_order: Vec<(&str, usize)> = target_counts.into_iter().collect();
        target_order.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        let needed_targets: Vec<&str> = target_order.into_iter().map(|(t, _)| t).collect();
        let refs = activity::RefSnapshot::read(cwd, &needed_targets);
        view.default_branch = refs.default_branch(&states, checkout.branch.as_deref(), is_primary);
        let exits_info = if !view.subject_only && arg.or(flag).is_none() {
            activity::exits(
                ctx,
                None,
                Some(&refs),
                checkout.branch.as_deref(),
                view,
                &states,
            )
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
        let now = chrono::Utc::now();
        for s in candidates {
            if view.choices.len() == 24 || ids::validate_id_component(&s.change_id).is_err() {
                *view.omitted.entry("choices").or_default() += 1;
                continue;
            }
            let (branch, path) = checkout.matches(s);
            let age_days = (now - s.opened_at).num_days().max(0);
            let drift = refs.drift_behind(s);
            let stale = activity::choice_is_stale(s, age_days, drift, now);
            let target_branch = activity::valid_branch_name(&s.target_branch);
            let mut row = json!({
                "change_id": s.change_id,
                "stage": choice_stage(s),
                "has_patchset": s.latest_patchset().is_some(),
                "branch_matches": branch,
                "worktree_matches": path,
                "lease_names_change": holder.map(|id| id == s.change_id),
                "age_days": age_days,
                "drift": drift,
                "target_branch": target_branch,
                "stale": stale,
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
        activity::change(
            ctx,
            &store,
            &states,
            state,
            checkout.branch.as_deref(),
            is_primary,
            view,
        );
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
    let open_prereq_heads = status::open_prerequisite_heads(cwd, state, states);
    let mut report = status::build_with_floor(
        state,
        cwd,
        &declarations,
        dependencies,
        blocks,
        fork,
        status::DangerFloor {
            open_prerequisite_heads: &open_prereq_heads,
            landing_earlier_heads: &[],
        },
    )?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ActorSource, Event, Payload, SCHEMA_VERSION};
    use chrono::{DateTime, Utc};

    fn ts(rfc3339: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(rfc3339)
            .unwrap()
            .with_timezone(&Utc)
    }

    fn jev(val: Value) -> journal::JournalEvent {
        serde_json::from_value(val).expect("valid journal event fixture")
    }

    fn opened_state(id: &str, branch: &str, target: &str, at: DateTime<Utc>) -> ChangeState {
        let payload: Payload = serde_json::from_value(json!({
            "event_type": "change-opened",
            "slug": id,
            "title": "CANARY private title",
            "profile": "local",
            "target_branch": target,
            "branch": branch,
            "base": "0000000000000000000000000000000000000001",
        }))
        .expect("valid change-opened payload");
        let event = Event {
            schema_version: SCHEMA_VERSION,
            event_id: ids::new_event_id().unwrap(),
            repository_id: "repo-1".into(),
            change_id: id.into(),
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
            created_at: at,
            payload,
        };
        crate::state::reduce(&[event]).expect("reduce opened state")
    }

    fn assert_no_t3_markers(text: &str) {
        for forbidden in [
            "t3_delegates",
            "t3-projection",
            "t3-thread://",
            "tapes exchange",
            "thread_id",
        ] {
            assert!(
                !text.contains(forbidden),
                "unexpected T3 marker `{forbidden}` in startup output:\n{text}"
            );
        }
    }

    #[test]
    fn startup_series_ready_to_retire_and_deduped_retirements() {
        let now = ts("2026-12-25T07:00:00Z");
        let c_shared = "20261225T050000Z-wave-one-conclusion.md";
        let c_other = "20261225T040000Z-wave-zero-conclusion.md";
        let mut events = vec![
            // Active completed series (open == 0 -> ready_to_retire)
            jev(json!({
                "schema": "journal-events/2",
                "ts": "2026-12-25T01:00:00Z",
                "topic": "done-track",
                "event": "note",
                "file": "20261225T010000Z-done-track-progress.md",
                "title": "CANARY done track"
            })),
            jev(json!({
                "schema": "journal-events/2",
                "ts": "2026-12-25T01:01:00Z",
                "topic": "done-track",
                "event": "item-added",
                "file": "20261225T010000Z-done-track-progress.md",
                "item": "i1",
                "title": "CANARY done item"
            })),
            jev(json!({
                "schema": "journal-events/2",
                "ts": "2026-12-25T01:02:00Z",
                "topic": "done-track",
                "event": "item-done",
                "file": "20261225T010000Z-done-track-progress.md",
                "item": "i1"
            })),
            // Active incomplete series (open == 1 -> no ready_to_retire)
            jev(json!({
                "schema": "journal-events/2",
                "ts": "2026-12-25T02:00:00Z",
                "topic": "live-track",
                "event": "note",
                "file": "20261225T020000Z-live-track-progress.md",
                "title": "CANARY live track"
            })),
            jev(json!({
                "schema": "journal-events/2",
                "ts": "2026-12-25T02:01:00Z",
                "topic": "live-track",
                "event": "item-added",
                "file": "20261225T020000Z-live-track-progress.md",
                "item": "i1",
                "title": "CANARY live item"
            })),
        ];
        // Four retired series sharing one conclusion + one older distinct conclusion.
        for (i, (topic, concl, ret_ts)) in [
            ("ret-a", c_shared, "2026-12-25T05:04:00Z"),
            ("ret-b", c_shared, "2026-12-25T05:03:00Z"),
            ("ret-c", c_shared, "2026-12-25T05:02:00Z"),
            ("ret-d", c_shared, "2026-12-25T05:01:00Z"),
            ("ret-e", c_other, "2026-12-25T04:01:00Z"),
        ]
        .into_iter()
        .enumerate()
        {
            let file = format!("20261225T030{i}00Z-{topic}-progress.md");
            events.push(jev(json!({
                "schema": "journal-events/2",
                "ts": format!("2026-12-25T03:0{i}:00Z"),
                "topic": topic,
                "event": "note",
                "file": file,
                "title": "CANARY retired"
            })));
            events.push(jev(json!({
                "schema": "journal-events/2",
                "ts": ret_ts,
                "topic": topic,
                "event": "consumed",
                "file": file,
                "outcome": "superseded",
                "decision": concl,
                "decision_kind": "conclusion"
            })));
        }

        let mut view = View::new(ExecutionRole::Lead, false);
        let (active_count, _) = activity::test_series_rows(events, &States::new(), &mut view, now);
        assert_eq!(active_count, 2);

        let series = view.facts["series"].as_array().unwrap();
        assert_eq!(series.len(), 2);
        assert_eq!(series[0]["open"], 1);
        assert!(series[0].get("ready_to_retire").is_none());
        assert_eq!(series[1]["open"], 0);
        assert_eq!(series[1]["ready_to_retire"], true);
        assert_eq!(series[1]["retire_hint"], "arc progress retire done-track");

        let retired = view.facts["recent_retirements"].as_array().unwrap();
        assert_eq!(retired.len(), 2, "{retired:?}");
        assert_eq!(retired[0]["conclusion"], c_shared);
        assert_eq!(retired[0]["series_count"], 4);
        assert_eq!(retired[1]["conclusion"], c_other);
        assert!(retired[1].get("series_count").is_none());

        let text = view.render(false);
        assert!(text.contains("ready to retire: arc progress retire done-track"));
        assert!(text.contains("(4 series)"));
        assert!(!text.contains("CANARY"));
        for line in text.lines() {
            assert_eq!(line, line.trim_end(), "trailing ws: {line:?}");
        }
    }

    #[test]
    fn startup_planning_signals_latest_conclusion_handoff_priority_and_last_journal_write() {
        let now = ts("2026-12-25T07:00:00Z");
        let events = vec![
            jev(json!({
                "schema": "journal-events/2",
                "ts": "2026-12-25T01:00:00Z",
                "topic": "early-handoff",
                "event": "note",
                "file": "20261225T010000Z-early-handoff-handoff.md",
                "harness": "codex",
                "session": "sess-001"
            })),
            jev(json!({
                "schema": "journal-events/2",
                "ts": "2026-12-25T02:00:00Z",
                "topic": "newer-todo",
                "event": "note",
                "file": "20261225T020000Z-newer-todo-todo.md",
                "harness": "codex",
                "session": "sess-001"
            })),
            jev(json!({
                "schema": "journal-events/2",
                "ts": "2026-12-25T03:00:00Z",
                "topic": "shipped",
                "event": "note",
                "file": "20261225T030000Z-shipped-conclusion.md",
                "harness": "codex",
                "session": "sess-001"
            })),
            jev(json!({
                "schema": "journal-events/2",
                "ts": "2026-12-25T03:30:00Z",
                "topic": "fact-a",
                "event": "note",
                "file": "20261225T033000Z-fact-a-memory.md"
            })),
            jev(json!({
                "schema": "journal-events/2",
                "ts": "2026-12-25T03:40:00Z",
                "topic": "fact-b",
                "event": "note",
                "file": "20261225T034000Z-fact-b-memory.md"
            })),
            jev(json!({
                "schema": "journal-events/2",
                "ts": "2026-12-25T03:45:00Z",
                "topic": "fact-b",
                "event": "consumed",
                "file": "20261225T034000Z-fact-b-memory.md",
                "outcome": "done"
            })),
        ];

        assert_eq!(activity::active_memory_count(&events), 1);

        let mut view = View::new(ExecutionRole::Lead, false);
        let planning = activity::test_planning_signals(events, &mut view, now);
        assert_eq!(planning.open_items, 2);
        assert!(planning.recent_session_ts.is_some());

        // Unconsumed handoff sorts ahead of newer todo.
        let open_items = view.facts["open_items"].as_array().unwrap();
        assert_eq!(open_items[0]["kind"], "handoff");
        assert_eq!(
            open_items[0]["file"],
            "20261225T010000Z-early-handoff-handoff.md"
        );
        assert_eq!(open_items[1]["kind"], "todo");

        // Latest conclusion pointer.
        assert_eq!(
            view.facts["latest_conclusion"]["file"],
            "20261225T030000Z-shipped-conclusion.md"
        );
        assert_eq!(
            view.facts["latest_conclusion"]["show"],
            "arc journal show 20261225T030000Z-shipped-conclusion.md"
        );
        assert_eq!(
            view.facts["latest_conclusion"]["timestamp"],
            "2026-12-25T03:00:00Z"
        );

        // Explicit last_journal_write label on recent_session.
        assert_eq!(
            view.facts["recent_session"]["last_journal_write"],
            "2026-12-25T03:00:00Z"
        );
        let text = view.render(false);
        assert!(
            text.contains("last journal write=2026-12-25T03:00:00Z"),
            "{text}"
        );
        assert!(!text.contains("last activity="), "{text}");
        assert!(
            text.contains("latest_conclusion: 20261225T030000Z-shipped-conclusion.md"),
            "{text}"
        );
    }

    #[test]
    fn startup_open_workbenches_event_only_links_and_show_hint() {
        let now = ts("2026-12-25T07:00:00Z");
        let events = vec![
            jev(json!({
                "schema": "journal-events/2",
                "ts": "2026-12-25T01:00:00Z",
                "topic": "bench-a",
                "event": "workbench-opened",
                "workbench": "bench-a-20261225",
                "purpose": "CANARY private purpose"
            })),
            jev(json!({
                "schema": "journal-events/2",
                "ts": "2026-12-25T02:00:00Z",
                "topic": "bench-a",
                "event": "workbench-linked",
                "workbench": "bench-a-20261225",
                "changes": ["chg-1"]
            })),
            jev(json!({
                "schema": "journal-events/2",
                "ts": "2026-12-25T03:00:00Z",
                "topic": "bench-a",
                "event": "workbench-linked",
                "workbench": "bench-a-20261225",
                "artifacts": ["20261225T010000Z-note-plan.md"]
            })),
        ];

        let mut view = View::new(ExecutionRole::Lead, false);
        let count = activity::test_emit_workbenches(events, &mut view, now);
        assert_eq!(count, 1);
        assert_eq!(view.facts["workbenches"], json!(["bench-a-20261225"]));
        let details = view.facts["workbench_details"].as_array().unwrap();
        assert_eq!(details.len(), 1);
        assert_eq!(details[0]["name"], "bench-a-20261225");
        assert_eq!(details[0]["last_activity"], "2026-12-25T03:00:00Z");
        assert_eq!(details[0]["links"], 2);
        assert_eq!(
            details[0]["show"],
            "arc journal workbench show bench-a-20261225"
        );
        assert!(!details[0].to_string().contains("CANARY"));
    }

    #[test]
    fn startup_workbench_details_stays_lockstep_with_workbenches_on_oversize_and_eviction() {
        let now = ts("2026-12-25T07:00:00Z");
        let mut events = Vec::new();
        // Oversize workbench (> 96 bytes) as the newest event must be omitted from
        // both `workbenches` and `workbench_details` without desyncing indices.
        events.push(jev(json!({
            "schema": "journal-events/2",
            "ts": "2026-12-25T06:59:00Z",
            "topic": "wb-over",
            "event": "workbench-opened",
            "workbench": format!("wb-over-{}", "x".repeat(95)),
            "purpose": "CANARY oversize"
        })));
        for i in 0..14 {
            events.push(jev(json!({
                "schema": "journal-events/2",
                "ts": format!("2026-12-25T05:{i:02}:00Z"),
                "topic": format!("wb-{i:02}"),
                "event": "workbench-opened",
                "workbench": format!("wb-{i:02}-{}", "w".repeat(30)),
                "purpose": "CANARY purpose"
            })));
        }

        let mut view = View::new(ExecutionRole::Lead, false);
        view.selection = "no-match";
        view.safe_read = "planning";
        view.journal = "local";
        let count = activity::test_emit_workbenches(events.clone(), &mut view, now);
        assert_eq!(count, 15);
        assert_eq!(view.omitted.get("workbenches"), Some(&3));
        assert!(!view.omitted.contains_key("workbench_details"));
        let wbs = view.facts["workbenches"].as_array().unwrap();
        let details = view.facts["workbench_details"].as_array().unwrap();
        assert_eq!(wbs.len(), 12);
        assert_eq!(details.len(), 12);
        for (name, detail) in wbs.iter().zip(details.iter()) {
            assert_eq!(name, &detail["name"]);
            assert!(!name.as_str().unwrap().contains("wb-over-"));
        }

        // Now force eviction via `View::bounded` by padding other facts so
        // `workbenches` must pop items; `workbench_details` must pop in lockstep.
        let make_pressured = || {
            let mut v = View::new(ExecutionRole::Lead, false);
            v.selection = "no-match";
            v.safe_read = "choose";
            v.journal = "local";
            activity::test_emit_workbenches(events.clone(), &mut v, now);
            for i in 0..24 {
                v.choices.push(json!({
                    "change_id": format!("chg-{i:02}-{}", "c".repeat(48)),
                    "stage": "snapshotted",
                    "has_patchset": true,
                    "age_days": 4,
                    "drift": 2,
                    "target_branch": "master",
                    "stale": false
                }));
            }
            v
        };

        let bounded_json = make_pressured().bounded(true);
        assert!(bounded_json.len() < LIMIT);
        let parsed: Value = serde_json::from_str(&bounded_json).unwrap();
        assert!(parsed["omitted"].get("workbench_details").is_none());
        let b_wbs = parsed["workbenches"].as_array().unwrap();
        let b_details = parsed
            .get("workbench_details")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        assert_eq!(b_wbs.len(), b_details.len(), "{parsed}");
        for (name, detail) in b_wbs.iter().zip(b_details.iter()) {
            assert_eq!(name, &detail["name"]);
        }

        let bounded_text = make_pressured().bounded(false);
        assert!(bounded_text.len() < LIMIT);
        assert!(!bounded_text.contains("Omitted workbench_details:"));
    }

    #[test]
    fn startup_ref_snapshot_parses_upstream_track_forks_and_drift() {
        assert_eq!(activity::parse_upstream_track("", ""), None);
        assert_eq!(
            activity::parse_upstream_track("refs/remotes/origin/master", "gone"),
            None
        );
        assert_eq!(
            activity::parse_upstream_track("refs/remotes/origin/master", ""),
            Some((0, 0))
        );
        assert_eq!(
            activity::parse_upstream_track("refs/remotes/origin/master", "ahead 5"),
            Some((5, 0))
        );
        assert_eq!(
            activity::parse_upstream_track("refs/remotes/origin/master", "behind 3"),
            Some((0, 3))
        );
        assert_eq!(
            activity::parse_upstream_track("refs/remotes/origin/master", "ahead 2, behind 3"),
            Some((2, 3))
        );
        assert_eq!(
            activity::parse_upstream_track("refs/remotes/origin/master", "unexpected"),
            None
        );

        assert_eq!(activity::parse_ahead_behind("1 0"), Some((1, 0)));
        assert_eq!(activity::parse_ahead_behind("4 192"), Some((4, 192)));
        assert_eq!(activity::parse_ahead_behind("1 2 3"), None);
        assert_eq!(activity::parse_ahead_behind("bad"), None);

        let raw = concat!(
            "refs/heads/master\0aaaa\0\0refs/remotes/origin/master\0ahead 2, behind 1\00 0\n",
            "refs/heads/arc/child-1\0bbbb\0\0\0\03 7\n",
            "refs/heads/fork/exp\0cccc\0\0\0\01 4\n",
            "refs/remotes/origin/HEAD\0dddd\0origin/master\0\0\00 2\n"
        );
        let snap = activity::RefSnapshot::parse(raw, Some("master"));
        assert_eq!(snap.origin_head.as_deref(), Some("master"));
        assert!(snap.branches.contains_key("fork/exp"));

        let now = ts("2026-12-25T07:00:00Z");
        let ch = opened_state("child-1", "arc/child-1", "master", now);
        let mut states = States::new();
        states.insert(ch.change_id.clone(), ch.clone());

        assert_eq!(
            snap.default_branch(&states, Some("arc/child-1"), false)
                .as_deref(),
            Some("master")
        );
        assert_eq!(
            snap.repo_upstream_state(Some("master"), Some("arc/child-1")),
            Some(json!({
                "branch": "master",
                "upstream_ahead": 2,
                "upstream_behind": 1,
            }))
        );
        // Field 2 of `ahead-behind:refs/heads/master` (`3 7`) is behind-count = 7.
        assert_eq!(snap.drift_behind(&ch), Some(7));
    }

    #[test]
    fn startup_checkout_child_changes_and_unconsumed_handoffs_zero_t3() {
        let now = ts("2026-12-25T07:00:00Z");
        let parent = opened_state("parent-1", "arc/integration-branch", "master", now);
        let child = opened_state(
            "child-1",
            "arc/child-1",
            "arc/integration-branch",
            now - chrono::Duration::days(3),
        );
        let sibling = opened_state("sibling-1", "arc/sibling-1", "master", now);
        let mut states = States::new();
        states.insert(parent.change_id.clone(), parent.clone());
        states.insert(child.change_id.clone(), child);
        states.insert(sibling.change_id.clone(), sibling);

        let refs = activity::RefSnapshot::parse(
            "refs/heads/arc/child-1\0bbbb\0\0\0\x001 4\n",
            Some("arc/integration-branch"),
        );
        let children = activity::collect_child_changes(&refs, &states, &parent, now);
        assert_eq!(children.len(), 1);
        assert_eq!(children[0]["change_id"], "child-1");
        assert_eq!(children[0]["age_days"], 3);
        assert_eq!(children[0]["drift"], 4);

        let events = vec![
            jev(json!({
                "schema": "journal-events/2",
                "ts": "2026-12-25T04:00:00Z",
                "topic": "linked-ho",
                "event": "note",
                "file": "20261225T040000Z-linked-ho-handoff.md",
                "session_link": "t3-thread://v2/env-1/t3-forbidden-id",
                "handoff_link": {
                    "repository_id": "repo-1",
                    "change_id": "parent-1",
                    "observed_head": null
                }
            })),
            jev(json!({
                "schema": "journal-events/2",
                "ts": "2026-12-25T05:00:00Z",
                "topic": "sess-ho",
                "event": "note",
                "file": "20261225T050000Z-sess-ho-handoff.md",
                "harness": "codex",
                "session": "sess-native-1",
                "session_link": "t3-thread://v2/env-1/t3-forbidden-id"
            })),
            jev(json!({
                "schema": "journal-events/2",
                "ts": "2026-12-25T06:00:00Z",
                "topic": "done-ho",
                "event": "note",
                "file": "20261225T060000Z-done-ho-handoff.md",
                "harness": "codex",
                "session": "sess-native-1"
            })),
            jev(json!({
                "schema": "journal-events/2",
                "ts": "2026-12-25T06:01:00Z",
                "topic": "done-ho",
                "event": "consumed",
                "file": "20261225T060000Z-done-ho-handoff.md",
                "outcome": "done"
            })),
        ];
        let handoffs = activity::collect_unconsumed_handoffs(
            &events,
            "repo-1",
            "parent-1",
            Some("codex"),
            Some("sess-native-1"),
        );
        assert_eq!(handoffs.len(), 2, "{handoffs:?}");
        assert_eq!(handoffs[0]["file"], "20261225T050000Z-sess-ho-handoff.md");
        assert_eq!(handoffs[0]["match"], "session");
        assert_eq!(handoffs[1]["file"], "20261225T040000Z-linked-ho-handoff.md");
        assert_eq!(handoffs[1]["match"], "change");

        let mut view = View::new(ExecutionRole::Lead, false);
        view.selection = "checkout";
        view.change_id = Some("parent-1".into());
        view.facts.insert("child_changes", Value::Array(children));
        view.facts
            .insert("unconsumed_handoffs", Value::Array(handoffs));
        let rendered_json = view.render(true);
        let rendered_text = view.render(false);
        assert_no_t3_markers(&rendered_json);
        assert_no_t3_markers(&rendered_text);
        assert!(!rendered_json.contains("t3-forbidden-id"));
        assert!(!rendered_text.contains("t3-forbidden-id"));
    }

    #[test]
    fn startup_view_bounded_evicts_new_sections_within_8192_bytes() {
        let make_heavy_view = || {
            let mut view = View::new(ExecutionRole::Lead, false);
            view.selection = "no-match";
            view.safe_read = "choose";
            view.journal = "local";
            view.facts.insert(
                "repo",
                json!({"branch": "master", "upstream_ahead": 2, "upstream_behind": 1}),
            );
            view.facts.insert(
                "latest_conclusion",
                json!({
                    "file": "20261225T060000Z-big-wave-conclusion.md",
                    "timestamp": "2026-12-25T06:00:00Z",
                    "show": "arc journal show 20261225T060000Z-big-wave-conclusion.md"
                }),
            );
            view.facts.insert(
                "unconsumed_handoffs",
                Value::Array(
                    (0..20)
                        .map(|i| {
                            let f = format!("20261225T05{i:02}00Z-handoff-item-{i:02}-handoff.md");
                            json!({
                                "file": f,
                                "match": "change",
                                "show": format!("arc journal show {f}")
                            })
                        })
                        .collect(),
                ),
            );
            view.facts.insert(
                "child_changes",
                Value::Array(
                    (0..25)
                        .map(|i| {
                            json!({
                                "change_id": format!("child-change-{i:02}-{}", "a".repeat(32)),
                                "stage": "snapshotted",
                                "has_patchset": true,
                                "age_days": 5,
                                "drift": 2,
                                "stale": false
                            })
                        })
                        .collect(),
                ),
            );
            view.facts.insert(
                "workbench_details",
                Value::Array(
                    (0..25)
                        .map(|i| {
                            let name = format!("workbench-{i:02}-{}", "w".repeat(30));
                            json!({
                                "name": name,
                                "last_activity": "2026-12-25T06:00:00Z",
                                "links": 3,
                                "show": format!("arc journal workbench show {name}")
                            })
                        })
                        .collect(),
                ),
            );
            view.facts.insert(
                "workbenches",
                Value::Array(
                    (0..25)
                        .map(|i| json!(format!("workbench-{i:02}-{}", "w".repeat(30))))
                        .collect(),
                ),
            );
            view.facts.insert(
                "recent_landings",
                Value::Array(
                    (0..25)
                        .map(|i| json!(format!("landed-change-{i:02}-{}", "z".repeat(30))))
                        .collect(),
                ),
            );
            view.facts.insert(
                "exits",
                json!({
                    "open_changes": 0,
                    "active_claims": 0,
                    "project_memories": 2,
                    "global_memories": 3,
                    "review_debt": 4,
                    "review_debt_high": 1,
                    "deferred_findings": 2,
                    "intake": 1,
                    "forks": 1,
                    "recent_landings": 25,
                    "memories": "journal list --kind memory --active",
                    "operator_memories": "journal --global list --kind memory --active",
                    "debt": "list --debt",
                    "deferrals": "catchup",
                    "intakes": "catchup",
                    "fork_list": "fork list",
                }),
            );
            view
        };

        let bounded_json = make_heavy_view().bounded(true);
        assert!(
            bounded_json.len() < LIMIT,
            "JSON exceeded {LIMIT}: {}",
            bounded_json.len()
        );
        let parsed: Value = serde_json::from_str(&bounded_json).expect("valid JSON");
        assert_eq!(parsed["schema"], SCHEMA);
        assert_eq!(parsed["incomplete"], true);
        assert_no_t3_markers(&bounded_json);

        let bounded_text = make_heavy_view().bounded(false);
        assert!(
            bounded_text.len() < LIMIT,
            "text exceeded {LIMIT}: {}",
            bounded_text.len()
        );
        assert_no_t3_markers(&bounded_text);
        for line in bounded_text.lines() {
            assert_eq!(line, line.trim_end(), "trailing ws: {line:?}");
        }
    }

    #[test]
    fn startup_branch_name_validation_rejects_urls_and_prose() {
        assert_eq!(activity::valid_branch_name("master"), Some("master"));
        assert_eq!(
            activity::valid_branch_name("arc/capture-engine"),
            Some("arc/capture-engine")
        );
        assert_eq!(
            activity::valid_branch_name("feat/v1.2_a"),
            Some("feat/v1.2_a")
        );
        assert!(activity::valid_branch_name("").is_none());
        assert!(activity::valid_branch_name("t3-thread://v2/env/id").is_none());
        assert!(activity::valid_branch_name("branch with spaces").is_none());
        assert!(activity::valid_branch_name("../escape").is_none());
        assert!(activity::valid_branch_name(&"a".repeat(97)).is_none());
    }
}
