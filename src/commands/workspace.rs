//! Cross-repository aggregation and rebase advice for a lead working across
//! many change ledgers. All read-only: no store is ever created while
//! scanning, and `restack` only prints commands — arc never rewrites branches.

mod gates;
mod reconcile;
mod report;
mod watch;

use super::*;
use crate::perf::Counted;
use anyhow::ensure;
use serde::Serialize;

mod backlog;
mod inventory;
mod listing;
mod report_command;
mod restacking;
mod retirement;
mod scope;
use backlog::*;
use inventory::*;
use listing::*;
use report_command::*;
pub use restacking::*;
use retirement::*;
use scope::*;

/// Quote one value as a single POSIX shell argument.
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Render a parsed cutoff without discarding the precision that selected the
/// journal rows. UTC is rendered with `Z` so the value is accepted by the same
/// parser when a report's detail command is replayed.
fn normalized_cutoff(cutoff: chrono::DateTime<chrono::Utc>) -> String {
    cutoff.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true)
}

/// Only Git's explicit non-repository answer means there is no fork namespace.
/// A directory whose common Git directory resolves is a repository, and that
/// answer is the one later readers of the same directory share.
pub(super) fn has_git_repository(anchor: &Path) -> Result<bool> {
    if crate::gitio::common_dir(anchor).is_ok() {
        return Ok(true);
    }
    ask_git_repository(anchor)
}

fn ask_git_repository(anchor: &Path) -> Result<bool> {
    let output = crate::gitio::git_command()
        .args(["rev-parse", "--git-common-dir"])
        .env("LC_ALL", "C")
        .current_dir(anchor)
        .counted_output()
        .with_context(|| format!("cannot inspect Git repository at {}", anchor.display()))?;
    if output.status.success() {
        return Ok(true);
    }
    if crate::gitio::reports_no_repository(&output) {
        return Ok(false);
    }
    let diagnostic = String::from_utf8_lossy(&output.stderr);
    anyhow::bail!(
        "cannot inspect Git repository at {}: {}",
        anchor.display(),
        diagnostic.trim()
    )
}

pub enum WorkspaceView {
    Gates {
        scope: WorkspaceScope,
        show_retired: bool,
    },
    List,
    Inbox {
        scope: WorkspaceScope,
    },
    Inventory {
        scope: WorkspaceScope,
        storage: StorageSelection,
        show_retired: bool,
    },
    Pins {
        scope: WorkspaceScope,
    },
    Progress {
        scope: WorkspaceScope,
        plain: bool,
    },
    Milestones {
        scope: WorkspaceScope,
        plain: bool,
    },
    Backlog {
        since: Option<String>,
        items: bool,
        active: bool,
        all: bool,
        scope: WorkspaceScope,
        show_unreachable: bool,
        show_retired: bool,
        rank_by: RankBasis,
    },
    Reconcile {
        scope: WorkspaceScope,
        show_retired: bool,
        limit: usize,
    },
    Report {
        scope: WorkspaceScope,
        previous: Option<PathBuf>,
        show_retired: bool,
        library: bool,
        progress: bool,
        milestones: bool,
    },
    Watch {
        scope: WorkspaceScope,
        previous: Option<PathBuf>,
        show_retired: bool,
        library: bool,
        progress: bool,
        milestones: bool,
    },
    Retire {
        project: String,
        reason: String,
        archive_unresolved: bool,
        dry_run: bool,
    },
    Restore {
        project: String,
        reason: String,
    },
}

/// The fact `workspace backlog` ranks projects by, descending. Every row
/// carries each of them as its own field, so choosing one never changes what
/// the others say.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum RankBasis {
    /// Verdicts owed plus decisions waiting on a person: the project's
    /// blocking facts. Coverage obligations are not blocking and are not
    /// counted here.
    Blocking,
    /// Primary work waiting to be picked up.
    Availability,
    /// Coverage obligations owed on shipped work.
    Coverage,
}

impl RankBasis {
    fn as_str(self) -> &'static str {
        match self {
            Self::Blocking => "blocking",
            Self::Availability => "availability",
            Self::Coverage => "coverage",
        }
    }

    fn value(self, project: &ProjectBacklog) -> usize {
        match self {
            Self::Blocking => project.blocking,
            Self::Availability => project.availability,
            Self::Coverage => project.coverage,
        }
    }
}

/// Which stores a workspace reconciliation reads. The choice is explicit so a
/// consumer never has to infer from a missing row whether work finished or was
/// shelved.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum StorageSelection {
    /// The hot journal directory only.
    Hot,
    /// The cold archive only.
    Archived,
    /// Both stores, each row naming the one it came from.
    All,
}

impl StorageSelection {
    fn stores(self) -> &'static [bool] {
        match self {
            Self::Hot => &[false],
            Self::Archived => &[true],
            Self::All => &[false, true],
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Hot => "hot",
            Self::Archived => "archived",
            Self::All => "all",
        }
    }
}

pub enum WorkspaceScope {
    Global,
    Under(PathBuf),
}

/// The resolved shape of one backlog query, kept so the detail hint can name
/// the command that reproduces it exactly. `ResolvedWorkspaceScope` holds a
/// path it owns; this borrows the resolution the report already built.
enum BacklogScopeRef {
    Global,
    Under(String),
}

struct BacklogSelection {
    scope: BacklogScopeRef,
    /// The parsed cutoff in replayable RFC 3339 form, when one was supplied.
    since: Option<String>,
    active: bool,
    show_unreachable: bool,
    show_retired: bool,
    /// The ranking basis the report used. The replay names it when it is not
    /// the default, so repeating the footer cannot silently reorder rows.
    rank_by: &'static str,
}

/// How the journal tiers in this report were selected: the boundary, what the
/// counts mean, and where the undated rows went.
#[derive(Serialize)]
struct JournalSelection {
    /// The cutoff, normalized to RFC 3339 with accepted fractional precision;
    /// null reports the whole queue.
    since: Option<String>,
    /// `arrivals` under a cutoff, `outstanding` without.
    journal_counts: &'static str,
    /// Whether a cutoff is active — exactly `since.is_some()`, carried as a
    /// field so a consumer need not re-derive presence from a nullable.
    includes_unknown_time: bool,
}

impl BacklogSelection {
    /// The command that re-runs this report as itemized JSON. The expanded
    /// form carries the resolved scope — explicit `--under` for a scoped
    /// query, `--global` otherwise — because the bare guide's examples do not
    /// say where a `--here` report would look if typed elsewhere. Every value
    /// supplied to the shell is quoted, including the normalized cutoff.
    fn detail_command(&self) -> String {
        let mut parts = vec!["arc workspace backlog".to_string()];
        match &self.scope {
            BacklogScopeRef::Global => parts.push("--global".to_string()),
            BacklogScopeRef::Under(path) => parts.push(format!("--under {}", shell_quote(path))),
        }
        if let Some(since) = &self.since {
            parts.push(format!("--since {}", shell_quote(since)));
        }
        if self.active {
            parts.push("--active".to_string());
        }
        if self.show_unreachable {
            parts.push("--unreachable".to_string());
        }
        if self.show_retired {
            parts.push("--retired".to_string());
        }
        if self.rank_by != RankBasis::Blocking.as_str() {
            parts.push(format!("--rank-by {}", self.rank_by));
        }
        parts.push("--items --json".to_string());
        parts.join(" ")
    }
}

pub fn workspace(ctx: &Ctx, view: WorkspaceView, json: bool) -> Result<i32> {
    match view {
        WorkspaceView::Gates {
            scope,
            show_retired,
        } => gates::report(scope, show_retired, json),
        WorkspaceView::List => workspace_list(&workspace_stores()?, json).map(|()| 0),
        WorkspaceView::Inbox { scope } => workspace_inbox(ctx, scope, json).map(|()| 0),
        WorkspaceView::Inventory {
            scope,
            storage,
            show_retired,
        } => workspace_inventory(ctx, scope, storage, show_retired, json),
        WorkspaceView::Pins { scope } => workspace_pins(scope, json),
        WorkspaceView::Progress { scope, plain } => {
            let scope = ResolvedWorkspaceScope::resolve(scope)?;
            super::progress::workspace(
                |anchor| scope.includes(anchor),
                scope.view(),
                super::progress::Form::of(plain, json),
            )
        }
        WorkspaceView::Milestones { scope, plain } => {
            let scope = ResolvedWorkspaceScope::resolve(scope)?;
            super::milestone::workspace(
                |anchor| scope.includes(anchor),
                scope.view(),
                super::progress::Form::of(plain, json),
            )
        }
        WorkspaceView::Backlog {
            since,
            items,
            active,
            all,
            scope,
            show_unreachable,
            show_retired,
            rank_by,
        } => workspace_backlog(
            ctx,
            since.as_deref(),
            items,
            active,
            all,
            scope,
            Listed {
                unreachable: show_unreachable,
                retired: show_retired,
            },
            rank_by,
            json,
        ),
        WorkspaceView::Reconcile {
            scope,
            show_retired,
            limit,
        } => reconcile::report(scope, show_retired, limit, json),
        WorkspaceView::Report {
            scope,
            previous,
            show_retired,
            library,
            progress,
            milestones,
        } => workspace_report(
            ctx,
            scope,
            previous.as_deref(),
            show_retired,
            RowRead {
                ranges: false,
                items: true,
                library,
                progress,
                series_summary: false,
                milestones,
            },
            json,
        ),
        WorkspaceView::Watch {
            scope,
            previous,
            show_retired,
            library,
            progress,
            milestones,
        } => watch::watch(
            ctx,
            scope,
            previous.as_deref(),
            show_retired,
            RowRead {
                ranges: false,
                items: true,
                library,
                progress,
                series_summary: false,
                milestones,
            },
        ),
        WorkspaceView::Retire {
            project,
            reason,
            archive_unresolved,
            dry_run,
        } => workspace_retire(ctx, &project, &reason, archive_unresolved, dry_run, json),
        WorkspaceView::Restore { project, reason } => {
            workspace_restore(ctx, &project, &reason, json)
        }
    }
}

/// What to say when the rollup has no repository to show.
///
/// Printing nothing is the same shape as a command that died with its output
/// swallowed, and this rollup used to refuse loudly when it could not run. But
/// an empty rollup is not proof of an empty registry: a project with no ledger,
/// or one whose journal points somewhere gone, is registered and still
/// contributes no store. Claiming "nothing is registered" there would replace
/// silence with something worse — a confident false statement.
fn nothing_found() -> String {
    nothing_found_message(registered_projects())
}

/// How many projects the registry holds and the journal root it was read
/// from, or why it could not be read.
fn registered_projects() -> Result<(usize, String)> {
    let cfg = crate::config::load()?;
    let root = crate::registry::journals_root(&cfg).display().to_string();
    Ok((crate::registry::projects(&cfg)?.len(), root))
}

fn nothing_found_message(registered: Result<(usize, String)>) -> String {
    match registered {
        Ok((0, root)) => format!("no projects found: nothing is registered under {root}"),
        Ok((count, _)) => {
            format!("no open changes: {count} project(s) registered, none with a ledger to report")
        }
        Err(error) => format!("no projects found: the registry could not be read: {error:#}"),
    }
}

#[derive(Serialize)]
struct Backlog {
    schema: &'static str,
    scope: BacklogScope,
    /// When this observation ran and over what interval. Sequential
    /// construction — projects are read one after another — means the
    /// timestamp on one project's rows is not the timestamp on another's:
    /// these are the bounds of the reading, not a freshness guarantee, and
    /// no atomic-snapshot claim is made.
    observation: Observation,
    /// The fact the project order was taken from, so a consumer reads the
    /// basis rather than inferring one.
    ordering: Ordering,
    /// What was discovered, selected, skipped, observed empty, observed with
    /// facts, and failed. `discovered = selected + skipped`, and
    /// `selected = empty + non_empty + failed`.
    collection: CollectionManifest,
    /// How the journal tiers were selected: the cutoff, what the counts mean,
    /// and whether undated rows ride inside them. The scope object stands
    /// beside it unchanged.
    selection: JournalSelection,
    summary: BacklogSummary,
    projects: Vec<ProjectBacklog>,
    unreachable: Vec<UnreachableProject>,
    /// Retired registrations in scope, present only under `--retired`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    retired: Vec<RetiredProject>,
}

#[derive(Serialize)]
struct Ordering {
    /// The row field projects are ranked by, highest first. One of
    /// `blocking`, `availability`, or `coverage`.
    basis: &'static str,
    direction: &'static str,
}

/// What the collection observed and what it could not: the boundary every
/// count in the report is relative to, and the failures that make this report
/// partial. A failed project still contributes the components that were read,
/// so a failure never reads as healthy emptiness.
#[derive(Default, Serialize)]
struct CollectionManifest {
    /// Registry projects in the observed universe.
    discovered: usize,
    /// Projects the scope selected for observation.
    selected: usize,
    /// Projects outside the scope.
    skipped: usize,
    /// Selected projects observed with no facts at all.
    empty: usize,
    /// Selected projects observed with at least one fact and no failure.
    non_empty: usize,
    /// Selected projects with at least one failed component, orphaned
    /// anchors included.
    failed: usize,
    /// Retired registrations within the scope. They stand outside
    /// `discovered`: nothing is observed for them, and `--retired` lists them.
    retired: usize,
    /// One entry per failed component; a project may name several.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    failures: Vec<CollectionFailure>,
}

/// Render the collection boundaries every workspace projection shares.
fn render_collection(collection: &CollectionManifest) {
    println!(
        "collection: {} discovered, {} selected ({} skipped); {} non-empty, {} empty, {} failed",
        collection.discovered,
        collection.selected,
        collection.skipped,
        collection.non_empty,
        collection.empty,
        collection.failed
    );
    if collection.retired > 0 {
        println!(
            "retired: {} registrations (--retired lists them)",
            collection.retired
        );
    }
    for failure in &collection.failures {
        println!(
            "  failed {} [{}]: {}",
            failure.project, failure.component, failure.reason
        );
    }
}

#[derive(Clone, Serialize)]
struct CollectionFailure {
    project: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    anchor: Option<String>,
    /// `anchor`, `ledger`, `changes`, `journal`, or `forks`.
    component: &'static str,
    reason: String,
}

/// One component of a project observation that could not be read. The rest of
/// the row still reports what it could.
#[derive(Serialize)]
struct ComponentFailure {
    component: &'static str,
    reason: String,
}

#[derive(Serialize)]
struct BacklogSummary {
    projects: usize,
    needs_review: usize,
    no_patchset: usize,
    debt_owed: usize,
    /// The debt count split by what each obligation says is missing, in
    /// severity order. A workspace total says how much is owed and nothing
    /// about what any of it owes. Derived from each row's effective kind, so
    /// grouping rows by `effective_missing` reproduces this split.
    debt_owed_by_kind: Vec<crate::inbox::DebtKindCount>,
    /// The debt count split by effective importance rank, highest first.
    debt_owed_by_importance: Vec<crate::inbox::DebtImportanceCount>,
    /// Obligations counted under the legacy default: their events recorded
    /// no kind, and the meaning every reader gives them is independent-review
    /// debt. A subset of `debt_owed`, not a separate population.
    legacy_debt_owed: usize,
    /// Unanswered questions sitting on open artifacts across all projects:
    /// decisions a person could settle now.
    decision_questions: usize,
    /// Unanswered questions on consumed, archived, or missing artifacts:
    /// unresolved records, reported but not ranked as waiting decisions.
    unresolved_question_records: usize,
    /// Findings delegated rounds deferred and no later round collected,
    /// across every project.
    deferred: usize,
    /// Active forks across every project. Orientation only: a fork is work
    /// somebody chose to keep unintegrated, not a queue waiting to merge.
    fork_count: usize,
    /// Open workbenches across every project, and those of them untouched
    /// for longer than `journal workbench list` calls stale.
    workbenches: usize,
    stale_workbenches: usize,
    open_items: usize,
    later_items: usize,
    feature_requests: usize,
    pending_transitions: usize,
    /// Journal rows whose filename stamp does not parse, selected into the
    /// tiers above. They ride inside the tier counts — a delta that dropped
    /// what it could not date would under-report — and are counted here so
    /// the inclusion is visible rather than accidental.
    unknown_time_items: usize,
    unreachable: usize,
}

impl BacklogSummary {
    fn derive(projects: &[ProjectBacklog], unreachable: &[UnreachableProject]) -> Self {
        Self {
            projects: projects.len(),
            needs_review: projects
                .iter()
                .map(|project| project.needs_review.len())
                .sum(),
            no_patchset: projects
                .iter()
                .map(|project| project.no_patchset.len())
                .sum(),
            debt_owed: projects.iter().map(|project| project.debt_owed.len()).sum(),
            debt_owed_by_kind: crate::inbox::debt_kind_counts(
                projects
                    .iter()
                    .flat_map(|project| project.debt_owed.iter())
                    .map(|debt| Some(debt.effective_missing)),
            ),
            debt_owed_by_importance: crate::inbox::debt_importance_counts(
                projects
                    .iter()
                    .flat_map(|project| project.debt_owed.iter())
                    .map(|debt| debt.importance),
            ),
            legacy_debt_owed: projects
                .iter()
                .flat_map(|project| project.debt_owed.iter())
                .filter(|debt| debt.missing_basis == DebtMissingBasis::LegacyDefault)
                .count(),
            decision_questions: projects
                .iter()
                .map(|project| project.decision_questions)
                .sum(),
            unresolved_question_records: projects
                .iter()
                .map(|project| project.open_questions.len() - project.decision_questions)
                .sum(),
            fork_count: projects.iter().map(|project| project.fork_count).sum(),
            workbenches: projects
                .iter()
                .map(|project| project.workbenches.len())
                .sum(),
            stale_workbenches: projects
                .iter()
                .flat_map(|project| project.workbenches.iter())
                .filter(|workbench| workbench.is_stale())
                .count(),
            deferred: projects
                .iter()
                .map(|project| project.changes.deferred.len())
                .sum(),
            open_items: projects.iter().map(|project| project.open_items).sum(),
            later_items: projects.iter().map(|project| project.later_items).sum(),
            feature_requests: projects
                .iter()
                .map(|project| project.feature_requests)
                .sum(),
            pending_transitions: projects
                .iter()
                .map(|project| project.pending_transitions)
                .sum(),
            unknown_time_items: projects
                .iter()
                .map(|project| project.unknown_time_items.len())
                .sum(),
            unreachable: unreachable.len(),
        }
    }

    fn render(&self) {
        let pending = if self.pending_transitions > 0 {
            format!(", {} pending transitions", self.pending_transitions)
        } else {
            String::new()
        };
        let unknown = if self.unknown_time_items > 0 {
            format!(", {} unknown-time", self.unknown_time_items)
        } else {
            String::new()
        };
        let legacy = if self.legacy_debt_owed > 0 {
            format!(", {} legacy-untyped", self.legacy_debt_owed)
        } else {
            String::new()
        };
        let questions = if self.unresolved_question_records > 0 {
            format!(
                "; {} decision question(s), {} unresolved record(s)",
                self.decision_questions, self.unresolved_question_records
            )
        } else if self.decision_questions > 0 {
            format!("; {} decision question(s)", self.decision_questions)
        } else {
            String::new()
        };
        let workbenches = match (self.workbenches, self.stale_workbenches) {
            (0, _) => String::new(),
            (open, 0) => format!("; {open} open workbenches"),
            (open, stale) => format!("; {open} open workbenches ({stale} stale)"),
        };
        let importance = if self.debt_owed_by_importance.is_empty() {
            String::new()
        } else {
            format!(
                " [importance: {}]",
                crate::inbox::DebtImportanceCount::render(&self.debt_owed_by_importance)
            )
        };
        println!(
            "summary: {} projects; {} needs-review; {} debt-owed{} ({}){importance}; {} no-patchset; journal {} open, {} later, {} feature-request{pending}{unknown}{questions}{workbenches}; {} deferred; {} unreachable",
            self.projects,
            self.needs_review,
            self.debt_owed,
            legacy,
            crate::inbox::DebtKindCount::render(&self.debt_owed_by_kind),
            self.no_patchset,
            self.open_items,
            self.later_items,
            self.feature_requests,
            self.deferred,
            self.unreachable,
        );
    }
}

/// One change awaiting a verdict, with what a reader needs to judge its age
/// and weight without opening it.
#[derive(Serialize)]
struct ReviewOwed {
    change_id: String,
    recorded_by: String,
    on_behalf_of: Option<String>,
    recorded_model: Option<String>,
    recorded_harness: Option<String>,
    recorded_session: Option<String>,
    /// Patchsets recorded. Always at least one: a change with none is
    /// reported under `no_patchset`, because its next step is work.
    patchsets: usize,
    /// Age of the newest patchset, in days.
    waiting_days: u64,
    /// The verdict a newer patchset superseded, when there was one. Absent
    /// means the change has never been reviewed.
    #[serde(skip_serializing_if = "Option::is_none")]
    superseded_verdict: Option<String>,
    /// Commits the target has taken since the latest patchset's base. Unknown
    /// when either revision cannot be read.
    behind_target: Option<usize>,
    /// Paths changed by both the patchset and target movement since their
    /// shared base. Unknown when either range cannot be read.
    target_path_overlap: Option<Vec<String>>,
}

/// One outstanding review obligation, carrying the facts that decide whether
/// it can be discharged and by whom.
#[derive(Serialize)]
struct DebtOwed {
    change_id: String,
    declared_at: chrono::DateTime<chrono::Utc>,
    age_days: u64,
    /// What the versioned obligation says is missing. Absent on an
    /// obligation declared before the kind was recorded, whose meaning is
    /// independent-review debt.
    #[serde(skip_serializing_if = "Option::is_none")]
    missing: Option<DebtMissing>,
    /// What this report counts the obligation as, whether or not the event
    /// recorded a kind: a legacy shape is independent-review debt by the
    /// meaning every reader already gives it. Grouping rows by this field
    /// reproduces the summary's kind split.
    effective_missing: DebtMissing,
    /// Whether `effective_missing` came from a recorded kind or from the
    /// legacy default.
    missing_basis: DebtMissingBasis,
    /// Whether the obligation carries its kind. An obligation without one
    /// cannot be filtered by what it owes.
    typed: bool,
    /// Effective triage importance rank, orthogonal to deficit kind.
    importance: DebtImportance,
    /// Where `importance` came from (`declared`, `danger`, or `default`).
    importance_source: crate::state::DebtImportanceSource,
    /// What review the shipped work did have, at the coordinates it was cast
    /// at. Absent on the legacy shape.
    #[serde(skip_serializing_if = "Option::is_none")]
    coverage: Option<Vec<DebtCoverage>>,
    /// The read an `ineligible-review` obligation names and why routing did
    /// not count it, as the ledger reads it now. Absent on every other kind.
    #[serde(skip_serializing_if = "Option::is_none")]
    ineligible: Option<crate::state::DebtRead>,
    /// Who set the contract and who answered it. Absent on the legacy shape,
    /// and when nothing was snapshotted.
    #[serde(skip_serializing_if = "Option::is_none")]
    production: Option<DebtProduction>,
    declared_by: String,
    /// The declaration's reason, verbatim.
    reason: String,
    /// Patchset named by the declaration, when one exists.
    #[serde(skip_serializing_if = "Option::is_none")]
    patchset_id: Option<String>,
    on_behalf_of: Option<String>,
    declared_model: Option<String>,
    declared_harness: Option<String>,
    declared_session: Option<String>,
    /// Paths the unreviewed revision changed. Two obligations naming one path
    /// are two unread readings of the same code.
    surfaces: Option<Vec<String>>,
}

/// Where an obligation's effective kind came from.
#[derive(Serialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
enum DebtMissingBasis {
    /// The event recorded a kind; effective_missing is that kind.
    Recorded,
    /// The event predates kinds; effective_missing is the legacy default,
    /// independent-review.
    LegacyDefault,
}

/// Compact summary of one active (unretired) progress series for
/// `workspace backlog` text output and `--active` filtering.
#[derive(Clone, Debug)]
struct ActiveSeriesSummary {
    topic: String,
    title: String,
    complete: usize,
    items: usize,
    in_flight: usize,
    open: usize,
    closed: usize,
}

#[derive(Serialize)]
struct ProjectBacklog {
    #[serde(skip)]
    library: Option<Library>,
    /// The project's active progress series, when the read was asked for
    /// them and the project has any.
    #[serde(skip)]
    progress: Option<serde_json::Value>,
    /// Compact summaries of active (unretired) progress series for backlog
    /// text output and `--active` filtering.
    #[serde(skip)]
    active_series: Vec<ActiveSeriesSummary>,
    /// The project's active milestones, when the read was asked for them and
    /// the project has any.
    #[serde(skip)]
    milestones: Option<serde_json::Value>,
    /// Registry slugs consulted for progress and milestones, including
    /// dependencies hidden by the current state of a prerequisite.
    #[serde(skip)]
    dependencies: BTreeSet<String>,
    project: String,
    anchor: String,
    /// The journal directory this project's questions and items were read
    /// from: the same path `arc journal dir` resolves inside the project.
    journal_dir: String,
    /// The project's blocking facts: verdicts owed plus decisions waiting
    /// on a person. Coverage obligations are not blocking and are counted
    /// apart, so a completed project holding routine debt does not rank as
    /// blocked on a decision.
    blocking: usize,
    /// Primary work waiting to be picked up. The tier counts below it are
    /// the same population, split by kind.
    availability: usize,
    /// Coverage obligations owed on shipped work: the review the work still
    /// owes, not whether work is stuck.
    coverage: usize,
    /// Changes whose next step is a verdict rather than more work: a
    /// patchset exists and no verdict answers it.
    needs_review: Vec<ReviewOwed>,
    /// Open changes carrying no patchset. Their next step is work, so they
    /// are not waiting on a person and do not count as blocked.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    no_patchset: Vec<String>,
    debt_owed: Vec<DebtOwed>,
    open_items: usize,
    later_items: usize,
    feature_requests: usize,
    pending_transitions: usize,
    /// Every open change with the predicate buckets it satisfies, the debt
    /// split by kind, and the outstanding round deferrals: the complete
    /// per-project observation `arc inbox` performs, taken from this
    /// project's checkout. The compact queues stay for the review and debt
    /// facts they carry in detail.
    changes: crate::inbox::Inbox,
    /// This project's selected rows whose stamp does not parse, included in
    /// the tier counts above. Empty without an active cutoff, which counts
    /// everything.
    #[serde(skip_serializing_if = "TierIsEmpty::is_empty")]
    unknown_time_items: Vec<crate::journal::ArtifactEntry>,
    /// Every unanswered question in this project's journal, whatever became
    /// of the artifact it sits on. A question on an open artifact is waiting
    /// on a person; one on a consumed or archived artifact is an unresolved
    /// record, reported rather than silently dropped, and never read as
    /// permission to reopen the artifact.
    open_questions: Vec<crate::journal::WorkspaceQuestion>,
    /// The subset of `open_questions` sitting on open artifacts: waiting
    /// decisions, the count project priority uses.
    decision_questions: usize,
    /// How many active decisions came from the opening half versus the closing
    /// half of their debates, so a reader can tell a premise still unsettled
    /// from a verdict being held open.
    opening_question_count: usize,
    closing_question_count: usize,
    /// Active forks of this project, using the read-only fork projection.
    /// Forks are orientation, never obligation: they add nothing to the
    /// blocked/decision score, and retired forks remain history.
    #[serde(skip_serializing_if = "TierIsEmpty::forks_empty")]
    forks: Vec<crate::commands::fork::ForkEntry>,
    fork_count: usize,
    /// Open workbenches, as `journal workbench list` lists them: working
    /// material in progress, reported in full whatever the cutoff, like
    /// questions and forks.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    workbenches: Vec<crate::journal::WorkbenchRow>,
    /// The primary tier's oldest entry, in days. A one-item queue never looks
    /// like a backlog from inside the project; across projects it is visible.
    oldest_open_days: Option<u64>,
    /// Paths more than one outstanding obligation names, with the changes
    /// naming them. Reviewing one such change is not reviewing that path.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    shared_surfaces: BTreeMap<String, Vec<String>>,
    /// Every artifact behind the counts above, when `--items` asked for
    /// them. The same artifacts the counts are taken over, so the two cannot
    /// disagree. Absent unless asked for.
    #[serde(skip_serializing_if = "Option::is_none")]
    items: Option<BacklogItems>,
    /// Components of this observation that failed. The row still reports
    /// what was read; an empty bucket beside a listed failure is not
    /// evidence of emptiness.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    failures: Vec<ComponentFailure>,
}

/// `skip_serializing_if` needs a path; a one-arm impl names the predicate.
struct TierIsEmpty;

impl TierIsEmpty {
    fn is_empty(tier: &[crate::journal::ArtifactEntry]) -> bool {
        tier.is_empty()
    }

    fn forks_empty(forks: &[crate::commands::fork::ForkEntry]) -> bool {
        forks.is_empty()
    }
}

#[derive(Serialize)]
struct BacklogItems {
    open: Vec<crate::journal::ArtifactEntry>,
    later: Vec<crate::journal::ArtifactEntry>,
    feature_requests: Vec<crate::journal::ArtifactEntry>,
    pending: Vec<crate::journal::ArtifactEntry>,
}

impl ProjectBacklog {
    /// A fork is not an obligation, but its presence is still a project fact
    /// that the workspace report must retain when every obligation tier is
    /// empty. Coverage counts, and so does any change bucket: a completed
    /// project's routine debt, a held-only change, and an uncollected
    /// deferred round are each a real row even when nothing is blocking.
    fn is_empty(&self) -> bool {
        self.blocking == 0
            && self.coverage == 0
            && !inbox_has_rows(&self.changes)
            && self.no_patchset.is_empty()
            && self.active_series.is_empty()
            && self.open_items == 0
            && self.later_items == 0
            && self.feature_requests == 0
            && self.pending_transitions == 0
            && self.open_questions.is_empty()
            && self.fork_count == 0
            && self.workbenches.is_empty()
    }

    /// Whether this project holds live active work: open changes, active
    /// progress series, or open workbenches. Historical review debt alone
    /// does not qualify.
    fn has_active_work(&self) -> bool {
        !self.needs_review.is_empty()
            || !self.no_patchset.is_empty()
            || !self.changes.needs_review.is_empty()
            || !self.changes.opened.is_empty()
            || !self.changes.iterating.is_empty()
            || !self.changes.changes_requested.is_empty()
            || !self.changes.ready_to_integrate.is_empty()
            || !self.changes.blocked.is_empty()
            || !self.changes.held.is_empty()
            || !self.changes.in_progress.is_empty()
            || !self.changes.stalled.is_empty()
            || !self.changes.unclassified.is_empty()
            || !self.changes.deferred.is_empty()
            || !self.active_series.is_empty()
            || !self.workbenches.is_empty()
    }
}

/// A registration retired with `arc workspace retire`, listed on request.
#[derive(Serialize)]
struct RetiredProject {
    slug: String,
    journal_dir: String,
    /// When, why, by whom, and the anchor it was retired from.
    #[serde(flatten)]
    retirement: crate::journal::Retirement,
}

impl RetiredProject {
    fn of(project: &crate::registry::Project, retirement: &crate::journal::Retirement) -> Self {
        Self {
            slug: project.slug.clone(),
            journal_dir: project.journal_dir.display().to_string(),
            retirement: retirement.clone(),
        }
    }

    fn render(&self) {
        println!(
            "  {}  retired {}: {}",
            self.slug,
            self.retirement.retired_at,
            self.retirement
                .reason
                .as_deref()
                .unwrap_or("no reason recorded")
        );
        println!("    journal: {}", self.journal_dir);
    }
}

#[derive(Serialize)]
struct UnreachableProject {
    slug: String,
    journal_dir: String,
    anchor: Option<String>,
    reason: &'static str,
}

/// Whether an anchor sits where probes and scratch sessions live — the
/// system temporary directory, `/var/tmp`, or any `scratchpad` directory — so
/// its disappearance is housekeeping rather than lost work.
pub(super) fn is_temporary_or_scratch_anchor(anchor: &Path) -> bool {
    anchor.starts_with(std::env::temp_dir())
        || anchor.starts_with("/var/tmp")
        || anchor
            .components()
            .any(|component| component.as_os_str() == "scratchpad")
}

impl UnreachableProject {
    fn is_temporary_or_scratch(&self) -> bool {
        self.anchor
            .as_deref()
            .is_some_and(|anchor| is_temporary_or_scratch_anchor(Path::new(anchor)))
    }

    fn render(&self) {
        println!("  {}  {}", self.slug, self.reason);
        println!("    journal: {}", self.journal_dir);
        println!("    adopt from the project's new location: arc journal rebind <dir>");
        println!(
            "    or, if the project is gone: arc workspace retire {} --reason <text>",
            self.journal_dir
        );
    }
}

fn identity_text(
    verb: &str,
    actor: &str,
    on_behalf_of: Option<&str>,
    model: Option<&str>,
    harness: Option<&str>,
    session: Option<&str>,
) -> String {
    let mut parts = vec![format!("{verb} by {actor}")];
    if let Some(subject) = on_behalf_of {
        parts.push(format!("for {subject}"));
    }
    parts.push(crate::coordinate::display_model(
        harness,
        model,
        session,
        crate::coordinate::ModelStyle::Coordinate,
    ));
    if let Some(harness) = harness {
        parts.push(format!("via {harness}"));
    }
    if let Some(session) = session {
        parts.push(format!("session {session}"));
    }
    parts.join(", ")
}

/// How many shared paths the text view names before it starts counting.
const SHARED_SURFACES_SHOWN: usize = 3;
/// Default caps per project in `arc workspace backlog` text output (uncapped with `--all`).
const BACKLOG_CHANGES_DEFAULT_LIMIT: usize = 8;
const BACKLOG_SERIES_DEFAULT_LIMIT: usize = 5;
const BACKLOG_QUESTIONS_DEFAULT_LIMIT: usize = 5;
const BACKLOG_DEBT_DEFAULT_LIMIT: usize = 3;
const BACKLOG_SHARED_SURFACE_CHANGES_LIMIT: usize = 5;

/// The wire spelling of a serde enum, so the report never carries a second
/// hand-written copy of a name the model already defines.
fn wire_name<T: Serialize>(value: &T) -> Option<String> {
    serde_json::to_value(value)
        .ok()?
        .as_str()
        .map(str::to_owned)
}

/// Whole days between two instants, floored, and never negative: a clock that
/// disagrees with a recorded stamp must not read as a negative age.
fn days_between(from: chrono::DateTime<chrono::Utc>, to: chrono::DateTime<chrono::Utc>) -> u64 {
    (to - from).num_days().max(0) as u64
}

/// The attention rules `arc workspace report` can emit, one line each.
pub fn report_rules_help() -> String {
    report::rules_help()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_rollup_names_what_it_counted() {
        assert_eq!(
            nothing_found_message(Ok((0, "/journals".to_string()))),
            "no projects found: nothing is registered under /journals"
        );
        assert_eq!(
            nothing_found_message(Ok((2, "/journals".to_string()))),
            "no open changes: 2 project(s) registered, none with a ledger to report"
        );
    }

    #[test]
    fn an_empty_rollup_names_why_it_could_not_count() {
        let failure = anyhow::anyhow!("malformed config.toml").context("cannot read the file");
        assert_eq!(
            nothing_found_message(Err(failure)),
            "no projects found: the registry could not be read: cannot read the file: malformed config.toml"
        );
    }
}
