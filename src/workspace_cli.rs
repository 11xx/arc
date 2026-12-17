//! Workspace command arguments and help.

use crate::commands;
use clap::Subcommand;
use std::path::PathBuf;

#[derive(Subcommand)]
pub(crate) enum WorkspaceCmd {
    /// Gate declarations and landing costs, ranked by paid time in 30 days,
    /// from each registered project's own ledger
    ///
    /// Uses --under/--here/--global scope and the workspace collection manifest.
    /// Retired registrations are counted without observation; --retired lists them.
    /// Unreachable registrations and unreadable gates or ledgers are named, retaining
    /// readable rows and exiting 16 on partial collection. Lists budgets and declared totals,
    /// and preparation, arc's own time and landing time beside gate time. Records no events; append policy need not parse. JSON: arc-workspace-gates/1.
    Gates {
        /// Report only projects beneath this canonical path
        #[arg(long, value_name = "PATH", conflicts_with_all = ["here", "global"])]
        under: Option<PathBuf>,
        /// Report only projects beneath the current directory
        #[arg(long, conflicts_with_all = ["under", "global"])]
        here: bool,
        /// Report every registered project (the default)
        #[arg(long, conflicts_with_all = ["under", "here"])]
        global: bool,
        /// List retired registrations as well as counting them
        #[arg(long)]
        retired: bool,
        /// Emit arc-workspace-gates/1 JSON
        #[arg(long)]
        json: bool,
    },
    /// Per-repo open-change rows across the data_root
    ///
    /// Unreadable changes are named with their errors on stderr; readable changes remain in
    /// the output Records no events; ledger reads do not require a parseable append policy.
    List {
        /// Emit the machine-readable JSON view instead of text
        #[arg(long)]
        json: bool,
    },
    /// The inbox rollup for every registered project, including the count of open
    /// actionable filings untouched for more than 14 days.
    ///
    /// Plain reads record no activity; active claims suppress staleness. Unreadable changes
    /// are named with their errors on stderr; readable changes remain in the output Records
    /// no events; ledger reads do not require a parseable append policy. Recorded producer
    /// models that are missing, placeholders or session ids print as model not recorded.
    /// JSON production identities and review coverage retain raw values with
    /// model_recorded: false; valid models omit the flag.
    Inbox {
        /// Report only projects whose canonical anchor is beneath this path
        #[arg(long, value_name = "PATH", conflicts_with_all = ["here", "global"])]
        under: Option<PathBuf>,
        /// Report only projects beneath the current directory
        #[arg(long, conflicts_with_all = ["under", "global"])]
        here: bool,
        /// Report every registered project, the default when no scope is set
        #[arg(long, conflicts_with_all = ["under", "here"])]
        global: bool,
        /// Emit the machine-readable JSON view instead of text
        #[arg(long)]
        json: bool,
    },
    /// Pinned journal artifacts across projects: each project's standing
    /// references as `arc journal pins` lists them, grouped by project, with
    /// the operator journal's last when no scope narrows the view.
    ///
    /// It accepts the same `--under`/`--here`/`--global` scope. Retired
    /// registrations are skipped. A journal that cannot be read is named on
    /// stderr and the command exits 16, keeping the projects it did read.
    /// Versioned `arc-workspace-pins/1`. Records no events.
    Pins {
        /// Report only projects whose canonical anchor is beneath this path
        #[arg(long, value_name = "PATH", conflicts_with_all = ["here", "global"])]
        under: Option<PathBuf>,
        /// Report only projects beneath the current directory
        #[arg(long, conflicts_with_all = ["under", "global"])]
        here: bool,
        /// Report every registered project and the operator journal, the
        /// default when no scope is set
        #[arg(long, conflicts_with_all = ["under", "here"])]
        global: bool,
        /// Emit the machine-readable JSON view instead of text
        #[arg(long)]
        json: bool,
    },
    /// Every project's active progress series, each in full in the forms
    /// `arc progress` prints, grouped by project.
    ///
    /// It accepts the same `--under`/`--here`/`--global` scope. Retired
    /// registrations are skipped; relations are named without reading the
    /// related series, which the workspace lists in its own project, and a
    /// relation is `mutual` when the series it names was read here and
    /// relates back, absent when that series was not read. A
    /// journal or ledger that cannot be read is named on stderr and the
    /// command exits 16, keeping the projects it did read. Versioned
    /// `arc-workspace-progress/1`. Records no events.
    Progress {
        /// Report only projects whose canonical anchor is beneath this path
        #[arg(long, value_name = "PATH", conflicts_with_all = ["here", "global"])]
        under: Option<PathBuf>,
        /// Report only projects beneath the current directory
        #[arg(long, conflicts_with_all = ["under", "global"])]
        here: bool,
        /// Report every registered project, the default when no scope is set
        #[arg(long, conflicts_with_all = ["under", "here"])]
        global: bool,
        /// Print the complete text, one fact per line and never painted,
        /// instead of the terminal view
        #[arg(long, conflicts_with = "json")]
        plain: bool,
        /// Emit the machine-readable JSON view instead of text
        #[arg(long)]
        json: bool,
    },
    /// Every project's active milestones, grouped by project in the forms
    /// `arc milestone` prints.
    ///
    /// Accepts the same `--under`/`--here`/`--global` scope. Retired
    /// registrations are skipped. A journal or ledger that cannot be read is
    /// named on stderr and the command exits 16, keeping the projects it did
    /// read. Versioned `arc-workspace-milestones/1`. Records no events.
    Milestones {
        /// Report only projects whose canonical anchor is beneath this path
        #[arg(long, value_name = "PATH", conflicts_with_all = ["here", "global"])]
        under: Option<PathBuf>,
        /// Report only projects beneath the current directory
        #[arg(long, conflicts_with_all = ["under", "global"])]
        here: bool,
        /// Report every registered project, the default when no scope is set
        #[arg(long, conflicts_with_all = ["under", "here"])]
        global: bool,
        /// Print line-oriented text, never painted, instead of the terminal view
        #[arg(long, conflicts_with = "json")]
        plain: bool,
        /// Emit the machine-readable JSON view (`arc-workspace-milestones/1`)
        #[arg(long)]
        json: bool,
    },
    /// Every artifact across the selected stores, each with why it is where it is: present,
    /// terminal, archived, or superseded.
    ///
    /// It accepts the same `--under`/`--here`/`--global` scope, reports the same collection
    /// manifest, exits 16 on a partial collection, and is versioned
    /// `arc-workspace-inventory/2`. A retired registration is counted as
    /// `collection.retired`, never observed or failed. Records no events; ledger reads do
    /// not require a parseable append policy.
    Inventory {
        /// Read the hot journal directory, the cold archive, or both
        #[arg(long, value_enum, default_value_t = commands::StorageSelection::Hot)]
        storage: commands::StorageSelection,
        /// List retired registrations in scope. Without it they are only
        /// counted, as `collection.retired`
        #[arg(long)]
        retired: bool,
        /// Report only projects whose canonical anchor is beneath this path
        #[arg(long, value_name = "PATH", conflicts_with_all = ["here", "global"])]
        under: Option<PathBuf>,
        /// Report only projects beneath the current directory
        #[arg(long, conflicts_with_all = ["under", "global"])]
        here: bool,
        /// Report every registered project, the default when no scope is set
        #[arg(long, conflicts_with_all = ["under", "here"])]
        global: bool,
        /// Emit the machine-readable JSON view instead of text
        #[arg(long)]
        json: bool,
    },
    /// Ledger and journal backlog across every project, ranked by what is blocked on a
    /// decision rather than on work.
    ///
    /// Default text output puts active work first per project (open changes, active
    /// progress series, open workbenches, unanswered questions, and journal counts)
    /// and summarizes historical `debt-owed` at the bottom behind a bounded preview.
    /// Pass `--active` to keep only projects with active open changes, active progress
    /// series, or open workbenches (omitting debt-only projects and debt rows); pass
    /// `--all` to expand all change lists, active series, questions, and debt-owed rows.
    ///
    /// Debt rows carry their verbatim `reason` and optional `patchset_id`, and list only
    /// debt that is owed: one declared on a change that has not integrated, or already
    /// discharged, is not backlog. Each project lists its open workbenches with purpose,
    /// size, age and staleness, as `journal workbench list` measures them, whatever
    /// `--since` says. A partial collection keeps the projects it did read,
    /// names each failure, and exits 16. A retired registration is counted as
    /// `collection.retired`, never observed, failed, or unreachable Change observations
    /// name unreadable changes with their errors on stderr and retain readable changes
    /// Records no events; ledger reads do not require a parseable append policy. Recorded
    /// producer models that are missing, placeholders or session ids print as model not
    /// recorded. JSON production identities and review coverage retain raw values with
    /// model_recorded: false; valid models omit the flag.
    Backlog {
        /// Count only journal items filed at or after this journal stamp
        /// (20260101T000000Z) or RFC 3339 timestamp, so the tiers read as
        /// arrivals rather than as what is outstanding. Changes awaiting a
        /// verdict and debt are always reported in full: a blocker
        /// matters more the longer it has been one
        #[arg(long)]
        since: Option<String>,
        /// Name every actionable artifact and pending transition successor.
        /// Pending successors supply no actionable counts.
        #[arg(long)]
        items: bool,
        /// Show only projects with active open changes, active progress series,
        /// or open workbenches, omitting historical-debt-only projects and debt rows
        #[arg(long)]
        active: bool,
        /// Expand full uncapped change lists, active series, questions, and
        /// debt-owed rows in text output
        #[arg(long)]
        all: bool,
        /// Report only projects whose canonical anchor is beneath this path
        #[arg(long, value_name = "PATH", conflicts_with_all = ["here", "global"])]
        under: Option<PathBuf>,
        /// Report only projects beneath the current directory
        #[arg(long, conflicts_with_all = ["under", "global"])]
        here: bool,
        /// Report every registered project, the default when no scope is set
        #[arg(long, conflicts_with_all = ["under", "here"])]
        global: bool,
        /// Name every unreachable journal, including temporary and scratch anchors
        #[arg(long)]
        unreachable: bool,
        /// List retired registrations in scope. Without it they are only
        /// counted, as `collection.retired`
        #[arg(long)]
        retired: bool,
        /// Rank projects by this fact, highest first. Every row carries all
        /// three facts unchanged, so the choice only sets the order
        #[arg(long, value_enum, default_value_t = commands::RankBasis::Blocking)]
        rank_by: commands::RankBasis,
        /// Emit the machine-readable JSON view instead of text
        #[arg(long)]
        json: bool,
    },
    /// Compare recorded filings across explicitly selected project journals
    ///
    /// Choose exactly one scope. Includes hot and cold history, never the operator
    /// journal. Reads no ledgers and follows no foreign paths. Groups show a shared
    /// origin plus item key, a declared common target or repeat feedback at one
    /// owner and route. Equal local keys across owners are hints only. A filename
    /// topic is never a declared key. See arc guide workspace for counts and limits.
    ///
    /// Collection failures and incomplete discovery retain readable facts and exit
    /// 16. Output limits alone do not change the exit code. Missing or omitted
    /// observations leave recurrence unknown. Records no events.
    #[command(visible_alias = "recurrence", group(clap::ArgGroup::new("scope").required(true).args(["here", "under", "global"])))]
    Reconcile {
        /// Select projects beneath this canonical directory
        #[arg(long, value_name = "PATH")]
        under: Option<PathBuf>,
        /// Select projects beneath the current directory
        #[arg(long)]
        here: bool,
        /// Select all registered projects
        #[arg(long)]
        global: bool,
        /// List retired registrations as well as counting them
        #[arg(long)]
        retired: bool,
        /// Maximum groups, hints and occurrences per group, each independently (1–100)
        #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u16).range(1..=100))]
        limit: u16,
        /// Emit arc-workspace-reconcile/1 JSON
        #[arg(long)]
        json: bool,
    },
    /// The backlog classified by named rules: each artifact's status, the
    /// section it belongs to, and the facts that deserve attention. Review-owed
    /// rows carry the effective `kind`, declared `reason`, nullable
    /// `patchset_id`, `declared_at`, and `declared_by`. Open workbenches form
    /// their own section with purpose, size, age and staleness, null when the
    /// listing's walk stopped short. Versioned `arc-workspace-report/3`.
    /// With `--previous`, tallies carry their
    /// earlier values when both collections are complete, new rows are marked
    /// when their project was observed both times, and every artifact that left
    /// the backlog is listed with its recorded reason. The baseline must have
    /// the same schema and scope. Every failed component read, including the
    /// report's ledger read, enters the collection manifest and makes the
    /// command exit 16. A retired registration is counted as
    /// `collection.retired`, never observed or failed, so its missing anchor
    /// neither fails the collection nor raises attention. Attention facts,
    /// listed below by rule, never change the exit code. The report writes
    /// nothing.
    #[command(after_help = commands::report_rules_help())]
    /// Change observations name unreadable changes with their errors on stderr and retain
    /// readable changes
    ///
    /// Records no events; ledger reads do not require a parseable append policy. A separate
    /// provisional integration section carries recipient, age, refusal and reconciliation
    /// evidence. Unfinished transitions have a separate section with refs, event
    /// publication and recovery commands. Debt implementers print as model not recorded
    /// when their model is absent, a placeholder or a session id. JSON retains the raw
    /// implementer beside model_recorded: false; valid models omit the flag.
    Report {
        /// Report only projects whose canonical anchor is beneath this path
        #[arg(long, value_name = "PATH", conflicts_with_all = ["here", "global"])]
        under: Option<PathBuf>,
        /// Report only projects beneath the current directory
        #[arg(long, conflicts_with_all = ["under", "global"])]
        here: bool,
        /// Report every registered project, the default when no scope is set
        #[arg(long, conflicts_with_all = ["under", "here"])]
        global: bool,
        /// An earlier `arc workspace report --json` to compare against
        #[arg(long, value_name = "FILE")]
        previous: Option<PathBuf>,
        /// List retired registrations in scope. Without it they are only
        /// counted, as `collection.retired`
        #[arg(long)]
        retired: bool,
        /// Emit the machine-readable JSON view instead of text
        #[arg(long)]
        json: bool,
        /// Include each project's complete hot and archived journal library in
        /// JSON, with corrected titles, absolute paths, recorded dates and fates.
        /// Rows carry `pinned: true` only while pinned in that project's journal
        #[arg(long)]
        library: bool,
        /// Include each project's active progress series in JSON, each as
        /// `arc workspace progress --json` reports it with no relation's
        /// `mutual` filled (arc guide progress). A project with no active
        /// series carries none
        #[arg(long)]
        progress: bool,
        /// Include each project's active milestones in JSON, as
        /// `arc workspace milestones --json` reports them (arc guide milestones).
        /// A project with no active milestones carries none
        #[arg(long)]
        milestones: bool,
    },
    /// Emit the workspace report as one JSON line, then again each time arc
    /// records something that changes it
    ///
    /// Each line is `arc-workspace-report/3` as `report --json` prints it,
    /// on one line. The watch follows the workspace feed (`arc guide
    /// workspace`): once the feed has been quiet for 250 ms, or 2 s after a
    /// notice, it rereads the named projects. With `--progress` or
    /// `--milestones` it also rereads projects whose series or milestones
    /// depend on a changed journal, ledger or registration. It emits the
    /// report when anything but its observation times changed. The first ledger write for an already
    /// registered project is a notice too, including a directory bound
    /// to a journal before Git was initialized there. Between notices the
    /// watch sleeps on inotify and holds no Git process. When the
    /// feed directory does not yet exist at startup, the watch creates
    /// nothing, observes the nearest existing searchable parent, and attaches
    /// once a writer creates it. When a feed generation cannot be proven
    /// contiguous, notices are lost, or the feed directory or an observed
    /// ancestor is moved or removed, the watch discards held reads, reloads
    /// registrations, and reconciles every project once. If watch coverage of
    /// the feed path cannot be established or reattached, the watch fails with
    /// an error rather than continuing silently detached.
    ///
    /// Only arc's own writes reach the feed. A commit made outside arc, a
    /// moved branch, Git configuration change, or a vanished anchor shows at the next refresh, and
    /// ages count from the read that gave each project's row.
    ///
    /// Each standard input line is one `arc-workspace-watch-request/1` JSON
    /// object carrying `"schema"` and one request: `"previous": FILE`
    /// compares every later report with that earlier report, which must have
    /// the same schema and scope; `"previous": null` stops comparing;
    /// `"refresh": true` forgets every held read and reads every project
    /// again. A request is answered at once. One that cannot be honored is
    /// named on stderr and changes nothing.
    ///
    /// The watch ends, exiting 0, when its standard input closes or its
    /// output loses its reader. A failed read is named on stderr and the
    /// next notice or request reads again; component failures are in each
    /// report's collection manifest, never in the exit code. The watch
    /// writes nothing.
    Watch {
        /// Report only projects whose canonical anchor is beneath this path
        #[arg(long, value_name = "PATH", conflicts_with_all = ["here", "global"])]
        under: Option<PathBuf>,
        /// Report only projects beneath the current directory
        #[arg(long, conflicts_with_all = ["under", "global"])]
        here: bool,
        /// Report every registered project, the default when no scope is set
        #[arg(long, conflicts_with_all = ["under", "here"])]
        global: bool,
        /// An earlier `arc workspace report --json` to compare against from
        /// the start
        #[arg(long, value_name = "FILE")]
        previous: Option<PathBuf>,
        /// List retired registrations in scope. Without it they are only
        /// counted, as `collection.retired`
        #[arg(long)]
        retired: bool,
        /// Include each project's complete hot and archived journal library in
        /// JSON, with corrected titles, absolute paths, recorded dates and fates.
        /// Rows carry `pinned: true` only while pinned in that project's journal;
        /// pinning or unpinning emits a report
        #[arg(long)]
        library: bool,
        /// Include each project's active progress series in JSON, each as
        /// `arc workspace progress --json` reports it with no relation's
        /// `mutual` filled (arc guide progress); an item edit or a write to a
        /// linked change emits a report, and a write to a ledger also reads
        /// again each project whose series hold an item linked into it
        #[arg(long)]
        progress: bool,
        /// Include each project's active milestones in JSON, as
        /// `arc workspace milestones --json` reports them (arc guide milestones);
        /// a milestone or track edit emits a report and refreshes projects whose
        /// milestones attach a written project
        #[arg(long)]
        milestones: bool,
    },
    /// Retire a registration whose project is gone, recording why, so the
    /// workspace views stop observing it.
    ///
    /// The registry is derived from journal directories, so a probe
    /// repository, deleted worktree, or scratch directory leaves a
    /// registration whose anchor no longer exists, and every workspace view
    /// counts it as a failed collection. Retiring it appends a `retired`
    /// binding with the reason to the journal's `bindings.jsonl`; the
    /// directory, its events, its cold archive, and any ledger stay where
    /// they are. `backlog`, `report`, and `inventory` then count it as
    /// `collection.retired` instead of a failure and list it under
    /// `--retired`; `list` and `inbox` skip it.
    ///
    /// It first shows what the project still holds: unconsumed actionable
    /// artifacts (with their open questions), open claims, unfinished
    /// transitions or storage moves, open workbenches with their purpose, size
    /// and age, and the open changes and owed debts of a ledger kept under
    /// `data_root` (a ledger inside the project's Git directory went with the
    /// anchor). An open workbench refuses nothing: it stays in the journal
    /// directory with its records, where `ARC_JOURNAL_DIR` reaches it. It
    /// refuses while the anchor exists, a
    /// ledger holds open changes or owed debts, a transition or storage move
    /// is unfinished, or a claim is active. Unresolved artifacts refuse it
    /// unless `--archive-unresolved` moves each to the cold archive, shelved
    /// as `unresolved` with the reason as its note and its expired claims
    /// ended. The final check and the binding share the journal's events
    /// lock, so an artifact filed meanwhile refuses the retirement. A refusal
    /// writes nothing and exits 1.
    ///
    /// History stays readable: with `ARC_JOURNAL_DIR` naming the journal
    /// directory, `arc journal show <file>` reads hot, then archived
    /// artifacts, and `arc journal events` streams the log, from any
    /// directory. `arc workspace restore` ends the retirement, and so
    /// does any journal write from a checkout that resolves to this journal,
    /// which re-registers it; archived artifacts stay archived until
    /// `arc journal unarchive`. Versioned `arc-workspace-retirement/1`.
    Retire {
        /// The registration: its journal directory, slug, or anchor
        project: String,
        /// Why it is retired, recorded with the retirement and as the note on
        /// every artifact it archives
        #[arg(long)]
        reason: String,
        /// Shelve unresolved artifacts in the cold archive with the retirement
        /// instead of refusing
        #[arg(long)]
        archive_unresolved: bool,
        /// Show what the registration holds and what would happen; write
        /// nothing. Exits 1 when the retirement would refuse
        #[arg(long)]
        dry_run: bool,
        /// Emit the machine-readable JSON view instead of text
        #[arg(long)]
        json: bool,
    },
    /// End a registration's retirement, recording why.
    ///
    /// The registration is observed again, and counts as unreachable while its anchor is
    /// missing. Artifacts archived with the retirement stay archived; `arc journal
    /// unarchive <file>` in the project's checkout brings each back. A registration that is
    /// not retired refuses and exits 1. Versioned `arc-workspace-retirement/1`.
    Restore {
        /// The registration: its journal directory, slug, or anchor
        project: String,
        /// Why it is restored
        #[arg(long)]
        reason: String,
        /// Emit the machine-readable JSON view instead of text
        #[arg(long)]
        json: bool,
    },
}
