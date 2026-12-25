//! Workspace report classification (`arc-workspace-report/3`).
//!
//! Pure function of one backlog observation, an optional previous report,
//! the recorded fate of each artifact that left the backlog since that report,
//! and per-project ledger facts keyed by unique `journal_dir`.

#[cfg(test)]
use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

pub(crate) const SCHEMA: &str = "arc-workspace-report/3";

/// A decision question open longer than this is flagged `stale-question`.
pub(crate) const STALE_QUESTION_DAYS: u64 = 7;
/// A handoff unresolved longer than this is flagged `stale-handoff`.
pub(crate) const STALE_HANDOFF_DAYS: u64 = 14;
/// A change open longer than this without a patchset is flagged
/// `stale-no-patchset`.
pub(crate) const STALE_NO_PATCHSET_DAYS: u64 = 7;

/// Every attention rule the report emits. Each variant's doc line is the
/// rule's entry in `arc workspace report --help`, and its kebab-case name
/// is the `rule` value in the report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Rule {
    /// A delivered artifact: every promotion closed, one integrated, and
    /// nothing consumed it
    DeliveredUnconsumed,
    /// A decision question open longer than 7 days
    StaleQuestion,
    /// A handoff unresolved longer than 14 days
    StaleHandoff,
    /// A claim that lapsed and can be reclaimed
    StaleClaim,
    /// A change open longer than 7 days with no patchset
    StaleNoPatchset,
    /// Two or more open changes whose in-force briefs share a plan and
    /// slice, or a body digest
    SharedPlanSlice,
    /// A closed change whose separate worktree is still on disk
    WorktreeOutlivesChange,
    /// Review owed in a project rose since the previous report
    DebtGrew,
    /// A component read failed; the collection is partial
    CollectionFailed,
    /// A registered project whose anchor is gone and whose registration
    /// is not retired
    UnreachableAnchor,
    /// Registered journals whose temporary or scratch anchors are gone,
    /// folded into one fact; `arc workspace retire` retires each
    UnreachableScratch,
    /// A promoted candidate whose sibling registrations, answering the
    /// same brief version, nobody has judged
    CandidatesUnjudged,
    /// An open workbench with no recorded act and no file in it changed
    /// for longer than 14 days
    StaleWorkbench,
}

impl Rule {
    pub(crate) fn name(self) -> String {
        clap::ValueEnum::to_possible_value(&self)
            .map(|value| value.get_name().to_string())
            .unwrap_or_default()
    }
}

impl std::fmt::Display for Rule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.name())
    }
}

impl PartialEq<&str> for Rule {
    fn eq(&self, other: &&str) -> bool {
        self.name() == *other
    }
}

/// The attention rules as `arc workspace report --help` lists them, one
/// line each.
pub(crate) fn rules_help() -> String {
    let rules: Vec<_> = <Rule as clap::ValueEnum>::value_variants()
        .iter()
        .filter_map(clap::ValueEnum::to_possible_value)
        .collect();
    let width = rules
        .iter()
        .map(|rule| rule.get_name().len())
        .max()
        .unwrap_or(0);
    let mut help = String::from("Attention rules:\n");
    for rule in rules {
        let line = rule.get_help().map(ToString::to_string).unwrap_or_default();
        help.push_str(&format!("  {:width$}  {line}\n", rule.get_name()));
    }
    help
}

/// What one project's ledger says that the backlog observation does not:
/// how long each open change has been open, what its in-force brief
/// answers, and which closed changes still have their worktree on disk.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct LedgerFacts {
    pub provisional_integrations: Vec<Value>,
    pub unfinished_provisional_integrations: Vec<Value>,
    /// Open change id -> (title, whole days open at the observation).
    pub open: BTreeMap<String, (String, u64)>,
    /// Open change id -> the keys of its in-force brief, for each open
    /// change that has one.
    pub open_briefs: BTreeMap<String, BriefKeys>,
    /// (change id, worktree path) for each closed change whose recorded
    /// worktree still exists.
    pub closed_worktrees: Vec<(String, String)>,
    /// (destination change, promoted candidate, unjudged siblings) for
    /// each promoted candidate with a sibling nobody has judged.
    pub unjudged_siblings: Vec<(String, String, Vec<String>)>,
}

/// What identifies the brief a change answers: its plan file and slice
/// when both are recorded, and the `sha256:` digest of its body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BriefKeys {
    pub plan: Option<(String, String)>,
    pub digest: String,
}

/// Scaffold headings arc prepends to artifacts. A row titled by one of them
/// names the template, not the artifact, so the topic titles it instead.
const SCAFFOLD_HEADINGS: &[&str] = &[
    "How to append a position",
    "Positions",
    "How it resolves",
    "Questions only a person settles",
    "The question",
];

/// Where an artifact that left the backlog went, as the journal records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Fate {
    /// `present`, `terminal`, `archived`, or `superseded`, as
    /// `workspace inventory` explains it, or `relocated` for an artifact
    /// moved out of its journal.
    pub explanation: String,
    /// `hot` or `archived`.
    pub storage: String,
    pub resolution: Option<String>,
    pub superseded_by: Option<String>,
}

#[derive(Debug, Serialize)]
pub(crate) struct Report {
    schema: &'static str,
    pub(super) observation: Value,
    scope: Value,
    collection: Value,
    /// The compared report's `observation.finished_at`, or null.
    previous: Option<String>,
    tallies: BTreeMap<&'static str, Tally>,
    sections: Sections,
    attention: Vec<Attention>,
    projects: Vec<ProjectSummary>,
    /// Retired registrations in scope, present only under `--retired`.
    #[serde(skip_serializing_if = "Option::is_none")]
    retired: Option<Value>,
}

#[derive(Debug, Serialize, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Tally {
    value: u64,
    previous: Option<u64>,
}

#[derive(Debug, Serialize, Default)]
struct Sections {
    provisional_integrations: Vec<Value>,
    unfinished_provisional_integrations: Vec<Value>,
    needs_person: Vec<QuestionRow>,
    needs_agent: Vec<QuestionRow>,
    in_flight: Vec<ChangeRow>,
    review_owed: Vec<DebtRow>,
    deferred: Vec<DeferredRow>,
    work: Vec<Row>,
    proposals: Vec<Row>,
    parked: Vec<Row>,
    workbenches: Vec<WorkbenchRow>,
    departed_since_previous: Vec<DepartedRow>,
}

/// One open workbench: working material in progress.
#[derive(Debug, Serialize)]
struct WorkbenchRow {
    project: String,
    name: String,
    purpose: String,
    /// Lower bounds when `size_partial`; null when it could not be
    /// measured.
    files: Option<u64>,
    bytes: Option<u64>,
    size_partial: bool,
    age_days: Option<u64>,
    last_activity: Option<String>,
    /// Null when the walk did not see all of it.
    stale: Option<bool>,
    path: String,
}

/// One journal artifact, in whichever section its status places it.
#[derive(Debug, Serialize, Clone, PartialEq)]
pub(crate) struct Row {
    project: String,
    file: String,
    topic: String,
    kind: String,
    title: String,
    filed_at: Option<String>,
    age_days: Option<u64>,
    status: &'static str,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    flags: Vec<Rule>,
    #[serde(skip_serializing_if = "Option::is_none")]
    claimed_by: Option<String>,
    new_since_previous: Option<bool>,
    path: String,
}

#[derive(Debug, Serialize)]
struct QuestionRow {
    project: String,
    file: String,
    question: String,
    text: String,
    placement: String,
    asked_at: Option<String>,
    age_days: Option<u64>,
    options: Vec<Value>,
    delivery: Option<String>,
    settle_by: String,
}

#[derive(Debug, Serialize)]
struct ChangeRow {
    project: String,
    change_id: String,
    title: String,
    /// Every inbox predicate that holds, plus `no-patchset` when applicable.
    buckets: Vec<String>,
    next_actors: Vec<String>,
    /// Whole days since the change opened, when its ledger was read.
    age_days: Option<u64>,
}

#[derive(Debug, Serialize)]
struct DebtRow {
    #[serde(skip)]
    priority: crate::inbox::DebtPriority,
    project: String,
    change_id: String,
    title: String,
    kind: String,
    importance: String,
    importance_source: String,
    reason: String,
    patchset_id: Option<String>,
    declared_at: String,
    declared_by: String,
    age_days: Option<u64>,
    implementer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model_recorded: Option<bool>,
    #[serde(skip)]
    implementer_harness: Option<String>,
    #[serde(skip)]
    implementer_model: Option<String>,
    #[serde(skip)]
    implementer_session: Option<String>,
}

#[derive(Debug, Serialize)]
struct DeferredRow {
    project: String,
    id: String,
    summary: String,
    subject: String,
    why: String,
}

#[derive(Debug, Serialize, PartialEq)]
struct DepartedRow {
    project: String,
    file: String,
    kind: String,
    title: String,
    /// `consumed`, `archived`, `superseded`, `relocated`, `unobserved`,
    /// or `unknown`. Never inferred from absence alone.
    reason: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    outcome: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    superseded_by: Option<String>,
}

#[derive(Debug, Serialize, PartialEq)]
pub(crate) struct Attention {
    rule: Rule,
    project: String,
    subject: String,
    evidence: String,
}

#[derive(Debug, Serialize)]
struct ProjectSummary {
    #[serde(skip_serializing_if = "Option::is_none")]
    library: Option<super::Library>,
    /// The project's active progress series, as `arc workspace progress
    /// --json` reports them but with no relation's `mutual` filled, when
    /// the report was asked for them.
    #[serde(skip_serializing_if = "Option::is_none")]
    progress: Option<Value>,
    /// The project's active milestones, as `arc workspace milestones --json`
    /// reports them, when the report was asked for them.
    #[serde(skip_serializing_if = "Option::is_none")]
    milestones: Option<Value>,
    project: String,
    anchor: Option<String>,
    journal_dir: Option<String>,
    git_health: Vec<crate::git_health::Finding>,
    work: u64,
    proposals: u64,
    parked: u64,
    in_flight: u64,
    review_owed: u64,
    questions: u64,
    workbenches: u64,
}

struct ReportInput {
    observation: Value,
    finished_at: Option<String>,
    scope: Value,
    collection: Value,
    failures: Vec<FailureInput>,
    projects: Vec<ProjectInput>,
    unreachable: Vec<UnreachableInput>,
    retired: Option<Value>,
}

struct FailureInput {
    project: String,
    component: String,
    reason: String,
}

struct UnreachableInput {
    slug: String,
    anchor: String,
    reason: String,
}

struct ProjectInput {
    project: String,
    anchor: Option<String>,
    journal_dir: Option<String>,
    items: Vec<(&'static str, ItemInput)>,
    open_questions: Vec<QuestionInput>,
    workbenches: Vec<WorkbenchInput>,
    change_rows: Vec<(String, String, String, Option<String>)>,
    no_patchset: Vec<String>,
    debt_titles: BTreeMap<String, String>,
    debt_owed: Vec<DebtInput>,
    deferred: Vec<DeferredInput>,
}

struct ItemInput {
    file: String,
    topic: String,
    kind: String,
    heading: Option<String>,
    filed_at: Option<String>,
    age_seconds: Option<u64>,
    status: &'static str,
    reclaimable: bool,
    claimed_by: Option<String>,
}

struct QuestionInput {
    is_open: bool,
    file: String,
    question: String,
    heading: String,
    placement: String,
    asked_at: Option<String>,
    options: Vec<Value>,
    delivery: Option<String>,
    settle_by: String,
}

struct WorkbenchInput {
    name: String,
    purpose: String,
    files: Option<u64>,
    bytes: Option<u64>,
    size_partial: bool,
    age_seconds: Option<u64>,
    last_activity: Option<String>,
    stale: Option<bool>,
    path: String,
}

struct DebtInput {
    priority: crate::inbox::DebtPriority,
    change_id: String,
    kind: String,
    importance: String,
    importance_source: String,
    reason: String,
    patchset_id: Option<String>,
    declared_at: String,
    declared_by: String,
    age_days: Option<u64>,
    implementer: Option<String>,
    model_recorded: Option<bool>,
    implementer_harness: Option<String>,
    implementer_model: Option<String>,
    implementer_session: Option<String>,
}

struct DeferredInput {
    id: String,
    summary: String,
    subject: String,
    why: String,
}

impl WorkbenchInput {
    fn from_value(workbench: &Value) -> Self {
        Self {
            name: text(workbench, "name"),
            purpose: text(workbench, "purpose"),
            files: workbench.get("files").and_then(Value::as_u64),
            bytes: workbench.get("bytes").and_then(Value::as_u64),
            size_partial: workbench
                .get("size_partial")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            age_seconds: workbench.get("age_seconds").and_then(Value::as_u64),
            last_activity: opt_text(workbench, "last_activity"),
            stale: workbench.get("stale").and_then(Value::as_bool),
            path: text(workbench, "path"),
        }
    }
}

impl ReportInput {
    fn from_backlog(backlog: &super::Backlog) -> Self {
        let failures = backlog
            .collection
            .failures
            .iter()
            .map(|failure| FailureInput {
                project: failure.project.clone(),
                component: failure.component.to_string(),
                reason: failure.reason.clone(),
            })
            .collect();
        let unreachable = backlog
            .unreachable
            .iter()
            .map(|entry| UnreachableInput {
                slug: entry.slug.clone(),
                anchor: entry.anchor.clone().unwrap_or_default(),
                reason: entry.reason.to_string(),
            })
            .collect();
        let projects = backlog
            .projects
            .iter()
            .map(ProjectInput::from_backlog_project)
            .collect();
        Self {
            observation: serde_json::to_value(&backlog.observation).unwrap_or(Value::Null),
            finished_at: Some(backlog.observation.finished_at.clone()),
            scope: serde_json::to_value(&backlog.scope).unwrap_or(Value::Null),
            collection: serde_json::to_value(&backlog.collection).unwrap_or(Value::Null),
            failures,
            projects,
            unreachable,
            retired: (!backlog.retired.is_empty())
                .then(|| serde_json::to_value(&backlog.retired).unwrap_or(Value::Null)),
        }
    }

    #[cfg(test)]
    fn from_value(backlog: &Value) -> Self {
        let failures = array(
            backlog.get("collection").unwrap_or(&Value::Null),
            "failures",
        )
        .iter()
        .map(|failure| FailureInput {
            project: text(failure, "project"),
            component: text(failure, "component"),
            reason: text(failure, "reason"),
        })
        .collect();
        let unreachable = array(backlog, "unreachable")
            .iter()
            .map(|entry| UnreachableInput {
                slug: text(entry, "slug"),
                anchor: text(entry, "anchor"),
                reason: text(entry, "reason"),
            })
            .collect();
        let projects = array(backlog, "projects")
            .iter()
            .map(ProjectInput::from_value)
            .collect();
        Self {
            observation: backlog.get("observation").cloned().unwrap_or(Value::Null),
            finished_at: backlog
                .pointer("/observation/finished_at")
                .and_then(Value::as_str)
                .map(str::to_string),
            scope: backlog.get("scope").cloned().unwrap_or(Value::Null),
            collection: backlog.get("collection").cloned().unwrap_or(Value::Null),
            failures,
            projects,
            unreachable,
            retired: backlog.get("retired").cloned(),
        }
    }
}

impl ProjectInput {
    fn from_backlog_project(project: &super::ProjectBacklog) -> Self {
        let mut items = Vec::new();
        if let Some(project_items) = &project.items {
            for (tier, entries) in [
                ("open", &project_items.open),
                ("later", &project_items.later),
                ("feature_requests", &project_items.feature_requests),
                ("pending", &project_items.pending),
            ] {
                for entry in entries {
                    items.push((tier, ItemInput::from_entry(entry, tier)));
                }
            }
        }
        let open_questions = project
            .open_questions
            .iter()
            .map(|wq| {
                let delivery = match wq.question.delivery {
                    crate::journal::DeliveryState::Unknown => "unknown",
                    crate::journal::DeliveryState::Unasked => "unasked",
                    crate::journal::DeliveryState::Delivered => "delivered",
                    crate::journal::DeliveryState::Answered => "answered",
                };
                QuestionInput {
                    is_open: wq.disposition == crate::journal::QuestionDisposition::Open,
                    file: wq.question.file.clone(),
                    question: wq.question.question.clone(),
                    heading: wq.question.heading.clone().unwrap_or_default(),
                    placement: wq.question.placement.clone(),
                    asked_at: Some(wq.question.asked_at.clone()),
                    options: wq
                        .question
                        .options
                        .iter()
                        .filter_map(|opt| serde_json::to_value(opt).ok())
                        .collect(),
                    delivery: Some(delivery.to_string()),
                    settle_by: wq
                        .question
                        .settle_by
                        .clone()
                        .unwrap_or_else(|| "person".into()),
                }
            })
            .collect();
        let workbenches = project
            .workbenches
            .iter()
            .map(|wb| WorkbenchInput::from_value(&serde_json::to_value(wb).unwrap_or(Value::Null)))
            .collect();
        let mut change_rows = Vec::new();
        for (bucket, rows) in project.changes.sections() {
            if bucket == "debt-owed" {
                continue;
            }
            for row in rows {
                change_rows.push((
                    bucket.to_string(),
                    row.change_id.clone(),
                    row.title.clone(),
                    Some(row.next_actor.clone()),
                ));
            }
        }
        let debt_titles: BTreeMap<String, String> = project
            .changes
            .debt_owed
            .iter()
            .map(|row| (row.change_id.clone(), row.title.clone()))
            .collect();
        let debt_owed = project
            .debt_owed
            .iter()
            .map(|debt| {
                let impl_id = debt.production.as_ref().map(|p| &p.implementer);
                DebtInput {
                    priority: crate::inbox::DebtPriority::new(
                        debt.importance,
                        Some(debt.effective_missing),
                        debt.ineligible.as_ref().is_some_and(|read| {
                            read.record
                                .qualifiers
                                .contains(&crate::model::ReviewQualifier::BelowFloor)
                        }),
                        Some(debt.declared_at),
                    ),
                    change_id: debt.change_id.clone(),
                    kind: super::wire_name(&debt.effective_missing).unwrap_or_default(),
                    importance: super::wire_name(&debt.importance)
                        .unwrap_or_else(|| "normal".to_string()),
                    importance_source: super::wire_name(&debt.importance_source)
                        .unwrap_or_else(|| "default".to_string()),
                    reason: debt.reason.clone(),
                    patchset_id: debt.patchset_id.clone(),
                    declared_at: debt
                        .declared_at
                        .to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true),
                    declared_by: debt.declared_by.clone(),
                    age_days: Some(debt.age_days),
                    implementer: impl_id
                        .map(|id| id.model.clone().unwrap_or_else(|| id.actor.clone())),
                    model_recorded: (!crate::coordinate::model_recorded(
                        impl_id.and_then(|id| id.model.as_deref()),
                        impl_id.and_then(|id| id.session.as_deref()),
                    ))
                    .then_some(false),
                    implementer_harness: impl_id.and_then(|id| id.harness.clone()),
                    implementer_model: impl_id.and_then(|id| id.model.clone()),
                    implementer_session: impl_id.and_then(|id| id.session.clone()),
                }
            })
            .collect();
        let deferred = project
            .changes
            .deferred
            .iter()
            .map(|row| DeferredInput {
                id: row.id.clone(),
                summary: row.summary.clone(),
                subject: row.subject.clone(),
                why: row.why.clone(),
            })
            .collect();
        Self {
            project: project.project.clone(),
            anchor: Some(project.anchor.clone()),
            journal_dir: Some(project.journal_dir.clone()),
            items,
            open_questions,
            workbenches,
            change_rows,
            no_patchset: project.no_patchset.clone(),
            debt_titles,
            debt_owed,
            deferred,
        }
    }

    #[cfg(test)]
    fn from_value(project: &Value) -> Self {
        let items_val = project.get("items").unwrap_or(&Value::Null);
        let mut items = Vec::new();
        for tier in ["open", "later", "feature_requests", "pending"] {
            for item in array(items_val, tier) {
                items.push((tier, ItemInput::from_value(item, tier)));
            }
        }
        let open_questions = array(project, "open_questions")
            .iter()
            .map(|question| QuestionInput {
                is_open: question.get("disposition").and_then(Value::as_str) == Some("open"),
                file: text(question, "file"),
                question: text(question, "question"),
                heading: text(question, "heading"),
                placement: text(question, "placement"),
                asked_at: opt_text(question, "asked_at"),
                options: array(question, "options").to_vec(),
                delivery: opt_text(question, "delivery"),
                settle_by: opt_text(question, "settle_by").unwrap_or_else(|| "person".into()),
            })
            .collect();
        let workbenches = array(project, "workbenches")
            .iter()
            .map(WorkbenchInput::from_value)
            .collect();
        let changes = project.get("changes").unwrap_or(&Value::Null);
        let mut change_rows = Vec::new();
        if let Some(buckets) = changes.as_object() {
            for (bucket, rows) in buckets {
                if matches!(
                    bucket.as_str(),
                    "schema"
                        | "assigned_to"
                        | "debt-owed"
                        | "debt-owed-by-kind"
                        | "debt-owed-by-importance"
                        | "deferred"
                        | "finding_deferrals"
                        | "unowned_branches"
                        | "merged_branches"
                        | "unowned_worktrees"
                        | "journal"
                ) {
                    continue;
                }
                for row in rows.as_array().into_iter().flatten() {
                    change_rows.push((
                        bucket.clone(),
                        text(row, "change_id"),
                        text(row, "title"),
                        opt_text(row, "next_actor"),
                    ));
                }
            }
        }
        let no_patchset = array(project, "no_patchset")
            .iter()
            .map(|value| value.as_str().unwrap_or("").to_string())
            .collect();
        let debt_titles: BTreeMap<String, String> = array(changes, "debt-owed")
            .iter()
            .map(|row| (text(row, "change_id"), text(row, "title")))
            .collect();
        let debt_owed = array(project, "debt_owed")
            .iter()
            .map(|debt| DebtInput {
                priority: crate::inbox::DebtPriority::new(
                    crate::model::DebtImportance::deserialize(&debt["importance"])
                        .unwrap_or(crate::model::DebtImportance::Normal),
                    crate::model::DebtMissing::deserialize(&debt["effective_missing"]).ok(),
                    array(&debt["ineligible"], "qualifiers")
                        .iter()
                        .any(|q| q == "below-floor"),
                    chrono::DateTime::deserialize(&debt["declared_at"]).ok(),
                ),
                change_id: text(debt, "change_id"),
                kind: text(debt, "effective_missing"),
                importance: opt_text(debt, "importance").unwrap_or_else(|| "normal".to_string()),
                importance_source: opt_text(debt, "importance_source")
                    .unwrap_or_else(|| "default".to_string()),
                reason: text(debt, "reason"),
                patchset_id: debt
                    .get("patchset_id")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                declared_at: text(debt, "declared_at"),
                declared_by: text(debt, "declared_by"),
                age_days: debt.get("age_days").and_then(Value::as_u64),
                implementer: debt
                    .pointer("/production/implementer/model")
                    .or_else(|| debt.pointer("/production/implementer/actor"))
                    .and_then(Value::as_str)
                    .map(str::to_string),
                model_recorded: (!crate::coordinate::model_recorded(
                    debt.pointer("/production/implementer/model")
                        .and_then(Value::as_str),
                    debt.pointer("/production/implementer/session")
                        .and_then(Value::as_str),
                ))
                .then_some(false),
                implementer_harness: debt
                    .pointer("/production/implementer/harness")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                implementer_model: debt
                    .pointer("/production/implementer/model")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                implementer_session: debt
                    .pointer("/production/implementer/session")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            })
            .collect();
        let deferred = array(changes, "deferred")
            .iter()
            .map(|row| DeferredInput {
                id: text(row, "id"),
                summary: text(row, "summary"),
                subject: text(row, "subject"),
                why: text(row, "why"),
            })
            .collect();
        Self {
            project: text(project, "project"),
            anchor: opt_text(project, "anchor"),
            journal_dir: opt_text(project, "journal_dir"),
            items,
            open_questions,
            workbenches,
            change_rows,
            no_patchset,
            debt_titles,
            debt_owed,
            deferred,
        }
    }
}

impl ItemInput {
    fn from_entry(item: &crate::journal::ArtifactEntry, tier: &str) -> Self {
        let promotions = item.promotions.as_deref().unwrap_or(&[]);
        let all_closed =
            !promotions.is_empty() && promotions.iter().all(|promo| promo.status == "closed");
        let status = if all_closed {
            let integrated = promotions.iter().any(|promo| {
                promo
                    .closure
                    .as_ref()
                    .is_some_and(|closure| closure.outcome == crate::model::Closure::Integrated)
            });
            if integrated {
                "delivered"
            } else {
                "abandoned-promotion"
            }
        } else if item.availability == Some(crate::journal::Availability::PendingTransition) {
            "pending-transition"
        } else if item.availability == Some(crate::journal::Availability::Occupied) {
            "claimed"
        } else {
            match tier {
                "later" => "parked",
                "feature_requests" => "proposal",
                _ => "unresolved",
            }
        };
        Self {
            file: item.file.clone(),
            topic: item.topic.clone(),
            kind: item.kind.clone().unwrap_or_default(),
            heading: item.heading.clone(),
            filed_at: item.filed_at.clone(),
            age_seconds: item.age_seconds,
            status,
            reclaimable: item.availability == Some(crate::journal::Availability::Reclaimable),
            claimed_by: item
                .claims
                .first()
                .map(|claim| claim.state.owner.actor.clone()),
        }
    }

    #[cfg(test)]
    fn from_value(item: &Value, tier: &str) -> Self {
        Self {
            file: text(item, "file"),
            topic: text(item, "topic"),
            kind: text(item, "kind"),
            heading: opt_text(item, "heading"),
            filed_at: opt_text(item, "filed_at"),
            age_seconds: item.get("age_seconds").and_then(Value::as_u64),
            status: status_value(item, tier),
            reclaimable: item.get("availability").and_then(Value::as_str) == Some("reclaimable"),
            claimed_by: claimed_by_value(item),
        }
    }
}

/// One `shared-plan-slice` fact per group of two or more open changes
/// sharing a plan and slice, or a brief digest. A group that shares both
/// keys is one fact naming both.
fn shared_briefs(project: &str, briefs: &BTreeMap<String, BriefKeys>) -> Vec<Attention> {
    let mut by_key: BTreeMap<String, BTreeSet<&str>> = BTreeMap::new();
    for (change_id, keys) in briefs {
        if let Some((plan, slice)) = &keys.plan {
            by_key
                .entry(format!("plan `{plan}` slice `{slice}`"))
                .or_default()
                .insert(change_id);
        }
        by_key
            .entry(format!("brief digest `{}`", keys.digest))
            .or_default()
            .insert(change_id);
    }
    let mut groups: BTreeMap<BTreeSet<&str>, Vec<String>> = BTreeMap::new();
    for (key, members) in by_key.into_iter().filter(|(_, members)| members.len() > 1) {
        groups.entry(members).or_default().push(key);
    }
    groups
        .into_iter()
        .map(|(members, keys)| {
            let ids = members.into_iter().collect::<Vec<_>>().join(", ");
            Attention {
                rule: Rule::SharedPlanSlice,
                project: project.to_string(),
                evidence: format!("open changes {ids} share {}", keys.join(" and ")),
                subject: ids,
            }
        })
        .collect()
}

fn text(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn opt_text(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_string)
}

fn array<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

pub(super) fn title_from_heading(heading: Option<&str>, topic: &str) -> String {
    let heading = heading.unwrap_or("").trim_start_matches('#').trim();
    let scaffold = heading.is_empty()
        || heading == "(none)"
        || SCAFFOLD_HEADINGS.contains(&heading)
        || heading.starts_with("Position ");
    if scaffold {
        topic.replace('-', " ")
    } else {
        heading.to_string()
    }
}

#[cfg(test)]
fn status_value(item: &Value, tier: &str) -> &'static str {
    let promotions = array(item, "promotions");
    let all_closed = !promotions.is_empty()
        && promotions
            .iter()
            .all(|promotion| promotion.get("status").and_then(Value::as_str) == Some("closed"));
    if all_closed {
        let integrated = promotions.iter().any(|promotion| {
            promotion
                .pointer("/closure/outcome")
                .and_then(Value::as_str)
                == Some("integrated")
        });
        return if integrated {
            "delivered"
        } else {
            "abandoned-promotion"
        };
    }
    if item.get("availability").and_then(Value::as_str) == Some("pending-transition") {
        return "pending-transition";
    }
    if item.get("availability").and_then(Value::as_str) == Some("occupied") {
        return "claimed";
    }
    match tier {
        "later" => "parked",
        "feature_requests" => "proposal",
        _ => "unresolved",
    }
}

#[cfg(test)]
fn claimed_by_value(item: &Value) -> Option<String> {
    array(item, "claims").iter().find_map(|claim| {
        claim
            .pointer("/owner/actor")
            .or_else(|| claim.get("actor"))
            .and_then(Value::as_str)
            .map(str::to_string)
    })
}

fn age_days(seconds: Option<u64>) -> Option<u64> {
    seconds.map(|seconds| seconds / 86_400)
}

fn kind_order(kind: &str) -> u8 {
    match kind {
        "handoff" => 0,
        "plan" => 1,
        "todo" => 2,
        "discussion" => 3,
        _ => 4,
    }
}

fn previous_rows(previous: &Value) -> BTreeMap<(String, String), (String, String)> {
    let mut rows = BTreeMap::new();
    for section in ["work", "proposals", "parked"] {
        for row in previous
            .pointer(&format!("/sections/{section}"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            rows.insert(
                (text(row, "project"), text(row, "file")),
                (text(row, "kind"), text(row, "title")),
            );
        }
    }
    rows
}

fn previous_project_debt(previous: &Value) -> BTreeMap<String, u64> {
    array(previous, "projects")
        .iter()
        .map(|project| {
            (
                text(project, "project"),
                project
                    .get("review_owed")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
            )
        })
        .collect()
}

fn failed_projects_value(report: &Value) -> BTreeSet<String> {
    array(report.get("collection").unwrap_or(&Value::Null), "failures")
        .iter()
        .map(|failure| text(failure, "project"))
        .collect()
}

fn departed_from_current(
    current: &BTreeSet<(String, String)>,
    previous: &Value,
) -> Vec<(String, String, Option<String>)> {
    let dirs: BTreeMap<String, String> = array(previous, "projects")
        .iter()
        .filter_map(|project| Some((text(project, "project"), opt_text(project, "journal_dir")?)))
        .collect();
    previous_rows(previous)
        .into_keys()
        .filter(|key| !current.contains(key))
        .map(|(project, file)| {
            let dir = dirs.get(&project).cloned();
            (project, file, dir)
        })
        .collect()
}

/// Every artifact that left the backlog since `previous`, keyed by project
/// and file, with the journal directory that holds it. The caller looks each
/// one up in the journal so its reason is recorded, not inferred.
pub(crate) fn departed(
    backlog: &super::Backlog,
    previous: &Value,
) -> Vec<(String, String, Option<String>)> {
    let current: BTreeSet<(String, String)> = backlog
        .projects
        .iter()
        .flat_map(|project| {
            let name = project.project.clone();
            project
                .items
                .iter()
                .flat_map(|items| {
                    items
                        .open
                        .iter()
                        .chain(&items.later)
                        .chain(&items.feature_requests)
                        .chain(&items.pending)
                })
                .map(move |item| (name.clone(), item.file.clone()))
        })
        .collect();
    departed_from_current(&current, previous)
}

/// Classify one typed backlog observation (`arc-workspace-backlog`, collected
/// with `--items`) into the report.
pub(crate) fn build(
    backlog: &super::Backlog,
    previous: Option<&Value>,
    fates: &BTreeMap<(String, String), Fate>,
    ledgers: &BTreeMap<String, LedgerFacts>,
) -> Report {
    let input = ReportInput::from_backlog(backlog);
    build_input(&input, previous, fates, ledgers)
}

fn build_input(
    input: &ReportInput,
    previous: Option<&Value>,
    fates: &BTreeMap<(String, String), Fate>,
    ledgers: &BTreeMap<String, LedgerFacts>,
) -> Report {
    let known_before = previous.map(previous_rows);
    let failed_now: BTreeSet<String> = input
        .failures
        .iter()
        .map(|failure| failure.project.clone())
        .collect();
    let failed_before = previous.map(failed_projects_value).unwrap_or_default();
    let mut sections = Sections::default();
    let mut attention = Vec::new();
    let mut projects = Vec::new();
    let mut current_items = BTreeSet::new();

    for project in &input.projects {
        let name = project.project.clone();
        let journal_dir = project.journal_dir.clone();
        let mut summary = ProjectSummary {
            library: None,
            progress: None,
            milestones: None,
            git_health: Vec::new(),
            project: name.clone(),
            anchor: project.anchor.clone(),
            journal_dir: journal_dir.clone(),
            work: 0,
            proposals: 0,
            parked: 0,
            in_flight: 0,
            review_owed: 0,
            questions: 0,
            workbenches: 0,
        };

        for (tier, item) in &project.items {
            current_items.insert((name.clone(), item.file.clone()));
            let status = item.status;
            let age = age_days(item.age_seconds);
            let kind = item.kind.clone();
            let mut flags = Vec::new();
            if status == "delivered" {
                flags.push(Rule::DeliveredUnconsumed);
            }
            if kind == "handoff"
                && *tier == "open"
                && age.is_some_and(|days| days > STALE_HANDOFF_DAYS)
            {
                flags.push(Rule::StaleHandoff);
            }
            if item.reclaimable {
                flags.push(Rule::StaleClaim);
            }
            let file = item.file.clone();
            let row = Row {
                project: name.clone(),
                file: file.clone(),
                topic: item.topic.clone(),
                kind: kind.clone(),
                title: title_from_heading(item.heading.as_deref(), &item.topic),
                filed_at: item.filed_at.clone(),
                age_days: age,
                status,
                flags: flags.clone(),
                claimed_by: (status == "claimed")
                    .then(|| item.claimed_by.clone())
                    .flatten(),
                new_since_previous: known_before
                    .as_ref()
                    .filter(|_| !failed_before.contains(&name) && !failed_now.contains(&name))
                    .map(|known| !known.contains_key(&(name.clone(), file.clone()))),
                path: journal_dir
                    .as_ref()
                    .map(|dir| format!("{dir}/{file}"))
                    .unwrap_or_else(|| file.clone()),
            };
            for flag in &flags {
                attention.push(Attention {
                    rule: *flag,
                    project: name.clone(),
                    subject: file.clone(),
                    evidence: match flag {
                        Rule::DeliveredUnconsumed => {
                            "every promotion closed and one integrated; the artifact was never consumed".to_string()
                        }
                        Rule::StaleHandoff => format!("handoff unresolved for {} days", age.unwrap_or(0)),
                        _ => "its claim lapsed and can be reclaimed".to_string(),
                    },
                });
            }
            match *tier {
                "later" => {
                    summary.parked += 1;
                    sections.parked.push(row);
                }
                "feature_requests" => {
                    summary.proposals += 1;
                    sections.proposals.push(row);
                }
                _ => {
                    summary.work += 1;
                    sections.work.push(row);
                }
            }
        }

        for question in &project.open_questions {
            if !question.is_open {
                continue;
            }
            let age = match (&question.asked_at, &input.finished_at) {
                (Some(asked), Some(observed)) => chrono::DateTime::parse_from_rfc3339(asked)
                    .ok()
                    .zip(chrono::DateTime::parse_from_rfc3339(observed).ok())
                    .map(|(asked, observed)| {
                        u64::try_from((observed - asked).num_days()).unwrap_or(0)
                    }),
                _ => None,
            };
            if age.is_some_and(|days| days > STALE_QUESTION_DAYS) {
                attention.push(Attention {
                    rule: Rule::StaleQuestion,
                    project: name.clone(),
                    subject: question.question.clone(),
                    evidence: format!("open for {} days on {}", age.unwrap_or(0), question.file),
                });
            }
            summary.questions += 1;
            let target = if question.settle_by == "person" {
                &mut sections.needs_person
            } else {
                &mut sections.needs_agent
            };
            target.push(QuestionRow {
                project: name.clone(),
                file: question.file.clone(),
                question: question.question.clone(),
                text: question.heading.clone(),
                placement: question.placement.clone(),
                asked_at: question.asked_at.clone(),
                age_days: age,
                options: question.options.clone(),
                delivery: question.delivery.clone(),
                settle_by: question.settle_by.clone(),
            });
        }

        for workbench in &project.workbenches {
            let row = WorkbenchRow {
                project: name.clone(),
                name: workbench.name.clone(),
                purpose: workbench.purpose.clone(),
                files: workbench.files,
                bytes: workbench.bytes,
                size_partial: workbench.size_partial,
                age_days: age_days(workbench.age_seconds),
                last_activity: workbench.last_activity.clone(),
                stale: workbench.stale,
                path: workbench.path.clone(),
            };
            if row.stale == Some(true) {
                attention.push(Attention {
                    rule: Rule::StaleWorkbench,
                    project: name.clone(),
                    subject: row.name.clone(),
                    evidence: format!(
                        "open, with no recorded act and no file changed since {}: {}",
                        row.last_activity.as_deref().unwrap_or("it was opened"),
                        row.purpose
                    ),
                });
            }
            summary.workbenches += 1;
            sections.workbenches.push(row);
        }

        let empty = LedgerFacts::default();
        let ledger = journal_dir
            .as_deref()
            .and_then(|dir| ledgers.get(dir))
            .unwrap_or(&empty);
        for row in &ledger.unfinished_provisional_integrations {
            let mut row = row.clone();
            row.as_object_mut()
                .expect("pending transition object")
                .insert("project".into(), Value::String(name.clone()));
            sections.unfinished_provisional_integrations.push(row);
        }
        for row in &ledger.provisional_integrations {
            let mut row = row.clone();
            row.as_object_mut()
                .expect("obligation object")
                .insert("project".into(), Value::String(name.clone()));
            sections.provisional_integrations.push(row);
        }

        let mut in_flight = BTreeMap::<String, ChangeRow>::new();
        for (bucket, change_id, title, next_actor) in &project.change_rows {
            let change = in_flight
                .entry(change_id.clone())
                .or_insert_with(|| ChangeRow {
                    project: name.clone(),
                    age_days: ledger.open.get(change_id).map(|(_, days)| *days),
                    change_id: change_id.clone(),
                    title: title.clone(),
                    buckets: Vec::new(),
                    next_actors: Vec::new(),
                });
            change.buckets.push(bucket.clone());
            if let Some(actor) = next_actor {
                change.next_actors.push(actor.clone());
            }
        }
        for id in &project.no_patchset {
            let opened = ledger.open.get(id);
            if let Some((_, days)) = opened.filter(|(_, days)| *days > STALE_NO_PATCHSET_DAYS) {
                attention.push(Attention {
                    rule: Rule::StaleNoPatchset,
                    project: name.clone(),
                    subject: id.clone(),
                    evidence: format!("open for {days} days with no patchset recorded"),
                });
            }
            in_flight
                .entry(id.clone())
                .or_insert_with(|| ChangeRow {
                    project: name.clone(),
                    title: opened.map(|(title, _)| title.clone()).unwrap_or_default(),
                    age_days: opened.map(|(_, days)| *days),
                    change_id: id.clone(),
                    buckets: Vec::new(),
                    next_actors: Vec::new(),
                })
                .buckets
                .push("no-patchset".into());
        }
        summary.in_flight = in_flight.len() as u64;
        for mut change in in_flight.into_values() {
            change.buckets.sort();
            change.buckets.dedup();
            change.next_actors.sort();
            change.next_actors.dedup();
            sections.in_flight.push(change);
        }
        attention.extend(shared_briefs(&name, &ledger.open_briefs));
        for (change_id, promoted, unjudged) in &ledger.unjudged_siblings {
            attention.push(Attention {
                rule: Rule::CandidatesUnjudged,
                project: name.clone(),
                subject: change_id.clone(),
                evidence: format!(
                    "candidate {promoted} was promoted; its sibling(s) {} {} unjudged",
                    unjudged.join(", "),
                    if unjudged.len() == 1 { "is" } else { "are" }
                ),
            });
        }
        for (change_id, path) in &ledger.closed_worktrees {
            attention.push(Attention {
                rule: Rule::WorktreeOutlivesChange,
                project: name.clone(),
                subject: change_id.clone(),
                evidence: format!("the change is closed and its worktree is still at {path}"),
            });
        }

        for debt in &project.debt_owed {
            summary.review_owed += 1;
            sections.review_owed.push(DebtRow {
                priority: debt.priority,
                project: name.clone(),
                title: project
                    .debt_titles
                    .get(&debt.change_id)
                    .cloned()
                    .unwrap_or_default(),
                change_id: debt.change_id.clone(),
                kind: debt.kind.clone(),
                importance: debt.importance.clone(),
                importance_source: debt.importance_source.clone(),
                reason: debt.reason.clone(),
                patchset_id: debt.patchset_id.clone(),
                declared_at: debt.declared_at.clone(),
                declared_by: debt.declared_by.clone(),
                age_days: debt.age_days,
                implementer: debt.implementer.clone(),
                model_recorded: debt.model_recorded,
                implementer_harness: debt.implementer_harness.clone(),
                implementer_model: debt.implementer_model.clone(),
                implementer_session: debt.implementer_session.clone(),
            });
        }
        for deferred in &project.deferred {
            sections.deferred.push(DeferredRow {
                project: name.clone(),
                id: deferred.id.clone(),
                summary: deferred.summary.clone(),
                subject: deferred.subject.clone(),
                why: deferred.why.clone(),
            });
        }

        if let Some(before) = previous.map(previous_project_debt) {
            let earlier = before.get(&name).copied().unwrap_or(0);
            if summary.review_owed > earlier
                && !failed_before.contains(&name)
                && !failed_now.contains(&name)
            {
                attention.push(Attention {
                    rule: Rule::DebtGrew,
                    project: name.clone(),
                    subject: name.clone(),
                    evidence: format!("review owed rose from {earlier} to {}", summary.review_owed),
                });
            }
        }
        projects.push(summary);
    }

    // A vanished anchor is reported once, as unreachable; the collection
    // failure it also produces names the same fact.
    for failure in &input.failures {
        if failure.component == "anchor" {
            continue;
        }
        attention.push(Attention {
            rule: Rule::CollectionFailed,
            project: failure.project.clone(),
            subject: failure.component.clone(),
            evidence: failure.reason.clone(),
        });
    }
    let mut scratch = 0usize;
    for unreachable in &input.unreachable {
        if !unreachable.anchor.is_empty()
            && super::is_temporary_or_scratch_anchor(std::path::Path::new(&unreachable.anchor))
        {
            scratch += 1;
            continue;
        }
        attention.push(Attention {
            rule: Rule::UnreachableAnchor,
            project: unreachable.slug.clone(),
            subject: unreachable.anchor.clone(),
            evidence: unreachable.reason.clone(),
        });
    }
    if scratch > 0 {
        attention.push(Attention {
            rule: Rule::UnreachableScratch,
            project: String::new(),
            subject: format!("{scratch} journals"),
            evidence: "registered journals whose temporary or scratch anchors are gone; housekeeping, not lost work".to_string(),
        });
    }

    if let Some(previous) = previous {
        let before = previous_rows(previous);
        for (project, file, _) in departed_from_current(&current_items, previous) {
            let (kind, title) = before
                .get(&(project.clone(), file.clone()))
                .cloned()
                .unwrap_or_default();
            let fate = fates.get(&(project.clone(), file.clone()));
            let (reason, outcome, superseded_by) = match fate {
                _ if failed_now.contains(&project) => ("unobserved", None, None),
                // Shelving records the resolution `unresolved` and moves the
                // artifact to the archive; only a consumption is `consumed`.
                Some(fate) if fate.explanation == "superseded" => (
                    "superseded",
                    fate.resolution.clone(),
                    fate.superseded_by.clone(),
                ),
                Some(fate)
                    if fate.storage == "archived"
                        && fate
                            .resolution
                            .as_deref()
                            .is_none_or(|outcome| outcome == "unresolved") =>
                {
                    ("archived", fate.resolution.clone(), None)
                }
                Some(fate) if fate.explanation == "terminal" => {
                    ("consumed", fate.resolution.clone(), None)
                }
                Some(fate) if fate.explanation == "relocated" => ("relocated", None, None),
                Some(fate) if fate.explanation == "archived" => {
                    ("archived", fate.resolution.clone(), None)
                }
                _ => ("unknown", None, None),
            };
            sections.departed_since_previous.push(DepartedRow {
                project,
                file,
                kind,
                title,
                reason,
                outcome,
                superseded_by,
            });
        }
    }

    let order = |row: &Row| {
        (
            row.project.clone(),
            kind_order(&row.kind),
            row.filed_at.clone().unwrap_or_default(),
            row.file.clone(),
        )
    };
    sections.work.sort_by_key(order);
    sections.proposals.sort_by_key(order);
    sections.parked.sort_by_key(order);
    sections
        .workbenches
        .sort_by(|a, b| (&a.project, &a.name).cmp(&(&b.project, &b.name)));
    sections
        .in_flight
        .sort_by(|a, b| (&a.project, &a.change_id).cmp(&(&b.project, &b.change_id)));
    sections.review_owed.sort_by(|a, b| {
        (a.priority, &a.change_id, &a.project).cmp(&(b.priority, &b.change_id, &b.project))
    });
    sections.needs_person.sort_by(|a, b| {
        (&a.project, &a.asked_at, &a.question).cmp(&(&b.project, &b.asked_at, &b.question))
    });
    sections.needs_agent.sort_by(|a, b| {
        (&a.project, &a.asked_at, &a.question).cmp(&(&b.project, &b.asked_at, &b.question))
    });
    projects.sort_by(|a, b| a.project.cmp(&b.project));
    attention.sort_by_cached_key(|a| (a.rule.name(), a.project.clone(), a.subject.clone()));

    let previous_tally = |key: &str| {
        previous
            .filter(|_| failed_now.is_empty() && failed_before.is_empty())
            .and_then(|previous| {
                previous
                    .pointer(&format!("/tallies/{key}/value"))
                    .and_then(Value::as_u64)
            })
    };
    let count = |value: usize| u64::try_from(value).unwrap_or(u64::MAX);
    let mut tallies = BTreeMap::new();
    let delivered = sections
        .work
        .iter()
        .chain(&sections.proposals)
        .chain(&sections.parked)
        .filter(|row| row.status == "delivered")
        .count();
    for (key, value) in [
        ("needs_person", count(sections.needs_person.len())),
        ("needs_agent", count(sections.needs_agent.len())),
        ("in_flight", count(sections.in_flight.len())),
        ("review_owed", count(sections.review_owed.len())),
        ("deferred", count(sections.deferred.len())),
        ("work", count(sections.work.len())),
        ("proposals", count(sections.proposals.len())),
        ("parked", count(sections.parked.len())),
        ("delivered", count(delivered)),
        ("workbenches", count(sections.workbenches.len())),
        ("projects", count(projects.len())),
        ("attention", count(attention.len())),
    ] {
        tallies.insert(
            key,
            Tally {
                value,
                previous: previous_tally(key),
            },
        );
    }

    Report {
        schema: SCHEMA,
        observation: input.observation.clone(),
        scope: input.scope.clone(),
        collection: input.collection.clone(),
        previous: previous.and_then(|previous| {
            previous
                .pointer("/observation/finished_at")
                .and_then(Value::as_str)
                .map(str::to_string)
        }),
        tallies,
        sections,
        attention,
        projects,
        retired: input.retired.clone(),
    }
}

impl DebtRow {
    fn implementer_label(&self) -> String {
        crate::coordinate::display_model(
            self.implementer_harness.as_deref(),
            self.implementer_model.as_deref(),
            self.implementer_session.as_deref(),
            crate::coordinate::ModelStyle::Coordinate,
        )
    }
}

impl Report {
    pub(super) fn attach_git_health(
        &mut self,
        health: &mut std::collections::HashMap<std::path::PathBuf, Vec<crate::git_health::Finding>>,
    ) {
        for project in &mut self.projects {
            if let Some(anchor) = project.anchor.as_deref() {
                let anchor = std::path::Path::new(anchor);
                project.git_health = health
                    .entry(anchor.to_path_buf())
                    .or_insert_with(|| match super::has_git_repository(anchor) {
                        Ok(false) => Vec::new(),
                        _ => crate::git_health::problems(anchor),
                    })
                    .clone();
            }
        }
    }

    /// Give each project its series, found by journal directory: two
    /// projects may share a label, and none shares a journal.
    pub(super) fn attach_progress(&mut self, series: &BTreeMap<&str, &Value>) {
        for project in &mut self.projects {
            project.progress = project
                .journal_dir
                .as_deref()
                .and_then(|dir| series.get(dir))
                .map(|series| (*series).clone());
        }
    }

    pub(super) fn attach_milestones(&mut self, milestones: &BTreeMap<&str, &Value>) {
        for project in &mut self.projects {
            project.milestones = project
                .journal_dir
                .as_deref()
                .and_then(|dir| milestones.get(dir))
                .map(|milestones| (*milestones).clone());
        }
    }

    pub(super) fn attach_libraries(&mut self, libraries: &BTreeMap<&str, &super::Library>) {
        for project in &mut self.projects {
            project.library = project
                .journal_dir
                .as_deref()
                .and_then(|dir| libraries.get(dir))
                .map(|library| (*library).clone());
        }
    }

    /// A compact text summary; `--json` carries every row.
    pub(crate) fn render(&self) {
        for project in &self.projects {
            for finding in &project.git_health {
                println!(
                    "Git config problem  {}  {}  {}",
                    project.project, finding.code, finding.detail
                );
            }
        }
        if !self.sections.unfinished_provisional_integrations.is_empty() {
            println!("Unfinished provisional integrations:");
            for row in &self.sections.unfinished_provisional_integrations {
                println!(
                    "  {} / {}: merge {}; {}={}; {}={}; event state={}; retained intent {}; recovery: {}",
                    text(row, "change_id"),
                    text(row, "event_id"),
                    text(row, "provisional_commit"),
                    text(row, "staging_ref"),
                    row["staging_head"],
                    text(row, "retention_ref"),
                    row["retention_head"],
                    text(row, "event_state"),
                    text(row, "intent_path"),
                    text(row, "recovery_command")
                );
            }
        }
        if !self.sections.provisional_integrations.is_empty() {
            println!("Provisional integrations:");
            for row in &self.sections.provisional_integrations {
                println!(
                    "  {} / {}: {}; recipient {}; age {}s; {}; integration {}",
                    text(row, "change_id"),
                    text(row, "event_id"),
                    text(row, "disposition"),
                    row["recipient"],
                    row["age_seconds"],
                    row["reason"],
                    row["integration_event_id"]
                );
            }
        }
        let tally = |key: &str| {
            self.tallies
                .get(key)
                .map_or_else(String::new, |tally| match tally.previous {
                    Some(previous) if previous != tally.value => {
                        format!("{} (was {previous})", tally.value)
                    }
                    _ => tally.value.to_string(),
                })
        };
        println!(
            "needs a person {}  agent-answerable {}  in flight {}  review owed {}  deferred {}",
            tally("needs_person"),
            tally("needs_agent"),
            tally("in_flight"),
            tally("review_owed"),
            tally("deferred")
        );
        println!(
            "work {}  proposals {}  parked {}  delivered but unconsumed {}  across {} projects",
            tally("work"),
            tally("proposals"),
            tally("parked"),
            tally("delivered"),
            tally("projects")
        );
        if !self.sections.workbenches.is_empty() {
            let of = |stale: Option<bool>| {
                self.sections
                    .workbenches
                    .iter()
                    .filter(|row| row.stale == stale)
                    .count()
            };
            let unknown = match of(None) {
                0 => String::new(),
                count => format!(", {count} staleness unknown"),
            };
            println!(
                "open workbenches {} ({} stale{unknown})",
                tally("workbenches"),
                of(Some(true))
            );
        }
        let retired = self.collection["retired"].as_u64().unwrap_or(0);
        if retired > 0 {
            println!("retired registrations {retired} (--retired lists them)");
        }
        for project in self.retired.as_ref().map_or(&[][..], |list| {
            list.as_array().map_or(&[][..], Vec::as_slice)
        }) {
            println!(
                "  {}  retired {}: {}",
                text(project, "slug"),
                text(project, "retired_at"),
                text(project, "reason")
            );
        }
        if let Some(previous) = &self.previous {
            println!(
                "since {previous}: {} new, {} departed",
                self.sections
                    .work
                    .iter()
                    .chain(&self.sections.proposals)
                    .chain(&self.sections.parked)
                    .filter(|row| row.new_since_previous == Some(true))
                    .count(),
                self.sections.departed_since_previous.len()
            );
        }
        for entry in &self.attention {
            println!(
                "attention  {}  {}  {}  {}",
                entry.rule, entry.project, entry.subject, entry.evidence
            );
        }
        for debt in &self.sections.review_owed {
            println!(
                "review owed  {}  {}  [{}]  {}",
                debt.project,
                debt.change_id,
                debt.importance,
                debt.implementer_label()
            );
        }
        println!("detail: arc workspace report --json");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn build_value(
        backlog: &Value,
        previous: Option<&Value>,
        fates: &BTreeMap<(String, String), Fate>,
        ledgers: &BTreeMap<String, LedgerFacts>,
    ) -> Report {
        let input = ReportInput::from_value(backlog);
        build_input(&input, previous, fates, ledgers)
    }

    fn departed_value(backlog: &Value, previous: &Value) -> Vec<(String, String, Option<String>)> {
        let input = ReportInput::from_value(backlog);
        let current: BTreeSet<(String, String)> = input
            .projects
            .iter()
            .flat_map(|project| {
                let name = project.project.clone();
                project
                    .items
                    .iter()
                    .map(move |(_, item)| (name.clone(), item.file.clone()))
            })
            .collect();
        departed_from_current(&current, previous)
    }

    fn item(file: &str, kind: &str, heading: &str) -> Value {
        json!({
            "file": file,
            "topic": file.trim_end_matches(".md"),
            "kind": kind,
            "heading": heading,
            "filed_at": "2026-09-01T00:00:00Z",
            "age_seconds": 20 * 86_400,
            "availability": "available",
            "promotions": [],
        })
    }

    fn backlog(open: Vec<Value>, feature_requests: Vec<Value>) -> Value {
        json!({
            "schema": "arc-workspace-backlog/19",
            "observation": {"started_at": "2026-09-26T00:00:00Z", "finished_at": "2026-09-26T00:00:01Z"},
            "scope": {"mode": "global"},
            "collection": {"failures": []},
            "projects": [{
                "project": "demo",
                "anchor": "/code/demo",
                "journal_dir": "/journals/demo",
                "items": {"open": open, "later": [], "feature_requests": feature_requests},
                "open_questions": [],
                "changes": {},
                "no_patchset": [],
                "debt_owed": [],
            }],
            "unreachable": [],
        })
    }

    fn rows(report: &Report) -> Vec<&Row> {
        report
            .sections
            .work
            .iter()
            .chain(&report.sections.proposals)
            .collect()
    }

    fn typed_project(
        project: &str,
        anchor: &str,
        journal_dir: &str,
    ) -> super::super::ProjectBacklog {
        super::super::ProjectBacklog {
            library: None,
            progress: None,
            active_series: Vec::new(),
            milestones: None,
            dependencies: BTreeSet::new(),
            project: project.to_string(),
            anchor: anchor.to_string(),
            journal_dir: journal_dir.to_string(),
            blocking: 0,
            availability: 0,
            coverage: 0,
            needs_review: Vec::new(),
            no_patchset: Vec::new(),
            debt_owed: Vec::new(),
            open_items: 0,
            later_items: 0,
            feature_requests: 0,
            pending_transitions: 0,
            changes: crate::inbox::Inbox::new(None),
            unknown_time_items: Vec::new(),
            open_questions: Vec::new(),
            decision_questions: 0,
            opening_question_count: 0,
            closing_question_count: 0,
            forks: Vec::new(),
            fork_count: 0,
            workbenches: Vec::new(),
            oldest_open_days: None,
            shared_surfaces: BTreeMap::new(),
            items: None,
            failures: Vec::new(),
        }
    }

    fn typed_backlog(projects: Vec<super::super::ProjectBacklog>) -> super::super::Backlog {
        let unreachable = Vec::new();
        let summary = super::super::BacklogSummary::derive(&projects, &unreachable);
        super::super::Backlog {
            schema: "arc-workspace-backlog/19",
            scope: super::super::BacklogScope {
                mode: "global",
                under: None,
            },
            observation: super::super::Observation {
                started_at: "2026-09-26T00:00:00Z".to_string(),
                finished_at: "2026-09-26T00:00:01Z".to_string(),
                consistency: "sequential-per-project",
            },
            ordering: super::super::Ordering {
                basis: "blocking",
                direction: "desc",
            },
            collection: super::super::CollectionManifest::default(),
            selection: super::super::JournalSelection {
                since: None,
                journal_counts: "outstanding",
                includes_unknown_time: false,
            },
            summary,
            projects,
            unreachable,
            retired: Vec::new(),
        }
    }

    #[test]
    fn typed_and_json_report_ignore_non_change_inbox_buckets() {
        let mut proj = typed_project("demo", "/code/demo", "/journals/demo");
        proj.changes
            .debt_owed_by_importance
            .push(crate::inbox::DebtImportanceCount {
                importance: "high".into(),
                count: 2,
            });
        proj.changes
            .unowned_worktrees
            .push(crate::inbox::UnownedWorktree {
                path: "/worktrees/stray".into(),
                branch: Some("stray".into()),
                dirty_files: Some(1),
                untracked_files: Some(0),
                action: "arc begin <slug> --adopt stray".into(),
            });
        proj.changes
            .unowned_branches
            .push(crate::inbox::UnownedBranch {
                name: "stray".into(),
                age_days: Some(2),
                ahead: Some(1),
                behind: Some(0),
                worktree: None,
                action: "arc fork adopt <slug> --branch stray".into(),
            });
        proj.changes
            .merged_branches
            .push(crate::inbox::UnownedBranch {
                name: "old-merged".into(),
                age_days: Some(5),
                ahead: Some(0),
                behind: Some(1),
                worktree: None,
                action: "git branch -d old-merged".into(),
            });

        let typed = typed_backlog(vec![proj]);
        let typed_report = build(&typed, None, &BTreeMap::new(), &BTreeMap::new());
        assert!(
            typed_report.sections.in_flight.is_empty(),
            "non-change inbox fields must not produce phantom ChangeRow entries: {:?}",
            typed_report.sections.in_flight
        );
        assert_eq!(typed_report.tallies["in_flight"].value, 0);

        let as_json = serde_json::to_value(&typed).unwrap();
        let json_report = build_value(&as_json, None, &BTreeMap::new(), &BTreeMap::new());
        assert!(
            json_report.sections.in_flight.is_empty(),
            "JSON fallback must skip non-change inbox buckets too: {:?}",
            json_report.sections.in_flight
        );
    }

    #[test]
    fn ledger_facts_keyed_by_journal_dir_distinguish_duplicate_project_labels() {
        let mut first = typed_project("shared", "/code/a/shared", "/journals/a-shared");
        first.no_patchset.push("chg-a".into());
        let mut second = typed_project("shared", "/code/b/shared", "/journals/b-shared");
        second.no_patchset.push("chg-b".into());

        let mut facts_a = LedgerFacts::default();
        facts_a.open.insert("chg-a".into(), ("Title A".into(), 10));
        let mut facts_b = LedgerFacts::default();
        facts_b.open.insert("chg-b".into(), ("Title B".into(), 2));

        let mut ledgers = BTreeMap::new();
        ledgers.insert("/journals/a-shared".to_string(), facts_a);
        ledgers.insert("/journals/b-shared".to_string(), facts_b);

        let report = build(
            &typed_backlog(vec![first, second]),
            None,
            &BTreeMap::new(),
            &ledgers,
        );
        let row_a = report
            .sections
            .in_flight
            .iter()
            .find(|row| row.change_id == "chg-a")
            .unwrap();
        let row_b = report
            .sections
            .in_flight
            .iter()
            .find(|row| row.change_id == "chg-b")
            .unwrap();
        assert_eq!(row_a.title, "Title A");
        assert_eq!(row_a.age_days, Some(10));
        assert_eq!(row_b.title, "Title B");
        assert_eq!(row_b.age_days, Some(2));
    }

    #[test]
    fn a_delivered_plan_reads_delivered_and_is_flagged() {
        let mut plan = item("plan.md", "plan", "# Plan");
        plan["promotions"] = json!([
            {"status": "closed", "closure": {"outcome": "integrated"}},
            {"status": "closed", "closure": {"outcome": "abandoned"}},
        ]);
        let mut abandoned = item("gone.md", "plan", "# Gone");
        abandoned["promotions"] =
            json!([{"status": "closed", "closure": {"outcome": "abandoned"}}]);
        let report = build_value(
            &backlog(vec![plan, abandoned], vec![]),
            None,
            &BTreeMap::new(),
            &BTreeMap::new(),
        );
        let statuses: Vec<_> = rows(&report)
            .iter()
            .map(|row| (row.file.as_str(), row.status))
            .collect();
        assert!(statuses.contains(&("plan.md", "delivered")), "{statuses:?}");
        assert!(
            statuses.contains(&("gone.md", "abandoned-promotion")),
            "{statuses:?}"
        );
        assert!(report
            .attention
            .iter()
            .any(|entry| entry.rule == "delivered-unconsumed" && entry.subject == "plan.md"));
        assert_eq!(report.tallies["delivered"].value, 1);
    }

    #[test]
    fn an_unresolved_record_is_never_new_work_and_a_scaffold_heading_yields_the_topic() {
        let restored = item("restored.md", "todo", "# Restored from the archive");
        let scaffolded = item("argue-it.md", "discussion", "## How to append a position");
        let report = build_value(
            &backlog(vec![restored, scaffolded], vec![]),
            None,
            &BTreeMap::new(),
            &BTreeMap::new(),
        );
        for row in rows(&report) {
            assert_eq!(row.status, "unresolved", "{row:?}");
            assert_eq!(
                row.new_since_previous, None,
                "no previous report, no novelty claim"
            );
        }
        let titles: Vec<_> = rows(&report).iter().map(|row| row.title.as_str()).collect();
        assert!(titles.contains(&"argue it"), "{titles:?}");
        assert!(titles.contains(&"Restored from the archive"), "{titles:?}");
    }

    #[test]
    fn a_claimed_record_names_its_holder_and_a_lapsed_claim_is_flagged() {
        let mut held = item("held.md", "todo", "# Held");
        held["availability"] = json!("occupied");
        held["claims"] = json!([{"owner": {"actor": "someone"}}]);
        let mut lapsed = item("lapsed.md", "todo", "# Lapsed");
        lapsed["availability"] = json!("reclaimable");
        let report = build_value(
            &backlog(vec![held, lapsed], vec![]),
            None,
            &BTreeMap::new(),
            &BTreeMap::new(),
        );
        let held = rows(&report)
            .into_iter()
            .find(|row| row.file == "held.md")
            .unwrap();
        assert_eq!(held.status, "claimed");
        assert_eq!(held.claimed_by.as_deref(), Some("someone"));
        assert!(report
            .attention
            .iter()
            .any(|entry| entry.rule == "stale-claim"));
    }

    #[test]
    fn departures_carry_their_recorded_reason_and_a_failed_project_reads_unobserved() {
        let first = build_value(
            &backlog(
                vec![
                    item("done.md", "todo", "# Done"),
                    item("shelved.md", "todo", "# Shelved"),
                    item("mystery.md", "todo", "# Mystery"),
                ],
                vec![],
            ),
            None,
            &BTreeMap::new(),
            &BTreeMap::new(),
        );
        let previous = serde_json::to_value(&first).unwrap();
        let now = backlog(vec![item("fresh.md", "todo", "# Fresh")], vec![]);
        let departed_files: Vec<_> = departed_value(&now, &previous)
            .into_iter()
            .map(|(_, file, dir)| (file, dir))
            .collect();
        assert!(
            departed_files.contains(&("done.md".to_string(), Some("/journals/demo".to_string())))
        );
        let mut fates = BTreeMap::new();
        fates.insert(
            ("demo".to_string(), "done.md".to_string()),
            Fate {
                explanation: "terminal".into(),
                storage: "hot".into(),
                resolution: Some("done".into()),
                superseded_by: None,
            },
        );
        fates.insert(
            ("demo".to_string(), "shelved.md".to_string()),
            Fate {
                explanation: "terminal".into(),
                storage: "archived".into(),
                resolution: Some("unresolved".into()),
                superseded_by: None,
            },
        );
        let report = build_value(&now, Some(&previous), &fates, &BTreeMap::new());
        let reason = |file: &str| {
            report
                .sections
                .departed_since_previous
                .iter()
                .find(|row| row.file == file)
                .map(|row| (row.reason, row.outcome.clone()))
        };
        assert_eq!(
            reason("done.md"),
            Some(("consumed", Some("done".to_string())))
        );
        assert_eq!(
            reason("shelved.md"),
            Some(("archived", Some("unresolved".to_string())))
        );
        assert_eq!(
            reason("mystery.md"),
            Some(("unknown", None)),
            "absence alone establishes nothing"
        );
        let fresh = report
            .sections
            .work
            .iter()
            .find(|row| row.file == "fresh.md")
            .unwrap();
        assert_eq!(fresh.new_since_previous, Some(true));
        assert_eq!(
            report.tallies["work"],
            Tally {
                value: 1,
                previous: Some(3)
            }
        );

        let mut failed = now.clone();
        failed["collection"]["failures"] =
            json!([{"project": "demo", "component": "journal", "reason": "unreadable"}]);
        let report = build_value(&failed, Some(&previous), &fates, &BTreeMap::new());
        assert!(report
            .sections
            .departed_since_previous
            .iter()
            .all(|row| row.reason == "unobserved"));
        assert!(report
            .attention
            .iter()
            .any(|entry| entry.rule == "collection-failed"));
    }

    #[test]
    fn a_vanished_anchor_is_reported_once_and_scratch_anchors_fold_together() {
        let mut data = backlog(vec![], vec![]);
        let scratch = std::env::temp_dir().join("probe-fixture");
        data["collection"]["failures"] = json!([
            {"project": "kept", "component": "anchor", "reason": "anchor does not exist"},
            {"project": "demo", "component": "journal", "reason": "unreadable"},
        ]);
        data["unreachable"] = json!([
            {"slug": "kept", "anchor": "/code/kept", "reason": "anchor does not exist"},
            {"slug": "probe-a", "anchor": scratch.join("a").to_str().unwrap(), "reason": "anchor does not exist"},
            {"slug": "probe-b", "anchor": scratch.join("b").to_str().unwrap(), "reason": "anchor does not exist"},
        ]);
        let report = build_value(&data, None, &BTreeMap::new(), &BTreeMap::new());
        let rules: Vec<_> = report
            .attention
            .iter()
            .map(|entry| (entry.rule.name(), entry.project.as_str()))
            .collect();
        assert!(
            rules.contains(&("unreachable-anchor".into(), "kept")),
            "{rules:?}"
        );
        assert!(
            !rules.contains(&("collection-failed".into(), "kept")),
            "one fact, one entry: {rules:?}"
        );
        assert!(
            rules.contains(&("collection-failed".into(), "demo")),
            "{rules:?}"
        );
        let scratch = report
            .attention
            .iter()
            .find(|entry| entry.rule == "unreachable-scratch")
            .unwrap();
        assert_eq!(scratch.subject, "2 journals");
    }

    #[test]
    fn a_promoted_candidate_with_unjudged_siblings_is_flagged() {
        let data = backlog(vec![], vec![]);
        let mut facts = LedgerFacts::default();
        facts.unjudged_siblings.push((
            "answer-1".into(),
            "alice".into(),
            vec!["bob".into(), "carol".into()],
        ));
        let mut ledgers = BTreeMap::new();
        ledgers.insert("/journals/demo".to_string(), facts);
        let report = build_value(&data, None, &BTreeMap::new(), &ledgers);
        let flagged = report
            .attention
            .iter()
            .find(|entry| entry.rule == "candidates-unjudged")
            .expect("the rule fires");
        assert_eq!(flagged.subject, "answer-1");
        assert!(flagged.evidence.contains("bob, carol are unjudged"));
    }

    #[test]
    fn ledger_facts_flag_a_stale_no_patchset_change_and_a_surviving_worktree() {
        let mut data = backlog(vec![], vec![]);
        data["projects"][0]["no_patchset"] = json!(["idle-1", "fresh-2"]);
        let mut facts = LedgerFacts::default();
        facts.open.insert("idle-1".into(), ("Idle work".into(), 12));
        facts
            .open
            .insert("fresh-2".into(), ("Fresh work".into(), 1));
        facts
            .closed_worktrees
            .push(("done-3".into(), "/worktrees/done-3".into()));
        let mut ledgers = BTreeMap::new();
        ledgers.insert("/journals/demo".to_string(), facts);
        let report = build_value(&data, None, &BTreeMap::new(), &ledgers);
        let rules: Vec<_> = report
            .attention
            .iter()
            .map(|entry| (entry.rule.name(), entry.subject.as_str()))
            .collect();
        assert!(
            rules.contains(&("stale-no-patchset".into(), "idle-1")),
            "{rules:?}"
        );
        assert!(
            !rules.contains(&("stale-no-patchset".into(), "fresh-2")),
            "{rules:?}"
        );
        assert!(
            rules.contains(&("worktree-outlives-change".into(), "done-3")),
            "{rules:?}"
        );
        let idle = report
            .sections
            .in_flight
            .iter()
            .find(|row| row.change_id == "idle-1")
            .unwrap();
        assert_eq!(idle.title, "Idle work");
        assert_eq!(idle.age_days, Some(12));
    }

    #[test]
    fn report_retains_raw_implementer_and_marks_missing_models() {
        for model in [json!("unknown"), json!("m#none"), Value::Null] {
            let mut input = backlog(vec![], vec![]);
            input["projects"][0]["debt_owed"] = json!([{
                "change_id": "work",
                "production": {"implementer": {"actor": "writer", "harness": "codex", "model": model}}
            }]);
            let report = build_value(&input, None, &BTreeMap::new(), &BTreeMap::new());
            let row = &report.sections.review_owed[0];
            let value = serde_json::to_value(row).unwrap();
            assert_eq!(value["model_recorded"], false);
            assert_eq!(value["implementer"], model);
            assert_eq!(row.implementer_label(), "codex (model not recorded)");
        }
    }

    #[test]
    fn debt_growth_against_the_previous_report_is_flagged() {
        let quiet = backlog(vec![], vec![]);
        let previous = serde_json::to_value(build_value(
            &quiet,
            None,
            &BTreeMap::new(),
            &BTreeMap::new(),
        ))
        .unwrap();
        let mut owing = quiet.clone();
        owing["projects"][0]["debt_owed"] = json!([{
            "change_id": "c-1",
            "reason": "a second review is owed",
            "patchset_id": null,
            "declared_at": "2026-09-26T00:00:00Z",
            "declared_by": "lead",
            "effective_missing": "nothing-read",
            "age_days": 2
        }]);
        let report = build_value(&owing, Some(&previous), &BTreeMap::new(), &BTreeMap::new());
        assert!(report
            .attention
            .iter()
            .any(|entry| entry.rule == "debt-grew" && entry.project == "demo"));
        let debt = &report.sections.review_owed[0];
        assert_eq!(debt.kind, "nothing-read");
        assert_eq!(debt.reason, "a second review is owed");
        assert!(debt.patchset_id.is_none());
        assert_eq!(debt.declared_at, "2026-09-26T00:00:00Z");
        assert_eq!(debt.declared_by, "lead");
        let serialized = serde_json::to_value(debt).unwrap();
        assert_eq!(
            serialized.get("patchset_id"),
            Some(&serde_json::Value::Null)
        );
    }

    #[test]
    fn incomplete_observations_do_not_prove_arrival_or_debt_growth() {
        let mut unread = backlog(vec![], vec![]);
        unread["collection"]["failures"] = json!([
            {"project": "demo", "component": "ledger", "reason": "unreadable"}
        ]);
        let previous = serde_json::to_value(build_value(
            &unread,
            None,
            &BTreeMap::new(),
            &BTreeMap::new(),
        ))
        .unwrap();
        let mut current = backlog(vec![item("existing.md", "todo", "# Existing")], vec![]);
        current["projects"][0]["debt_owed"] = json!([
            {"change_id": "existing", "effective_missing": "nothing-read"}
        ]);
        let report = build_value(
            &current,
            Some(&previous),
            &BTreeMap::new(),
            &BTreeMap::new(),
        );
        assert_eq!(report.sections.work[0].new_since_previous, None);
        assert_eq!(report.tallies["work"].previous, None);
        assert!(!report.attention.iter().any(|a| a.rule == "debt-grew"));
    }

    #[test]
    fn a_stale_question_and_a_stale_handoff_are_flagged() {
        let mut data = backlog(vec![item("hand.md", "handoff", "# Hand")], vec![]);
        data["projects"][0]["open_questions"] = json!([{
            "file": "d.md", "question": "q-1", "heading": "Which?", "placement": "closing",
            "asked_at": "2026-09-10T00:00:00Z", "disposition": "open", "options": [], "delivery": "delivered"
        }]);
        let report = build_value(&data, None, &BTreeMap::new(), &BTreeMap::new());
        assert_eq!(report.sections.needs_person.len(), 1);
        assert_eq!(report.sections.needs_person[0].age_days, Some(16));
        let rules: Vec<_> = report
            .attention
            .iter()
            .map(|entry| entry.rule.name())
            .collect();
        assert!(rules.contains(&"stale-question".to_string()), "{rules:?}");
        assert!(rules.contains(&"stale-handoff".to_string()), "{rules:?}");
    }

    fn keys(plan: Option<(&str, &str)>, digest: &str) -> BriefKeys {
        BriefKeys {
            plan: plan.map(|(plan, slice)| (plan.to_string(), slice.to_string())),
            digest: digest.to_string(),
        }
    }

    #[test]
    fn open_changes_sharing_a_brief_are_one_fact_per_group() {
        let mut briefs = BTreeMap::new();
        briefs.insert("a-1".to_string(), keys(Some(("p.md", "s")), "sha256:x"));
        briefs.insert("b-2".to_string(), keys(Some(("p.md", "s")), "sha256:x"));
        briefs.insert("c-3".to_string(), keys(Some(("p.md", "t")), "sha256:y"));
        briefs.insert("d-4".to_string(), keys(Some(("q.md", "u")), "sha256:y"));
        briefs.insert("e-5".to_string(), keys(Some(("q.md", "v")), "sha256:z"));
        let facts = shared_briefs("demo", &briefs);
        let facts: Vec<_> = facts
            .iter()
            .map(|fact| (fact.subject.as_str(), fact.evidence.as_str()))
            .collect();
        assert_eq!(
            facts,
            vec![
                (
                    "a-1, b-2",
                    "open changes a-1, b-2 share brief digest `sha256:x` and plan `p.md` slice `s`"
                ),
                (
                    "c-3, d-4",
                    "open changes c-3, d-4 share brief digest `sha256:y`"
                ),
            ]
        );
    }

    #[test]
    fn a_plan_without_a_slice_shares_only_by_digest() {
        let mut briefs = BTreeMap::new();
        briefs.insert("a-1".to_string(), keys(None, "sha256:x"));
        briefs.insert("b-2".to_string(), keys(None, "sha256:y"));
        assert!(shared_briefs("demo", &briefs).is_empty());
    }

    #[test]
    fn shared_briefs_reach_the_report_as_attention() {
        let mut facts = LedgerFacts::default();
        for id in ["a-1", "b-2"] {
            facts.open.insert(id.into(), (id.into(), 1));
            facts
                .open_briefs
                .insert(id.into(), keys(Some(("p.md", "s")), id));
        }
        let mut ledgers = BTreeMap::new();
        ledgers.insert("/journals/demo".to_string(), facts);
        let report = build_value(&backlog(vec![], vec![]), None, &BTreeMap::new(), &ledgers);
        let shared: Vec<_> = report
            .attention
            .iter()
            .filter(|entry| entry.rule == Rule::SharedPlanSlice)
            .collect();
        assert_eq!(shared.len(), 1, "{:?}", report.attention);
        assert_eq!(shared[0].project, "demo");
        assert_eq!(shared[0].subject, "a-1, b-2");
    }

    #[test]
    fn the_help_lists_every_rule_the_report_emits() {
        let help = rules_help();
        for rule in <Rule as clap::ValueEnum>::value_variants() {
            let name = rule.name();
            let line = help
                .lines()
                .find(|line| line.split_whitespace().next() == Some(name.as_str()))
                .unwrap_or_else(|| panic!("{name} missing from:\n{help}"));
            assert!(line.trim().len() > name.len(), "{name} has no description");
            assert_eq!(
                serde_json::to_value(rule).unwrap(),
                Value::String(name.clone()),
                "the serialized rule and its help name agree"
            );
        }
        assert_eq!(
            help.lines().skip(1).count(),
            <Rule as clap::ValueEnum>::value_variants().len()
        );
        for (line, days) in [
            ("stale-question", STALE_QUESTION_DAYS),
            ("stale-handoff", STALE_HANDOFF_DAYS),
            ("stale-no-patchset", STALE_NO_PATCHSET_DAYS),
        ] {
            let line = help.lines().find(|l| l.contains(line)).unwrap();
            assert!(
                line.contains(&format!("longer than {days} days")),
                "{line} states the threshold the rule applies"
            );
        }
    }
}
