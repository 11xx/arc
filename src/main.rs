#![cfg_attr(test, allow(clippy::disallowed_methods))]

mod approval;
mod artifacts;
mod base_pass;
mod blockers;
mod bundle;
mod candidate;
mod chain;
mod changelog_render;
mod check_timings;
mod child_command;
mod commands;
mod config;
mod confinement;
mod context;
mod coordinate;
mod correspondence;
mod custody;
mod declarations;
mod delivery_closure;
mod exclusive;
mod explain;
mod extent;
mod feed;
mod forge;
mod forge_ingest;
mod forge_observation;
mod forge_round_trip;
mod forge_view;
mod gate_budget;
mod gate_concurrency;
mod gate_diagnostics;
mod gate_overruns;
mod gate_raise;
mod gate_suspension;
mod gate_trailers;
mod gate_work;
mod gates;
mod git_health;
mod gitio;
mod guide;
#[cfg(test)]
mod harness_entry;
mod host;
mod ids;
mod import_authorization;
mod inbox;
mod instruction_counter;
mod intake;
mod integration;
mod interruption;
mod journal;
mod journal_exchange;
mod landing;
mod model;
mod operation_output;
mod operator_corrections;
mod perf;
mod policy;
mod process_group;
mod project;
mod project_command;
mod provisional;
mod received_evidence;
mod registry;
mod relations;
mod render;
mod replica;
mod retention;
mod review_authors;
mod review_clearance;
mod review_context;
mod review_guards;
mod review_independence;
mod review_ladder;
mod rewrite;
mod scope_drift;
mod selection;
mod session_store;
mod siblings;
mod slots;
mod state;
mod status;
mod store;
mod style;
mod terminal;
mod trailers;
mod verification_output;
mod verification_timing;
mod warm_worktree;
mod workspace_cli;
mod worktree_usage;
use workspace_cli::WorkspaceCmd;

use anyhow::{bail, Context, Result};
use clap::parser::ValueSource;
use clap::{ArgMatches, CommandFactory, FromArgMatches, Parser, Subcommand};
use commands::{fork, AnchorArgs, Ctx, ListFormat, QueryArgs};
use model::{
    ActorSource, DebtImportance, DebtMissing, DispositionStatus, ExternalVerdict, GateEvent,
    MessageSeverity, MessageType, ProbePhase, ReviewCause, ReviewQualifier, RunOutcome, Severity,
    Side, Verdict, VerdictRelationKind, VerifyResult,
};
use std::path::{Path, PathBuf};

/// Persistent context and guarded workflow state over plain Git for agentic coding arcs.
///
/// Reconstruct project and workflow context across sessions and harnesses:
/// work in progress, decisions, next steps, and what is safe to integrate.
/// Git owns content and history; arc owns the journal, change ledger,
/// review findings, verification evidence, and guarded integration.
///
/// `--version` prints the release on its first line and the compiled build as
/// `build: <commit> (clean|dirty)`, or `build: unknown`, on a second; `-V`
/// prints the release line alone.
#[derive(Parser)]
#[command(
    name = "arc",
    version,
    about,
    after_help = "Run `arc` with no arguments for the capability map; `arc guide` for indexed depth, or `arc catchup` for live project state.\n\nARC_TRACE=1 writes one arc-perf/1 record of the command's work to stderr at exit; see `arc guide identity-options`."
)]
struct Cli {
    /// Acting identity; see `arc guide identity-options`
    #[arg(long, global = true, hide_short_help = true)]
    actor: Option<String>,
    /// Acting harness; see `arc guide identity-options`
    #[arg(long, global = true, hide_short_help = true, env = "ARC_HARNESS")]
    harness: Option<String>,
    /// Native acting session; see `arc guide identity-options`
    #[arg(long, global = true, hide_short_help = true, env = "ARC_SESSION")]
    session: Option<String>,
    /// Private acting-session link; see `arc guide identity-options`
    #[arg(long, global = true, hide_short_help = true, env = "ARC_SESSION_LINK")]
    session_link: Option<String>,
    /// Declared model and effort; see `arc guide identity-options`
    #[arg(long, global = true, hide_short_help = true)]
    model: Option<String>,
    /// Represented subject; an empty declared model or effort refuses;
    /// see `arc guide identity-options`
    #[arg(
        long = "on-behalf-of",
        global = true,
        hide_short_help = true,
        env = "ARC_ON_BEHALF_OF"
    )]
    on_behalf_of: Option<String>,
    /// Execution boundary; see `arc guide identity-options`
    #[arg(long, global = true, hide_short_help = true, env = "ARC_ROLE")]
    role: Option<String>,
    /// Change selection; see `arc guide identity-options`
    #[arg(
        long = "change",
        id = "change_flag",
        global = true,
        hide_short_help = true
    )]
    change: Option<String>,
    /// Home-directory prefix; see `arc guide identity-options`
    #[arg(
        long,
        global = true,
        hide_short_help = true,
        env = config::SANDBOX_VAR
    )]
    sandbox: Option<String>,
    /// Print one dotted object-key/array-index path from JSON output
    #[arg(long, global = true, hide_short_help = true, conflicts_with = "fields")]
    get: Option<String>,
    /// Print a top-level JSON field subset from JSON output (maps over arrays)
    #[arg(long, global = true, hide_short_help = true, conflicts_with = "get")]
    fields: Option<String>,
    /// Absent prints the bounded capability map.
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ExecutionRole {
    Implementer,
    Reviewer,
    Lead,
}

impl ExecutionRole {
    fn parse(value: Option<&str>) -> Result<Self> {
        match value.map(str::trim) {
            None | Some("") | Some("lead") => Ok(Self::Lead),
            Some("implementer") => Ok(Self::Implementer),
            Some("reviewer") => Ok(Self::Reviewer),
            Some(value) => {
                bail!("invalid execution role {value:?}; expected implementer, reviewer, or lead")
            }
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Implementer => "implementer",
            Self::Reviewer => "reviewer",
            Self::Lead => "lead",
        }
    }
}

#[derive(clap::Args)]
struct AnchorOpts {
    /// File path the comment/finding anchors to
    #[arg(long)]
    path: Option<String>,
    /// Which side of the patchset the anchor targets
    #[arg(long, value_enum, default_value = "head")]
    side: Side,
    /// First anchored line
    #[arg(long)]
    line: Option<u32>,
    /// Last anchored line (defaults to --line)
    #[arg(long)]
    line_end: Option<u32>,
    /// Short context snippet or hunk header (line numbers drift; context survives)
    #[arg(long)]
    context: Option<String>,
}

impl AnchorOpts {
    fn to_args(&self) -> AnchorArgs {
        AnchorArgs {
            path: self.path.clone(),
            side: self.side,
            line_start: self.line,
            line_end: self.line_end,
            context: self.context.clone(),
        }
    }
}

#[derive(clap::Args)]
struct BodyOpts {
    /// Inline body text
    #[arg(long)]
    body: Option<String>,
    /// Read body from file ('-' for stdin)
    #[arg(long)]
    body_file: Option<String>,
}

/// Who a patchset's work belongs to, declared as it is recorded.
#[derive(clap::Args)]
struct AttributionOpts {
    /// Explicitly set the contributors for this patchset. Recording a
    /// patchset while another actor holds a live claim on the change requires
    /// this or --solo. When the invoking actor is absent from the set and
    /// --on-behalf-of is omitted (e.g. adopting an external PR), snapshot
    /// represents the first declared contributor as `on_behalf_of` so the
    /// recording session does not claim authorship. Each is an actor: a
    /// harness:session form requires a nonempty session; a placeholder or a
    /// harness:model form carrying one refuses. A represented contributor
    /// follows the subject rules in `arc guide identity-options`
    #[arg(
        long = "contributors",
        value_name = "ACTOR[,ACTOR...]",
        value_delimiter = ',',
        conflicts_with = "solo"
    )]
    contributors: Option<Vec<String>>,
    /// Record the invoking actor as the sole contributor; a placeholder actor
    /// or a harness:session actor with an empty session refuses
    #[arg(long, conflicts_with = "contributors")]
    solo: bool,
}

/// Cross-links a patchset records to where its work was framed.
#[derive(clap::Args)]
struct LinkOpts {
    /// Journal artifact this patchset was framed by (repeatable): a filename
    /// in this project's journal, or `<journal-dir>::<file>` for one in the
    /// journal at the absolute `<journal-dir>` another project's `arc journal
    /// dir` prints. The link records the reference as given. Its body digest
    /// is read from the owning journal when the patchset is recorded, and a
    /// name that resolves to no artifact is refused naming each other known
    /// journal that holds it; a path is refused naming the reference that
    /// resolves it. Given once or more, only the flagged artifacts are
    /// linked, `via: flag`.
    /// Omitted, the patchset links the artifact the change was opened from
    /// (`via: begin`) and the plan its brief names (`via: brief`), one link
    /// per file, a file named by both linked once as `begin`; a default that
    /// no longer resolves is left out with a warning on stderr. A rerun at an
    /// unchanged head with neither this nor --thread keeps existing links
    #[arg(long = "journal-ref", value_name = "FILE")]
    journal_ref: Vec<String>,
    /// External thread this work belongs to, as SCHEME:ID. Arc stores the
    /// identifiers and never fetches or resolves them
    #[arg(long, value_name = "SCHEME:ID")]
    thread: Option<String>,
}

/// CLI spelling of `KeptKind`, kept separate so clap's value names stay a
/// surface decision rather than leaking the ledger's serde spelling.
#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum KeptKindArg {
    Verified,
    Rejected,
    Constraint,
    Hypothesis,
}

impl From<KeptKindArg> for model::KeptKind {
    fn from(value: KeptKindArg) -> Self {
        match value {
            KeptKindArg::Verified => model::KeptKind::Verified,
            KeptKindArg::Rejected => model::KeptKind::Rejected,
            KeptKindArg::Constraint => model::KeptKind::Constraint,
            KeptKindArg::Hypothesis => model::KeptKind::Hypothesis,
        }
    }
}

/// The role a bound executor served in, as `run bind --executor-role` spells it.
#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum ExecutorRoleArg {
    Implementer,
    Reviewer,
}

impl ExecutorRoleArg {
    fn name(self) -> &'static str {
        match self {
            ExecutorRoleArg::Implementer => "implementer",
            ExecutorRoleArg::Reviewer => "reviewer",
        }
    }
}

/// CLI spelling of delivery export scope (`arc export --scope`).
#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum ExportScopeArg {
    ChangeClosure,
    FullRepository,
}

impl From<ExportScopeArg> for delivery_closure::DeliveryScope {
    fn from(value: ExportScopeArg) -> Self {
        match value {
            ExportScopeArg::ChangeClosure => delivery_closure::DeliveryScope::ChangeClosure,
            ExportScopeArg::FullRepository => delivery_closure::DeliveryScope::FullRepository,
        }
    }
}

#[derive(clap::Args)]
struct ExportCliArgs {
    /// Change to export as a versioned bundle
    change: String,
    /// Output file ('-' for stdout)
    #[arg(long)]
    output: String,
    /// Export only the events after this history checksum, which the
    /// receiving store must already hold. Repository events in the closure
    /// travel in every bundle, even when the change suffix is empty. An
    /// import that changes this exact prefix requires a full export.
    /// Exports stop below the oldest unresolved provisional reservation
    #[arg(long, value_name = "SHA256")]
    since: Option<String>,
    /// Delivery scope: `change-closure` (default verified dependency
    /// closure) or `full-repository` (explicit full repository event
    /// replication)
    #[arg(long, value_enum, default_value_t = ExportScopeArg::ChangeClosure)]
    scope: ExportScopeArg,
    /// Write an `arc-bundle-objects/1` JSON envelope with `schema` and
    /// `objects` fields for a transport
    #[arg(long, value_name = "FILE")]
    objects_json: Option<String>,
    /// Write a self-contained standard Git bundle carrying the closure's
    /// branch, `refs/arc/{tree,keep,retained,provisional}/<change>/*`, and
    /// every remaining listed Git object without modifying refs or ledger
    #[arg(long, value_name = "FILE")]
    git_bundle: Option<String>,
    /// Write the custody sidecar into this new or empty directory
    #[arg(long, value_name = "DIR")]
    custody_dir: Option<String>,
    /// Print an arc-export/1 summary with scope, inventory, git-bundle
    /// metadata, and structured custody counts. Requires --output <FILE>;
    /// the summary goes to stdout
    #[arg(long)]
    json: bool,
}

#[derive(clap::Args)]
struct ImportCliArgs {
    /// Input file ('-' for stdin)
    input: String,
    /// Publishing principal asserted by the authenticated receiving caller
    #[arg(long, requires = "received_sha256")]
    publisher: Option<String>,
    /// SHA256 of the exact received bytes, supplied by the receiving caller
    #[arg(long, requires = "publisher")]
    received_sha256: Option<String>,
    /// Validate and report without writing files, Git objects, events, or refs
    #[arg(long)]
    dry_run: bool,
    /// Import events even when listed Git objects are missing, reporting
    /// each missing OID and role. Evidence requires those objects to arrive
    #[arg(long)]
    provenance_only: bool,
    /// Install this arc-custody-bundle/1 sidecar directory after judging it
    #[arg(long, value_name = "DIR")]
    custody_dir: Option<String>,
    /// Print an arc-import/1 summary with diagnostics and custody counts.
    /// Custody phase is planned, installed or not-supplied. Installed
    /// counts in a planned summary describe the prospective effect
    #[arg(long)]
    json: bool,
}

#[derive(clap::Args)]
struct AcceptCliArgs {
    /// Delivered arc-bundle/6 or /5 file ('-' for stdin)
    input: String,
    /// Existing local branch matching the delivered change branch and latest
    /// patchset head, or its admitted signature-only successor. A rebased
    /// head requires a snapshot on the publishing replica before export;
    /// preserve the implementing actors with --contributors when the
    /// publisher only rebased, export again, and accept the new bundle
    #[arg(long)]
    branch: String,
    /// Authenticated receiving caller's enrolled publishing principal
    #[arg(long)]
    publisher: String,
    /// SHA256 of the exact received bytes
    #[arg(long)]
    received_sha256: String,
    /// Matching clean checkout, or absent path for an owned allocation
    #[arg(long)]
    worktree: Option<PathBuf>,
    /// Signing key override; otherwise use Git's configured key
    #[arg(long)]
    key: Option<String>,
    /// Explicit contributor actors; defaults to the delivered declaration
    #[arg(long, value_delimiter = ',', conflicts_with = "solo")]
    contributors: Option<Vec<String>>,
    /// Declare the acting subject as the sole contributor
    #[arg(long)]
    solo: bool,
    /// Validate and report conditional steps without effects
    #[arg(long)]
    dry_run: bool,
    /// Emit one arc-accept/1 document, including retained effects and readiness
    #[arg(long)]
    json: bool,
    /// Install the arc-custody-bundle/1 sidecar the delivery's bundle binds
    #[arg(long, value_name = "DIR")]
    custody_dir: Option<String>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Read indexed workflow topics or search instruction text without project state
    ///
    /// With no topic, list topic and command-help routes. A topic exceeding
    /// 16,384 bytes lists its exact child routes; --all prints the complete
    /// guide. --search performs literal, case-insensitive search over topics
    /// and command help, showing each matching route once with compact context.
    /// Run-time journal topics are labelled operator or project text; see
    /// `arc guide guide-topics`. Project topics take precedence over operator
    /// topics with the same name. Unknown topics fail with the index route
    /// and up to three suggestions by keyword or spelling.
    /// Reads work outside a repository,
    /// under every role and with broken configuration, recording nothing.
    Guide {
        /// Topic from `arc guide`, including a listed child route
        #[arg(conflicts_with_all = ["all", "search"])]
        topic: Option<String>,
        /// Print the complete workflow guide
        #[arg(long, conflicts_with = "search")]
        all: bool,
        /// Search topics and command help literally, ignoring case
        #[arg(long, value_name = "TEXT", allow_hyphen_values = true)]
        search: Option<String>,
    },
    /// Open a change: create (or adopt) its branch and record its checkout
    ///
    /// The opening event records session-store resolution. An unreadable
    /// Claude subagent directory or child ending records an unresolved
    /// session with the read failure and names no resolved model.
    /// Recordings and child metadata must be regular files; FIFOs are refused
    /// without waiting for writers. A plugin child's ending must name the
    /// parent's native session; a foreign or absent identity records an
    /// unresolved session with the identity failure and no resolved model.
    ///
    /// New branches use [change] checkout (built-in: in-place), overridden by
    /// --worktree or --no-worktree. --adopt records the branch's existing
    /// worktree; it switches this checkout only with explicit --no-worktree
    /// and never creates a worktree.
    ///
    /// Worktree ownership binds to the allocated Git administrative directory
    /// before checkout hooks run. If the registered path changes identity,
    /// the change opens without creation authority and all worktrees are kept.
    /// Worktree post-checkout receives Git's creation arguments (null old
    /// revision, HEAD, 1). Population or hook failure retains the branch and
    /// worktree, removes the unrecorded owner token when its identity matches,
    /// and reports adoption and discard commands without opening a change.
    /// Adoption recovery preserves the opening options and resolved target
    /// and base, attaching option values as --flag=<shell-quoted value> to
    /// preserve leading hyphens. Checkout selection follows the retained branch.
    /// Optional .arc/worktrees.toml preparation runs after population. A
    /// project can combine a fixed --worktree path with path-stable build
    /// storage; compiler freshness remains the project's responsibility.
    /// --slot leases a checkout of the declared [slots] pool instead: the
    /// best-ranked free slot is switched to a new branch at the target, its
    /// retained build kept unless the toolchain identity changed. A slot that
    /// is not owned, clean, detached and free of unlisted ignored paths
    /// refuses and keeps its lease. With no slot available, begin waits up
    /// to 3 s for a running warm before refusing with the slot table. A
    /// shared preparation cache has its own 3 s wait (arc guide slots).
    ///
    /// Without --base, the change derives its base from the local target:
    /// its head, or under --adopt the adopted branch's merge base with it.
    /// When that target lacks commits its configured upstream holds, as the
    /// last fetch left the remote-tracking ref (arc reads local refs only,
    /// never the network), the change still opens and stderr warns, naming
    /// both revisions, the base the change took, and the fix: for a target
    /// strictly behind, the fast-forward (`git merge --ff-only` in the
    /// checkout holding it, or `git fetch . <upstream>:<target>` when none
    /// does); for a diverged one, that no fast-forward exists; then `arc
    /// rebase` onto the moved target.
    /// A target level with or ahead of its upstream, or tracking none, gets
    /// no warning.
    Begin {
        /// Assert a planner (credits a plan another participant implements):
        /// harness:model[#effort] or Name <email>; repeatable. Without a value,
        /// the invoking identity: a declared Name <email> actor's own form,
        /// else the resolved harness:model under a declared or session-derived
        /// actor. Empty segments, unresolved coordinates, placeholders and
        /// session ids refuse. Put the change first when omitting the value;
        /// values naming a repository change refuse. Use --planned-by=<value>
        /// for an explicit coordinate
        #[arg(long, num_args = 0..=1, default_missing_value = "")]
        planned_by: Vec<String>,
        /// Assert an orchestrator (credits coordinating another participant
        /// whose work lands; advises when no dispatch or other participant's
        /// patchset exists yet); repeatable. Without a value, the invoking
        /// identity, as for --planned-by. Put the change first when omitting
        /// the value; values naming a repository change refuse. Use
        /// --orchestrated-by=<value> for an explicit coordinate
        #[arg(long, num_args = 0..=1, default_missing_value = "")]
        orchestrated_by: Vec<String>,
        /// Kebab-case slug naming the outcome (also the ID prefix)
        slug: String,
        /// Human title (defaults to the slug with spaces)
        #[arg(long, alias = "summary")]
        title: Option<String>,
        /// Workflow profile: direct | local | forge | release
        #[arg(long, default_value = "local")]
        profile: String,
        /// Integration target branch (defaults to the current branch)
        #[arg(long)]
        target: Option<String>,
        /// Base revision (defaults to the target head, or under --adopt to
        /// the adopted branch's merge base with the target). An explicit base
        /// skips the comparison of the target with its upstream
        #[arg(long)]
        base: Option<String>,
        /// Review-round limit for this change (`<N>` or `unlimited`). A
        /// positive integer sets both the routing brake and final-round
        /// integration threshold; `unlimited` lifts the built-in 2-round
        /// routing brake and any policy round cap without editing config files
        #[arg(long, value_name = "N|unlimited")]
        review_rounds: Option<crate::model::ReviewRoundsArg>,
        /// Maximum changed lines in an unreviewed final-round fix range for this change. Overrides plan, milestone and repository defaults
        #[arg(long)]
        final_round_max_lines: Option<std::num::NonZeroU64>,
        /// Branch name (defaults to [change] branch_prefix followed by the slug; built-in arc/)
        #[arg(long)]
        branch: Option<String>,
        /// Force a worktree for a new branch, optionally at this path.
        /// Without a path, use worktrees_dir/<repo>-<slug>
        #[arg(long, num_args = 0..=1, conflicts_with = "no_worktree")]
        worktree: Option<Option<String>>,
        /// Switch this checkout to the change branch, carrying local work.
        /// Create the branch unless --adopt is supplied. Refuse overwrite conflicts,
        /// including ignored files, or a branch checked out elsewhere without
        /// opening a change
        #[arg(long)]
        no_worktree: bool,
        /// Lease a slot of the [slots] pool in .arc/worktrees.toml and open
        /// the change's branch in its fixed checkout (see arc guide slots).
        /// [slots] default = true makes this the default for worktree checkouts
        #[arg(long, conflicts_with_all = ["worktree", "no_worktree", "adopt"])]
        slot: bool,
        /// Track an existing branch instead of creating one
        #[arg(long)]
        adopt: Option<String>,
        /// Change that must integrate before this one is ready (repeatable)
        #[arg(long = "blocked-by")]
        blocked_by: Vec<String>,
        /// Batch/query tag (repeatable)
        #[arg(long)]
        tag: Vec<String>,
        /// Open from an actionable journal artifact, consuming it. An incomplete
        /// transition successor is refused before opening a change. A bare
        /// filename resolves in this project's journal; `<journal-dir>::<file>`
        /// resolves `<file>` in the journal at the absolute `<journal-dir>`
        /// that project's `arc journal dir` prints, and records the promotion
        /// in that journal, naming this repository and change. A journal that
        /// is not one, or a file it does not hold, is refused naming both; a
        /// filename this project's journal does not hold, naming each other
        /// known journal that holds it; a path, naming the reference that
        /// resolves it. The change records the reference as given and the digest of its body
        /// read now, and each later snapshot links it `via: begin` unless
        /// given --journal-ref
        #[arg(long = "from-journal")]
        from_journal: Option<String>,
        /// Open linked to a journal plan artifact (shorthand for
        /// --from-journal restricted to plan artifacts; keeps the plan open
        /// until its promoted changes close)
        #[arg(long = "plan", value_name = "FILE", conflicts_with = "from_journal")]
        plan: Option<String>,
        /// Link the opened change to one or more items of progress series,
        /// `<series>:<item>` (repeatable; see `arc progress link`). Checked
        /// from the journal before anything is written, the ledger included;
        /// duplicate targets or any item linked to an open or integrated
        /// change are refused. Inherits `--brief-scaffold` and `--must-read`
        /// defaults from open local milestones attaching any targeted series
        /// as a local track onto the change's first brief, refusing when two
        /// matching open milestones declare different scaffolds
        #[arg(long = "item", value_name = "SERIES:ITEM")]
        items: Vec<String>,
        /// Open by promoting a fork's work onto a new branch, recording the
        /// fork slug and the source base, head, and tree. Recovery adoption
        /// requires an explicit --base. The fork keeps its
        /// branch, worktree, and marker; no review credit crosses the link
        #[arg(long = "from-fork")]
        from_fork: Option<String>,
        /// Require an independent verdict whatever this change turns out to
        /// touch. One-way: nothing lowers it afterwards
        #[arg(long)]
        dangerous: bool,
        /// Open the change declaring that integration is not yet the goal
        #[arg(long)]
        iterating: bool,
    },
    /// Record explicit planning and orchestration assertions on an open change,
    /// or append a ledger-only role correction on an integrated change.
    ///
    /// Values follow arc-contribution-trailers/2; ancestry grants no credit.
    /// `Planned-by` and `Orchestrated-by` credit work done for another
    /// participant (solo commits carry only `Implemented-by`), and assertions
    /// recorded after an earlier patchset scope only to subsequent commits.
    /// After integration, pass `--after-integration` (with optional `--commit`
    /// or `--range`) to append a ledger-only correction or withdrawal without
    /// rewriting commits or altering closure authorization, approvals, or debt.
    /// Pass `--show` (optionally `--json`) to inspect original assertions,
    /// effective corrected roles, commit exceptions, conflicts, and history.
    Roles {
        /// Change whose contribution assertions or corrections to record or inspect
        change: String,
        /// Assert a planner (repeatable harness:model[#effort] or Name <email>).
        /// Without a value, the invoking identity: a declared Name <email>
        /// actor's own form, else the resolved harness:model under a declared
        /// or session-derived actor. Empty segments, unresolved coordinates, placeholders and
        /// session ids refuse. Put the change first when omitting the value;
        /// values naming a repository change refuse. Use --planned-by=<value>
        /// for an explicit coordinate
        #[arg(long, num_args = 0..=1, default_missing_value = "")]
        planned_by: Vec<String>,
        /// Assert an orchestrator (repeatable harness:model[#effort] or Name <email>).
        /// Without a value, the invoking identity, as for --planned-by. Put
        /// the change first when omitting the value; values naming a repository
        /// change refuse. Use --orchestrated-by=<value> for an explicit coordinate
        #[arg(long, num_args = 0..=1, default_missing_value = "")]
        orchestrated_by: Vec<String>,
        /// Withdraw an exact assertion (repeatable Planned-by=VALUE or
        /// Orchestrated-by=VALUE), whatever value it recorded
        #[arg(long)]
        withdraw: Vec<String>,
        /// Record an append-only, ledger-only role correction or correction
        /// withdrawal on an integrated change without modifying Git commits,
        /// original pre-integration assertions, closure authorization,
        /// approvals, or review debt
        #[arg(long)]
        after_integration: bool,
        /// Exact shipped commit to scope a post-integration correction to
        /// (repeatable; requires --after-integration; conflicts with --range)
        #[arg(long, conflicts_with = "range")]
        commit: Vec<String>,
        /// Shipped commit range BASE..HEAD to scope a post-integration
        /// correction to (requires --after-integration; conflicts with --commit)
        #[arg(long, conflicts_with = "commit")]
        range: Option<String>,
        /// Withdraw an active post-integration role correction by its exact
        /// event ID while retaining full append-only history (requires
        /// --after-integration)
        #[arg(long)]
        withdraw_correction: Option<String>,
        /// Why the post-integration role correction or withdrawal was recorded
        /// (requires --after-integration)
        #[arg(long)]
        reason: Option<String>,
        /// Show original pre-integration assertions, effective corrected roles,
        /// commit-scoped exceptions, conflicts, and correction history
        #[arg(long)]
        show: bool,
        /// Emit arc-roles/1 JSON (requires --show)
        #[arg(long)]
        json: bool,
    },
    /// Print a change's portable trailer block in convention order.
    ///
    /// Planning and orchestration come from assertions (and any active
    /// post-integration ledger-only corrections), implementation from recorded
    /// patchset contributors (or the snapshot subject when none are listed), and review
    /// credit from qualifying pre-integration Approved verdicts covering the current or
    /// shipped patchset. A subject that is a fresh harness:model[#effort] or Name <email>
    /// supplies itself. Retained replay or bound-run author coordinates take precedence
    /// over session names. The recorder's harness and model apply only to the recorder's
    /// own work on a snapshot that declared its attribution; a recorder inferred from its
    /// harness session or Git configuration is not credited. No line carries a
    /// placeholder or a session id: what cannot be attributed is omitted and named in a
    /// note with its reason and remedy. Post-integration audits, non-approvals,
    /// findings-only reads, rejected self-approvals, and debt waivers never project
    /// Reviewed-by.
    Trailers {
        /// Change whose attributed contribution trailers to print
        change: String,
        /// Scope the projection to one exact commit belonging to the change
        #[arg(long)]
        commit: Option<String>,
        /// Emit arc-trailers/1 JSON with trailers and attribution notes
        #[arg(long)]
        json: bool,
    },
    /// List changes
    ///
    /// Unreadable changes are named with their errors on stderr; readable changes remain in
    /// the output
    List {
        /// List only changes that are still open
        #[arg(long)]
        open: bool,
        /// open | closed | integrated | abandoned | superseded
        #[arg(long)]
        status: Option<String>,
        /// Only changes whose integration target is this branch
        #[arg(long)]
        target: Option<String>,
        /// Only changes carrying every tag given (repeatable)
        #[arg(long)]
        tag: Vec<String>,
        /// Only changes whose latest verdict is this
        #[arg(long, value_enum)]
        verdict: Option<Verdict>,
        /// Only changes opened by this actor; filters only when explicitly typed
        #[arg(long)]
        actor: Option<String>,
        /// Only changes opened from this harness; filters only when explicitly typed
        #[arg(long)]
        harness: Option<String>,
        /// Report changes whose patchset, integration, or closure commit matches this revision
        #[arg(long)]
        commit: Option<String>,
        /// Recorded forge identities and related changes: PROVIDER:HOST/OWNER/REPO#NUMBER
        #[arg(long, conflicts_with = "commit")]
        forge: Option<String>,
        /// Only changes that integrated owing a review nobody has recorded yet
        #[arg(long = "debt")]
        debt: bool,
        /// With --debt, only owed obligations matching one of these ranks (repeatable)
        #[arg(
            long = "importance",
            value_enum,
            value_name = "RANK",
            requires = "debt",
            conflicts_with = "min_importance"
        )]
        importance: Vec<DebtImportance>,
        /// With --debt, only owed obligations at or above this rank
        #[arg(
            long = "min-importance",
            value_enum,
            value_name = "RANK",
            requires = "debt",
            conflicts_with = "importance"
        )]
        min_importance: Option<DebtImportance>,
        /// With --debt, missing review kind (repeatable)
        #[arg(long, value_enum, requires = "debt")]
        kind: Vec<DebtMissing>,
        /// With --debt, native session ID of a producer (repeatable)
        #[arg(long, value_name = "ID", requires = "debt", value_parser = clap::builder::NonEmptyStringValueParser::new())]
        production_session: Vec<String>,
        /// With --debt, ledger implementer model (repeatable)
        #[arg(long, value_name = "MODEL", requires = "debt", value_parser = clap::builder::NonEmptyStringValueParser::new())]
        author: Vec<String>,
        /// With --debt, obligations declared at or after this RFC 3339 timestamp
        #[arg(long, value_name = "TIMESTAMP", requires = "debt")]
        since: Option<chrono::DateTime<chrono::Utc>>,
        /// With --debt, export arc-audit-packet/1 JSON with selected ranges and receipt skeleton
        #[arg(long, requires = "debt")]
        packet: bool,
        /// Only changes whose gating approval still owes corroboration
        #[arg(long)]
        provisional: bool,
        /// Emit the machine-readable JSON view instead of text
        #[arg(long)]
        json: bool,
        /// Layout of the listed changes
        #[arg(long, value_enum, default_value = "default")]
        format: ListFormat,
    },
    /// Filter changes and print matching IDs (or JSON)
    ///
    /// Unreadable changes are named with their errors on stderr; readable changes remain in
    /// the output.
    Query {
        /// open | closed | integrated | abandoned | superseded
        #[arg(long)]
        status: Option<String>,
        /// Only changes whose integration target is this branch
        #[arg(long)]
        target: Option<String>,
        /// Only changes carrying every tag given (repeatable)
        #[arg(long)]
        tag: Vec<String>,
        /// Only changes whose latest verdict is this
        #[arg(long, value_enum)]
        verdict: Option<Verdict>,
        /// Only changes opened by this actor; filters only when explicitly typed
        #[arg(long)]
        actor: Option<String>,
        /// Only changes opened from this harness; filters only when explicitly typed
        #[arg(long)]
        harness: Option<String>,
        /// Report changes whose patchset, integration, or closure commit
        /// matches this revision (unique prefix accepted). Each change whose
        /// state cannot be read is named with its error on stderr, and a
        /// closing line names them all: a match beside one may not be unique,
        /// and no match beside one is not a no-match. With --json it prints
        /// the rows `query --json` prints, `[]` when nothing matches
        #[arg(long)]
        commit: Option<String>,
        /// Recorded identities and explicitly related acceptance/source changes,
        /// including superseded links: PROVIDER:HOST/OWNER/REPO#NUMBER
        #[arg(long, conflicts_with = "commit")]
        forge: Option<String>,
        /// Only changes that integrated owing a review nobody has recorded yet
        #[arg(long = "debt")]
        debt: bool,
        /// With --debt, only owed obligations whose effective importance matches
        /// one of these ranks (repeatable)
        #[arg(
            long = "importance",
            value_enum,
            value_name = "RANK",
            requires = "debt",
            conflicts_with = "min_importance"
        )]
        importance: Vec<DebtImportance>,
        /// With --debt, only owed obligations whose effective importance is at
        /// least this rank (`critical` > `high` > `normal` > `low`)
        #[arg(
            long = "min-importance",
            value_enum,
            value_name = "RANK",
            requires = "debt",
            conflicts_with = "importance"
        )]
        min_importance: Option<DebtImportance>,
        /// Only changes whose gating approval was recorded as owed
        /// corroboration and has not received it — from an independent
        /// approval of the same patchset, or from an audit
        #[arg(long)]
        provisional: bool,
        /// Emit the machine-readable JSON view instead of text
        #[arg(long)]
        json: bool,
    },
    /// Render one change with offline forge reconstruction, freshness, custody availability
    /// and review drift (Markdown, or full state with --json)
    ///
    /// Forge views preserve provider-observed SHAs beside nullable local rewrite
    /// successors; observed and resolved head matches compare with the patchset's approval
    /// anchor, not a content or trailer rewrite successor. Forge diagnostics retain
    /// conflicting or invalid observations and their unresolved projections without
    /// blocking the change's state read. Closed head drift compares with the closure's
    /// source patchset when recorded, otherwise with the newest snapshot Aggregate reads
    /// name unreadable changes with their errors on stderr and retain readable changes; a
    /// selected unreadable change fails A declared review debt reads `Declared, not yet
    /// integrated` until the change integrates, then `Owed`, then `Owed (discharged)` with
    /// its discharger; JSON carries the same as `debt.standing` Recorded producer models
    /// that are missing, placeholders or session ids print as model not recorded. JSON
    /// production identities and review coverage retain raw values with model_recorded:
    /// false; valid models omit the flag. Audit and verdict detail text validates models
    /// against their recorded sessions. A read recorded from a receipt names the receipt
    /// item's key and the file's digest, and each finding disposition it published inside
    /// its own event.
    /// Operator correction history and affected dispatches follow status.
    /// With a registry file, bindings and author facts appear as
    /// `review_context`; see `arc guide debt-clearance`. An integrated change
    /// states its landing time and parts (`landing_time` in JSON; without
    /// `--at`); see `arc guide gate-costs`.
    Show {
        /// Change to act on. Omitted, it is inferred from the current branch,
        /// then from the worktree the command runs in
        change: Option<String>,
        /// Render every change carrying this tag instead of one change
        #[arg(long)]
        tag: Vec<String>,
        /// Emit the machine-readable JSON view instead of text
        #[arg(long)]
        json: bool,
        /// Replay state as of this event ID ("what did the actor see?")
        #[arg(long, conflicts_with = "tag")]
        at: Option<String>,
    },
    /// What one change knew and what it was accepted on, from the ledger and the journal.
    ///
    /// Writes nothing: no event, no ref, no journal entry, no lock.
    ///
    /// Eight slots, always all printed: contract (the brief in force, its
    /// planner credit, plan, base revision, and causes, and the selection
    /// and promotion behind each patchset a candidate promotion recorded),
    /// supplied context (the journal artifact the change was opened from,
    /// and every patchset's journal references with the operation that
    /// supplied each, `begin`, `brief`, `flag`, or `unrecorded`, and its
    /// thread), declared facts (every kept fact with its citations, relations
    /// and each debt importance declaration before integration),
    /// observed reads, rejected alternatives (kept facts of kind `rejected`,
    /// and each registration answering the same brief version as a promoted
    /// candidate, `declared` with its judgements or `inferred` while
    /// unjudged; judgements are read as they stand now, whatever `--at`
    /// names), evaluation (each counted gate's evidence event, tree,
    /// environment digest, timeout, reuse, and falsification), coverage at
    /// acceptance (the verdicts, waiver, and debt the integration event's
    /// authorization recorded), and later knowledge (audits, audit findings
    /// and dispositions, review findings' post-integration dispositions,
    /// debts, importance declarations, debt discharges and verification
    /// receipts recorded after integration).
    ///
    /// Every row carries a standing: `recorded` (an event records it),
    /// `declared` (somebody stated it and arc did not check it), `inferred`
    /// (arc derived it from other records; no event states it), `absent`
    /// (nothing records it), or `unavailable` (its source cannot be read
    /// now). Every standing but `recorded` gives its reason, and an empty
    /// slot prints its absence and why.
    ///
    /// A journal reference is resolved against the journal now, hot or
    /// cold: `same` when the body digest equals the recorded one, `amended`
    /// with both digests when not, `missing` when the name resolves to
    /// nothing. The artifact a change was opened from resolves the same way
    /// against the digest its opening recorded, and is `recorded`; a change
    /// opened before arc recorded that digest keeps it `declared`, with its
    /// digest shown as `current`. A kept fact's citations name records; the
    /// fact stays `declared`.
    ///
    /// A counted pass's falsification lists a declared one (with its
    /// predicted reason) and the failure arc inferred it follows (standing
    /// `inferred`, with the failing event, its revision, and the rule that
    /// derived it) as separate entries, or `none` when neither was recorded.
    ///
    /// A debt declared on a change that has not integrated appears as a
    /// `debt` row with `debt_standing` `declared`; after integration its
    /// standing is `owed` or `discharged`, and a discharge after the
    /// integration also names `discharged_later_by`.
    ///
    /// A discharge by a later review that requests changes reads
    /// `fulfilled, not approved`. Coverage at acceptance never takes later
    /// knowledge into its values; it only points at the discharge.
    /// Recorded producer models that are missing, placeholders or session ids
    /// print as model not recorded. JSON production identities, review coverage,
    /// and audit and verdict details retain raw model values with model_recorded:
    /// false when missing, placeholders or session ids; valid models omit the flag.
    /// Audit and verdict details validate models against their recorded sessions.
    /// Forge content follows change knowledge; repository and rewrite frontiers
    /// and current custody availability remain separately named reads
    Explain {
        /// Change to act on. Omitted, it is inferred from the current branch,
        /// then from the worktree the command runs in
        change: Option<String>,
        /// Bound the view by this event ID on the change. For an integrated
        /// change, supplied context, declared facts, rejected alternatives,
        /// and later knowledge show only what was recorded by the event,
        /// while contract, evaluation, and coverage at acceptance keep their
        /// integration basis; the integration event itself, or any earlier
        /// one, leaves later knowledge empty. For a change not integrated it
        /// replays the change as of the event, as `arc show --at` does. An
        /// event not on the change is refused
        #[arg(long)]
        at: Option<String>,
        /// Emit `arc-explain/2` JSON instead of text
        #[arg(long)]
        json: bool,
    },
    /// Print recorded facts and offline forge reconstruction with freshness, custody
    /// availability and review drift.
    ///
    /// Events are in ledger order. A review batch records several, so it renders as several
    /// lines. This is the ledger, not Git history: for commits, use `git log`. Model
    /// sources, observation coordinates, declaration disagreements, and unavailability causes
    /// accompany each fact.
    /// Recorded producer models that are missing, placeholders or session ids print as
    /// model not recorded, qualified by the harness when established.
    Log {
        /// Change to act on. Omitted, it is inferred from the current branch,
        /// then from the worktree the command runs in
        change: Option<String>,
        /// Newest event first
        #[arg(long)]
        reverse: bool,
        /// Accepted so the Git habit lands somewhere useful: arc log is
        /// already one line per fact, so this changes nothing
        #[arg(long, hide = true)]
        oneline: bool,
    },
    /// Declared gates and their measured cost across changes
    ///
    /// Lists declarations (arc guide gates), with runs, exact-tree
    /// reuses and selector skips counted separately. Timings prefer run_ms; older
    /// duration_ms samples are identified and excluded from budget shares. Lists budgets,
    /// totals, budget suspensions in force, recent landing costs and deduplicated
    /// landing-stage distributions (lock_wait, verification, ref_update, hooks,
    /// push; cold vs warm), per-gate wall/CPU coverage and comparable condition
    /// groups (arc guide change-gates), the latest over-budget run, receipt cost
    /// kinds, deduplicated grouped overrun observations with verified landing
    /// links and join gaps, and derived active/recovered performance items
    /// (arc guide gate-costs). Reads record no events and do not require a
    /// parseable append policy. JSON: arc-gates/1.
    Gates {
        /// Inspect coverage or measure commands without recording evidence
        #[command(subcommand)]
        cmd: Option<GatesCmd>,
        /// Include only observations and landings at or after this duration
        /// (e.g. 7d, 24h, 30m) or UTC timestamp (YYYY-MM-DD, journal stamp, or RFC 3339)
        #[arg(long, value_name = "SINCE")]
        since: Option<String>,
        /// Report only the named declared gate
        #[arg(long, value_name = "NAME")]
        gate: Option<String>,
        /// Emit arc-gates/1 JSON
        #[arg(long)]
        json: bool,
    },
    /// Derived ledger analytics: stage, review, and gate durations, post-review
    /// diff expansion, each landing's round trip, and how often provenance is
    /// recorded
    ///
    /// Aggregate reads name unreadable changes with their errors on stderr and retain
    /// readable changes; a selected unreadable change fails. Records no events; ledger reads
    /// do not require a parseable append policy.
    /// Gate costs use command `run_ms`, falling back to `duration_ms` for older events.
    /// Per-change rows (`arc-stats/2`) include retrospective post-first-CR expansion
    /// (`first_reviewed_lines`, `final_lines`, `post_review_growth_factor`,
    /// `post_review_new_files`, `brief_updated_after_review`), reading recorded patchset
    /// footprints first with live-Git fallback only when absent.
    Stats {
        /// Report a single change
        #[arg(long, id = "change_flag", conflicts_with_all = ["tag", "all"])]
        change: Option<String>,
        /// Report every change carrying this tag
        #[arg(long, conflicts_with_all = ["change_flag", "all"])]
        tag: Option<String>,
        /// Report all changes (the default)
        #[arg(long)]
        all: bool,
        /// One row per recorded identity instead of per change, grouped by
        /// canonical `harness:model[#effort]` coordinate. Label-only and
        /// bare-session subjects stay separate verbatim without merging by
        /// guess, and events with neither a coordinate nor a delegated subject
        /// stay under `(unattributed)`. With `--json`, `arc-stats-by-model/2`.
        ///
        /// Reports change counts by end state (`integrated`, `abandoned`,
        /// `closed` for asserted integrations without an arc merge,
        /// `superseded`, and `open`), land rate (`integrated / (integrated +
        /// abandoned)`, excluding `open`, `closed`, and `superseded`),
        /// first-patchset approval rate over closed-out changes (whose first
        /// patchset was approved without a rework round), patchsets
        /// contributed, rework rounds they opened, and verdicts issued.
        #[arg(long = "by-model", conflicts_with_all = ["reviews", "provenance", "round_trip"])]
        by_model: bool,
        /// Cross-generation review telemetry keyed lexically by `(reviewer, author)`
        /// pair alongside per-reviewer subtotals, derived purely from ledger facts.
        /// With `--json`, `arc-stats-reviews/1`.
        ///
        /// Reports verdicts by kind, distinct-CR-patchset rounds opened (never
        /// panel-inflated verdict counts), findings split strictly into inline
        /// (verdict-attributed) vs standalone (event-actor-attributed without
        /// unlinked verdict joins), blocking and severity counts, disposition
        /// counts with `recorded_pushback_share` (`(obsolete + accepted_risk +
        /// disputed) / disposed`, keeping `deferred` separate), and pair-level
        /// `post_first_cr_growth` read strictly from recorded footprints with zero
        /// Git forks. Rows are ordered lexically by coordinate, never by a metric.
        /// Dispositions record compliance and pushback, not finding truth, and
        /// post-review growth reflects reviewer, author, and lead together.
        #[arg(long, conflicts_with_all = ["provenance", "round_trip"])]
        reviews: bool,
        /// Include only records at or after this UTC instant (`YYYY-MM-DD`,
        /// journal stamp `YYYYMMDDTHHMMSSZ`, or RFC 3339). Supported on default,
        /// `--by-model`, `--reviews`, and `--round-trip` views; echoed as `window` in JSON.
        /// On `--reviews`, filters verdicts, findings, and dispositions by event
        /// timestamp and change-level rounds and post-first-CR growth by the
        /// change's earliest eligible `changes-requested` timestamp.
        #[arg(long, value_name = "TS", conflicts_with = "provenance")]
        since: Option<String>,
        /// Include only records at or before this UTC instant (`YYYY-MM-DD`
        /// inclusive end of day, journal stamp `YYYYMMDDTHHMMSSZ`, or RFC 3339).
        /// Supported on default, `--by-model`, `--reviews`, and `--round-trip` views;
        /// echoed as `window` in JSON.
        #[arg(long, value_name = "TS", conflicts_with = "provenance")]
        until: Option<String>,
        /// How often each provenance record was written, one line per class,
        /// each count beside the population it was counted in. With `--json`,
        /// `arc-stats-provenance/1`.
        ///
        /// Falsification: passing non-probe `verification-recorded` events
        /// carrying a declared `falsification`, only `falsification_inferred`,
        /// or neither; and, of neither, those an earlier failure of the same
        /// gate (or command, when unnamed) on the same change precedes, which
        /// were recorded before arc derived the inference.
        ///
        /// Journal refs: patchsets carrying `journal_refs`, of all patchsets,
        /// of those on changes opened from a journal artifact, and of those on
        /// changes opened without one; and every reference by its `via`
        /// (begin, brief, flag, or unrecorded).
        ///
        /// Rejected alternatives: integrated changes with at least one kept
        /// fact of kind `rejected`, of integrated changes.
        ///
        /// Plan-linked briefs: brief versions carrying a `plan_ref`, of all
        /// versions; and changes whose in-force brief carries one, of the
        /// selected changes.
        ///
        /// Cited kept facts: kept facts citing at least one event, of all kept
        /// facts.
        ///
        /// Read records: changes with at least one `context-read` on their
        /// ledger, of the selected changes.
        #[arg(long, conflicts_with = "round_trip")]
        provenance: bool,
        /// Each integrated change's final landing, split into phases, with lower
        /// median, nearest-rank p90, worst, the five slowest, deduplicated
        /// landing-stage distributions (counting shared multi-member landings once),
        /// wall/CPU coverage, excluded/unknown counts, and cold vs warm preparation
        /// separately. With `--json`, `arc-stats-round-trip/1`. A change nothing
        /// integrated has no row.
        ///
        /// The round trip runs from the `patchset-added` event of the patchset
        /// the last integration event names (or, on a legacy close, the last
        /// one before it) to that integration event. A patchset `arc rebase`
        /// recorded carries `rebase_started_at`, and the window then opens
        /// there instead. Rebase: from `rebase_started_at` to the patchset;
        /// null when the patchset records none. Gates: the union of every
        /// arc-observed `verification-recorded` run after the patchset, each
        /// spanning its `run_ms` (or legacy `duration_ms`) back from its event
        /// and clamped to the time before integration, so concurrent runs count once; per gate,
        /// each gate's own run time. Integration: from the `started_at` the
        /// integration event records (`integration_start: recorded`), or
        /// without one from the last event before it (`last-event`), to the
        /// integration event. Waiting: the remainder, so the phases sum to the
        /// round trip. Reuse: `verification-reused` events inside the window,
        /// counted and never timed. Rebased: the patchset's base differs from
        /// the base recorded before it. Slot: the pool slot the change leased
        /// before its integration (`slot`, null for an ordinary checkout), so
        /// a landing in a kept, warm checkout reads apart from a fresh one.
        ///
        /// Not recorded, so not reported: how long a rebase that stopped on a
        /// conflict took, and build versus test inside one gate command.
        /// Attested evidence carries no observed duration and counts as
        /// waiting.
        #[arg(long = "round-trip")]
        round_trip: bool,
        /// Emit the machine-readable JSON view instead of text
        #[arg(long)]
        json: bool,
    },
    /// Render a recorded patchset using Git's native diff output
    ///
    /// Records no events; ledger reads do not require a parseable append policy.
    Diff {
        /// Change to act on. Omitted, it is inferred from the current branch,
        /// then from the worktree the command runs in
        #[arg(index = 1)]
        change: Option<String>,
        /// Patchset to render (defaults to the latest snapshot)
        #[arg(long)]
        patchset: Option<String>,
        /// Pass --stat through to git diff
        #[arg(long)]
        stat: bool,
        /// Render unresolved finding anchors after the diff
        #[arg(long)]
        findings: bool,
        /// Compare two recorded patchsets instead of a patchset base and head
        #[arg(long, num_args = 2, value_names = ["OLDER", "NEWER"], conflicts_with_all = ["since_approved", "patchset"])]
        between: Option<Vec<String>>,
        /// Compare the last approved patchset with the latest snapshot
        #[arg(long, conflicts_with = "patchset")]
        since_approved: bool,
        /// Render the exact recorded integration range of a closed change; a landing member's range is its own landed commits
        #[arg(long, conflicts_with_all = ["patchset", "between", "since_approved", "findings"])]
        integrated: bool,
        /// Base revision for an integration that recorded none
        #[arg(long, requires = "integrated")]
        base: Option<String>,
        /// Git pathspecs, passed after -- to git diff
        #[arg(index = 2, last = true)]
        paths: Vec<String>,
    },
    /// List findings in text, JSON, or SARIF 2.1.0 form
    ///
    /// Shares the same commit-bound resolution survival evaluation as `arc status`,
    /// `arc check`, and `arc show`: a `resolved` disposition citing `--commit`
    /// remains resolved when that commit is an ancestor of the change head or
    /// matches a non-merge commit in `base..head` by exact Git patch-id and its
    /// fix survives at head. Otherwise every view reports the finding open and
    /// names why (dropped/altered, reverted at a commit, or ambiguously rewritten
    /// at a commit). JSON (`arc-findings/3`) carries `status` and
    /// `resolution_survival`.
    Findings {
        /// List post-integration audit findings instead of the shipped ones
        #[arg(long)]
        audit: bool,
        /// Change to act on. Omitted, it is inferred from the current branch,
        /// then from the worktree the command runs in
        change: Option<String>,
        /// Output form. SARIF reports every open finding: one leaves it only
        /// when its applicable history has a single resolved (surviving at head
        /// when commit-bound), accepted-risk, or obsolete tip
        #[arg(long, value_enum, default_value = "text")]
        format: commands::FindingsFormat,
        /// Shorthand for `--format json`
        #[arg(long, conflicts_with = "format")]
        json: bool,
    },
    /// Record or read a change-scoped implementation contract
    ///
    /// Probe edits without --body-file or --scaffold require a preceding
    /// brief and preserve its body and omitted title, plan provenance,
    /// mandatory reads, scaffold metadata, and parsed `siblings` entries.
    /// Explicit metadata replaces the corresponding fields. A body or scaffold
    /// records a replacement contract. At most one `siblings` fenced block may
    /// appear in a brief body (`changed <PATH>`, `unaffected <PATH> -- <REASON>`,
    /// or `deferred <PATH> -> <[PROJECT::]SERIES:ITEM>`); exact-path directive
    /// contradictions refuse at write. Siblings evaluate the patchset's own
    /// diff (`merge_base(base, head)..head`) with `--no-renames` (both old and
    /// new paths of a rename count as touched) by longest matching prefix;
    /// scaffolds declaring `siblings = "enforce"` (such as `bounded`) require
    /// that block at write, block readiness (exit 22) when any declared
    /// `changed` path is untouched, and block readiness (exit 24) when any
    /// declared `unaffected` or `deferred` path is touched. Relaxing an earlier
    /// brief's exclusion on import requires `Role::Waiver`. Forbidden planner
    /// coordinates grant no credit in text or JSON reads.
    Brief {
        /// Assert a planner on the change when writing a brief (credits a plan
        /// another participant implements; repeatable). Value:
        /// harness:model[#effort] or Name <email>. Without a value, the
        /// invoking identity, as for `arc roles --planned-by`. Empty segments,
        /// unresolved coordinates, placeholders and session ids refuse. Put the
        /// change first when omitting the value; values naming a repository
        /// change refuse. Use --planned-by=<value> for an explicit coordinate
        #[arg(long, num_args = 0..=1, default_missing_value = "")]
        planned_by: Vec<String>,
        /// Change to act on. Omitted, it is inferred from the current branch,
        /// then from the worktree the command runs in
        change: Option<String>,
        /// Inline brief body text (mutually exclusive with --body-file). A
        /// write records the next version: v1 on a change with no brief,
        /// otherwise one past the latest
        #[arg(long, alias = "goal", conflicts_with = "body_file")]
        body: Option<String>,
        /// Read a new brief body from a file ('-' for stdin). Mutually
        /// exclusive with --body. A write records the next version: v1 on a
        /// change with no brief, otherwise one past the latest
        #[arg(long, conflicts_with = "body")]
        body_file: Option<String>,
        /// Optional title for a newly recorded brief
        #[arg(long)]
        title: Option<String>,
        /// Revision whose source and premises this brief was checked against.
        /// Defaults to the previous brief's base, or HEAD for the first brief
        #[arg(long)]
        base: Option<String>,
        /// Read one derived brief version instead of the latest
        #[arg(long)]
        version: Option<usize>,
        /// Scaffold template around the body: .arc/templates/<name>.md, or a
        /// built-in (sol-low, sol-high, reviewer, bounded, discussion,
        /// feedback). The body takes the place of the template's `{{body}}`
        /// line, or follows a template without one. A template may open with
        /// `+++`-delimited TOML front-matter declaring `required = [...]`
        /// section headings and optional `siblings = "enforce" | "advisory"`;
        /// front-matter is stripped from the rendered brief, and every
        /// required heading must appear in the caller's body with substantive
        /// content (blank lines and HTML comments alone are refused).
        /// `bounded` requires Ledger, Siblings, Scope, Out of scope, and
        /// Acceptance with `siblings = "enforce"`. When omitted on a change's
        /// first brief, defaults to any `--brief-scaffold` inherited from open
        /// local milestones via `arc begin --item`; an explicit flag overrides
        /// the inherited default
        #[arg(long)]
        scaffold: Option<String>,
        /// Journal plan artifact implemented by this brief: a filename in
        /// this project's journal, or `<journal-dir>::<file>` for a plan in the
        /// journal at the absolute `<journal-dir>` another project's `arc
        /// journal dir` prints. The brief records the reference as given;
        /// a plan in another journal is read there, and that journal records
        /// the brief as a promotion naming this repository and change. A
        /// filename this project's journal does not hold is refused naming
        /// each other known journal that holds it; a path, naming the
        /// reference that resolves it
        #[arg(long)]
        plan_ref: Option<String>,
        /// Link this brief to a journal plan artifact without requiring
        /// --plan-slice (accepts optional --plan-slice)
        #[arg(long = "plan", value_name = "FILE", conflicts_with = "plan_ref")]
        plan: Option<String>,
        /// Opaque plan slice slug implemented by this brief
        #[arg(long)]
        plan_slice: Option<String>,
        /// Named acceptance probes bound to this brief: a JSON array inline, a
        /// path to one, or '-' for stdin. Acceptance probes must fail at base
        /// and pass at head; do not bind standing regression suites (`lint`,
        /// `make test`, full test suites) as probes — run them as declared
        /// gates (`.arc/gates.toml`) or via `arc verify --command`. Entries
        /// require `name` and `command` and accept optional `budget` /
        /// `budget_ms`, `timeout` / `timeout_seconds`, `items`
        /// (`["<series>:<item>", ...]` in this project's journal), and
        /// `overlay_paths` (`["<repo-relative-path>", ...]`, head files to
        /// overlay onto the base checkout during baseline runs). Replaces the
        /// complete probe array; without a body or scaffold, preserves the
        /// preceding contract
        #[arg(long)]
        probes_json: Option<String>,
        /// Add or update a named acceptance probe (repeatable NAME=COMMAND).
        /// Acceptance probes must fail at base and pass at head; do not bind
        /// standing regression suites (`lint`, `make test`, full test suites)
        /// as probes — run them as declared gates (`.arc/gates.toml`) or via
        /// `arc verify --command`. Other probes carry forward from the previous
        /// brief. Mutually exclusive with --probes-json. Without a body or
        /// scaffold, preserves the preceding contract
        #[arg(long, conflicts_with = "probes_json")]
        probe: Vec<String>,
        /// Withdraw a named probe (repeatable); other probes carry forward.
        /// Unknown names are refused. Mutually exclusive with --probes-json.
        /// Without a body or scaffold, preserves the preceding contract
        #[arg(long, conflicts_with = "probes_json")]
        withdraw_probe: Vec<String>,
        /// Command wall-time budget for a named probe (repeatable
        /// NAME=DURATION, or bare DURATION when one --probe is passed; ms, s,
        /// m, or h). Mutually exclusive with --probes-json. Without a body or
        /// scaffold, preserves the preceding contract
        #[arg(long, conflicts_with = "probes_json", value_name = "NAME=DURATION")]
        probe_budget: Vec<String>,
        /// Execution timeout for a named probe (repeatable NAME=DURATION, or
        /// bare DURATION when one --probe is passed; s, m, or h). Mutually
        /// exclusive with --probes-json. Without a body or scaffold, preserves
        /// the preceding contract
        #[arg(long, conflicts_with = "probes_json", value_name = "NAME=DURATION")]
        probe_timeout: Vec<String>,
        /// Bind a named probe to a standing progress series item in this
        /// project's journal (repeatable `[PROBE=]SERIES:ITEM`; omit `PROBE=`
        /// when exactly one `--probe` is passed in the same call). Mutually
        /// exclusive with --probes-json. Without a body or scaffold, preserves
        /// the preceding contract
        #[arg(
            long = "for",
            conflicts_with = "probes_json",
            value_name = "[PROBE=]SERIES:ITEM"
        )]
        probe_for: Vec<String>,
        /// Overlay a repo-relative head test file onto the base checkout when
        /// running a baseline probe (repeatable `[PROBE=]PATH`; omit `PROBE=`
        /// when exactly one `--probe` is passed in the same call). Paths must
        /// be normalized repo-relative files (no `..`, no leading `/`, no
        /// empty entries, no duplicates). Mutually exclusive with
        /// `--probes-json`. Without a body or scaffold, preserves the
        /// preceding contract
        #[arg(
            long = "probe-overlay",
            conflicts_with = "probes_json",
            value_name = "[PROBE=]PATH"
        )]
        probe_overlay: Vec<String>,
        /// Earlier ledger fact that caused this version (repeatable):
        /// finding:<id>, verdict:<event> naming a changes-requested verdict,
        /// blocked-on:<event>, or forge:<observation>:<generation>, each on this change.
        /// operator:OLD_EVENT:FILE:QUESTION:sha256:HEX cites the current brief
        /// and the answer block digest from arc journal events. Requires a
        /// local person question explicitly answered for or by operator.
        /// v1 permits forge:<observation>:<generation> origins and refuses renegotiation
        /// causes; every later version requires at least one cause, from this flag or
        /// --cause-note
        #[arg(long)]
        caused_by: Vec<String>,
        /// External cause, when no earlier ledger object represents the
        /// reason. It is a renegotiation cause: refused on v1 (use --caused-by
        /// forge:<obs>:<gen> or `arc context declare --forge-origin` for an
        /// initial forge origin), and enough alone for any later version
        #[arg(long)]
        cause_note: Option<String>,
        /// A read the contract requires of whoever answers it (repeatable):
        /// a journal artifact, `<file>` or `<journal-dir>::<file>`, at
        /// `@sha256:<hex>` or at the body digest read now; or a file at a
        /// revision, `<revision>:<path>[:<from>-<to>]`, recorded as its blob
        /// and the one-based inclusive line range, whole when none is given.
        /// A locator that resolves to nothing is refused, an artifact filename
        /// this project's journal does not hold naming each other known
        /// journal that holds it, and a path to an artifact naming the
        /// reference that resolves it. `arc candidate
        /// select` meets a requirement only with a tool read at that version
        /// covering that extent. An artifact requirement is met by digest
        /// equality with the text a tool returned, so a tool that decorates
        /// what it returns, like a line-numbered `Read`, never meets one. On a
        /// change's first brief, merged (deduplicated) with any `--must-read`
        /// locators inherited from open local milestones via `arc begin --item`
        #[arg(long = "must-read")]
        must_read: Vec<String>,
        /// Emit the versioned structured brief projection.
        #[arg(long)]
        json: bool,
    },
    /// Record, read, or project changelog entries
    ///
    /// While an open change has no changelog record, `arc status` and `arc
    /// check` advise one under the code `no-changelog-entry`, and `arc
    /// integrate` prints that advice once it has merged such a change; the
    /// advice never blocks. Recording an entry, or recording with --none that
    /// the change needs none, answers it. The latest record wins, and a
    /// --none record projects nothing.
    ///
    /// A repository declares that it keeps no changelog with `none = "<reason>"`
    /// in `.arc/changelog.toml`. The reason must be non-empty and not a
    /// placeholder. `none` conflicts with explicit target, renderer,
    /// renderer_command, and renderer_timeout keys. The invoking checkout's
    /// declaration silences the advisory, including integration advice, and
    /// refuses entry recording and --write. Per-change --none --reason remains
    /// valid and is unnecessary; reads remain available. Without the file,
    /// the target is CHANGELOG.md.
    ///
    /// The projection is rendered by the renderer `.arc/changelog.toml`
    /// selects: the built-in `keep-a-changelog`, or `command`, whose
    /// `renderer_command` argv runs from the repository root without a shell,
    /// under the write confinement in `arc guide gate-confinement`. It reads an
    /// arc-changelog-render-request/1 document on stdin and answers on stdout;
    /// `renderer_timeout` bounds it (default 60s), and its process group is
    /// killed at the deadline. `--json` never runs it. The request's
    /// projection is the text-side view: each entry's recorded session is null
    /// and its id is masked as [session] in the other recorded values, with or
    /// without --provenance.
    ///
    /// Read-only projections name unreadable changes with their errors on
    /// stderr and retain readable entries. --write requires every change to
    /// be readable; an unreadable selected change fails
    Changelog {
        /// Change whose entry is recorded or read. Omitted, recording infers
        /// it from the current branch, then from the worktree the command
        /// runs in, while a read projects every change's entry instead
        change: Option<String>,
        /// Free-form category for a newly recorded changelog entry
        #[arg(long)]
        category: Option<String>,
        /// Read a new entry body from a file ('-' for stdin)
        #[arg(long)]
        body_file: Option<String>,
        /// Record that the change needs no changelog entry, replacing any
        /// entry recorded before. Requires --reason
        #[arg(long, requires = "reason", conflicts_with_all = ["category", "body_file"])]
        none: bool,
        /// Why the change needs no changelog entry; only with --none
        #[arg(long, requires = "none")]
        reason: Option<String>,
        /// Emit a read result as JSON
        #[arg(long)]
        json: bool,
        /// Include recording identity in human-readable output, excluding
        /// the session field and masking its id in metadata values as [session].
        /// The provenance prefix and field names retain their literal text.
        /// JSON retains full session provenance
        #[arg(long, conflicts_with = "json")]
        provenance: bool,
        /// Override the latest-tag release boundary
        #[arg(long)]
        since: Option<String>,
        /// Write the configured target. The built-in renderer replaces the
        /// generated [Unreleased] block in CHANGELOG.md; each paragraph and
        /// list item, bulleted or numbered, of an entry is refilled to 75
        /// columns, continuations indented under their marker and never
        /// begun with a word Markdown would read as opening a block, and a
        /// fenced or indented code block keeps its lines, and empty list
        /// items keep their markers. Every line keeps its column within
        /// the list item holding it; where the entry's own bullet indents a
        /// line, a tab in front of its text is written as the spaces it
        /// stood for. The block is judged paragraph by
        /// paragraph, on words rather than the
        /// column they are wrapped at, and refused, naming each paragraph,
        /// while it holds prose no recorded entry produced. The block runs to
        /// the next release heading or the end of the file; a missing target,
        /// or one with no [Unreleased] heading, is refused with exit 1 and
        /// nothing written. A command renderer's stdout replaces the whole
        /// target, atomically, only after it exits 0 with a non-empty answer
        #[arg(long)]
        write: bool,
        /// Keep the block's unrecorded paragraphs whole above the projected
        /// entries, under an unrecorded marker, instead of refusing to write.
        /// Built-in renderer only
        #[arg(long)]
        keep_unrecorded: bool,
    },
    /// Append or list structured cross-change announcements (never policy input)
    Message {
        /// Change the announcement is recorded against or listed for
        /// (omit with --list to scan across open and closed changes)
        #[arg(required_unless_present = "list")]
        change: Option<String>,
        /// List recorded messages instead of appending one (read-only).
        /// Omit CHANGE to scan across open and closed changes, newest first
        #[arg(
            long,
            conflicts_with_all = ["summary", "detail", "delivery_file"]
        )]
        list: bool,
        /// Announcement class (required when recording; filters when listing)
        #[arg(long = "type", value_enum, required_unless_present = "list")]
        message_type: Option<MessageType>,
        /// Required single-line summary when recording
        #[arg(long, required_unless_present = "list")]
        summary: Option<String>,
        /// Optional longer detail
        #[arg(long)]
        detail: Option<String>,
        /// With --list, emit JSON output; when recording, optional JSON metadata object
        #[arg(long, num_args = 0..=1, default_missing_value = "")]
        json: Option<String>,
        /// arc-forge-delivery/1 attempt and separate outcome evidence; identical retries are idempotent. Authorizes nothing
        #[arg(long)]
        delivery_file: Option<PathBuf>,
        /// Advisory severity (defaults to info when recording; filters when listing)
        #[arg(long, value_enum)]
        severity: Option<MessageSeverity>,
        /// With --list, only messages created at or after this ISO 8601 instant.
        /// Imports preserve origin timestamps; replay without this filter to
        /// recover older imported messages
        #[arg(long, requires = "list")]
        since: Option<String>,
    },
    /// Scan messages across open and closed changes (newest first)
    ///
    /// Aggregate reads name unreadable changes with their errors on stderr and retain
    /// readable changes; a selected unreadable change fails
    Messages {
        /// Only messages recorded against this change
        #[arg(long, id = "change_flag")]
        change: Option<String>,
        /// Only announcements of this class
        #[arg(long = "type", value_enum)]
        message_type: Option<MessageType>,
        /// Only announcements with this severity
        #[arg(long, value_enum)]
        severity: Option<MessageSeverity>,
        /// Only messages created at or after this ISO 8601 instant. Imports
        /// preserve origin timestamps; replay without this filter to recover
        /// older imported messages
        #[arg(long)]
        since: Option<String>,
        /// Emit the machine-readable JSON view instead of text
        #[arg(long)]
        json: bool,
    },
    /// Lead-facing queue rollup: open changes, active claims, and outstanding debt
    /// (arc-inbox/11 schema)
    ///
    /// Aggregate reads name unreadable changes with their errors on stderr and retain
    /// readable changes. A selected unreadable change fails. Each JSON
    /// debt-owed row carries the same `debt` object as `arc status --json`
    /// alongside the flat debt fields. Recorded producer models that
    /// are missing, placeholders or session ids print as model not recorded. JSON
    /// production identities and review coverage retain raw values with model_recorded:
    /// false; valid models omit the flag.
    Inbox {
        /// Restrict to changes assigned to this harness
        #[arg(long = "assigned-to")]
        assigned_to: Option<String>,
        /// Emit the machine-readable JSON view instead of text
        #[arg(long)]
        json: bool,
    },
    /// Show a tagged program in dependency order (arc-chain/5 schema)
    ///
    /// With --review, each member's `debt_standing` is `declared` before it integrates,
    /// `owed` after, and `discharged` once a review answers it; `debt_outstanding` is true
    /// only for `owed` Aggregate reads name unreadable changes with their errors on stderr
    /// and retain readable changes; a selected unreadable change fails Records no events;
    /// ledger reads do not require a parseable append policy.
    Chain {
        /// The tag naming the program to render
        tag: String,
        /// Emit the machine-readable JSON view instead of text
        #[arg(long)]
        json: bool,
        /// Include final-patchset review provenance
        #[arg(long)]
        review: bool,
    },
    /// Atomically claim the highest-priority ready change
    Take {
        /// Require every supplied tag (repeatable)
        #[arg(long)]
        tag: Vec<String>,
        /// Lease duration (positive integer with s, m, or h suffix; default 2h)
        #[arg(long)]
        ttl: Option<String>,
        /// Print the full status JSON for the taken change
        #[arg(long)]
        json: bool,
    },
    /// Append dependency, tag, or assignment metadata to an open change
    Metadata {
        /// Change the metadata is appended to
        change: String,
        /// Declare a change that must integrate before this one is ready (repeatable)
        #[arg(long = "blocked-by")]
        blocked_by: Vec<String>,
        /// Withdraw a declared prerequisite (repeatable)
        #[arg(long = "remove-blocked-by")]
        remove_blocked_by: Vec<String>,
        /// Require this change and another to land together (repeatable). Pass
        /// `<change>` for the same repository or `<project>::<change>` for a
        /// registered partner repository; see `arc guide change-landing`
        #[arg(long = "lands-with")]
        lands_with: Vec<String>,
        /// Withdraw a must-land-together relation (`<change>` or
        /// `<project>::<change>`); needs --reason (repeatable)
        #[arg(long = "remove-lands-with")]
        remove_lands_with: Vec<String>,
        /// Why a withdrawn must-land-together relation no longer holds
        #[arg(long)]
        reason: Option<String>,
        /// Add a batch/query tag (repeatable)
        #[arg(long)]
        tag: Vec<String>,
        /// Withdraw a tag (repeatable)
        #[arg(long = "remove-tag")]
        remove_tag: Vec<String>,
        /// Assign to a harness (advisory; latest wins; "" clears)
        #[arg(long)]
        assign: Option<String>,
        /// Scheduling priority (higher values are taken first; default 0)
        #[arg(long)]
        priority: Option<i32>,
        /// Print the current metadata as arc-metadata/1 JSON
        #[arg(long)]
        json: bool,
    },
    /// Declare that this change is being iterated on, or clear the declaration
    Iterating {
        /// Change whose iteration declaration is changed
        change: String,
        /// Clear the iteration declaration
        #[arg(long)]
        off: bool,
    },
    /// Record a lead's intent for one active review guard
    ///
    /// Read review_guards from status for the exact pending token. This
    /// lead-only decision needs a declared actor and an existing kept
    /// rationale on the same change. It performs no action and grants no
    /// permission. A changed basis needs a fresh decision.
    GuardDecision(review_guards::Args),
    /// Override the review-round limit for one open change without editing config files
    ///
    /// Lead-only. A positive count sets the routing limit. It also sets the
    /// final-round integration threshold if an applicable count was declared
    /// by `begin --review-rounds N`, a plan, a milestone or repository policy.
    /// Without such a declaration it affects only routing. `unlimited` removes
    /// the routing limit and disables final-round integration for this change.
    ReviewRounds {
        /// Open change whose review-round limit is updated
        change: String,
        /// New round limit: a positive integer (`3`, `4`, ...) or `unlimited`
        #[arg(value_name = "N|unlimited")]
        rounds: crate::model::ReviewRoundsArg,
        /// Optional reason recorded beside the override
        #[arg(long)]
        reason: Option<String>,
    },
    /// Machine-readable status report (the versioned arc-status/27 schema).
    ///
    /// `operator_corrections` links ruling references to dispatches and
    /// separately reported delivery and result evidence. See arc guide rules-runs.
    /// `review_guards` gives pending tokens, decision history and evidence
    /// after a request for changes. See `arc guide repair`.
    /// `debt_standing` is `declared` before the change integrates, `owed` after, and
    /// `discharged` once a review answers the debt; `debt_outstanding` is true only for
    /// `owed`. Forge observed and resolved head matches are separate; hosted checks apply
    /// only to their recorded PR identity and the patchset's approval anchor. Content and
    /// trailer rewrite successors require a fresh snapshot. Forge diagnostics expose
    /// conflicting or invalid observations; their projections remain unresolved and cannot
    /// establish forge readiness. Every verdict names its recorded origin, actor claims and
    /// admission provenance. Content coverage is separate from receiver gating eligibility.
    /// Readiness uses the integration shape resolved for the recorded target. Use check
    /// --shape to evaluate an explicit alternative. comparison_patchset names the closure's
    /// source patchset when recorded, otherwise the newest snapshot;
    /// head_matches_comparison_patchset compares its head. head_matches_latest_patchset
    /// always compares the newest snapshot. An unreadable selected change fails; unreadable
    /// neighboring changes are named with their errors on stderr and omitted from the
    /// dependency observation. An unreadable prerequisite cannot count as integrated
    /// Includes retained provisional deliveries, routing recipients, local merges and
    /// dispositions. Unfinished transitions include observed refs, event state, retained
    /// intent and recovery command. Recorded producer models that are missing, placeholders
    /// or session ids print as model not recorded. JSON production identities and review
    /// coverage retain raw values with model_recorded: false; valid models omit the flag.
    /// Operator correction history and affected dispatches follow status.
    /// With a registry file, bindings and author facts appear as
    /// `review_context`; see `arc guide debt-clearance`.
    /// Gate rows carry recorded wait, preparation, command wall and CPU time and
    /// host observations; see `arc guide change-gates`.
    Status {
        /// Change to act on. Omitted, it is inferred from the current branch,
        /// then from the worktree the command runs in
        change: Option<String>,
        /// Accepted for compatibility; status output is always JSON
        #[arg(long)]
        json: bool,
        /// Print one compact single-line status summary instead of JSON
        #[arg(long, conflicts_with_all = ["json", "at"])]
        line: bool,
        /// Replay state as of this event ID ("what did the actor see?")
        #[arg(long)]
        at: Option<String>,
    },
    /// Report whether declared prerequisite changes have integrated
    ///
    /// Aggregate reads name unreadable changes with their errors on stderr and retain
    /// readable changes; a selected unreadable change fails
    BlockerStatus {
        /// Change to act on. Omitted, it is inferred from the current branch,
        /// then from the worktree the command runs in
        change: Option<String>,
    },
    /// Dependency probe: exit 0 ready, 1 blocked, 2 on lookup/ledger errors
    ///
    /// Aggregate reads name unreadable changes with their errors on stderr and retain
    /// readable changes; a selected unreadable change fails
    IsBlocked {
        /// Change to act on. Omitted, it is inferred from the current branch,
        /// then from the worktree the command runs in
        change: Option<String>,
        /// Emit arc-blocker-status/1 JSON while preserving exit codes (0 ready, 1 blocked, 2 error)
        #[arg(long)]
        json: bool,
    },
    /// Replay raw ledger events as NDJSON, optionally following new events, or
    /// resolve one exact event by ID (`--id`) without reducing change state
    ///
    /// Records no events and writes nothing to the ledger, so a read-only ledger replays;
    /// ledger reads do not require a parseable append policy. With `--id <EVENT_ID>`,
    /// resolves the exact event directly from raw repository and change event files
    /// (plus import batches) without replaying or reducing any change, emitting one
    /// `arc-event/1` JSON object (`scope`, `change_id`, `event_id`, `event`) or failing
    /// explicitly as `missing`, `ambiguous`, or `unreadable`. Local IDs are totally ordered
    /// by issuance across processes. ID cursors wait below unresolved provisional
    /// reservations. Imported events keep their origin IDs; follow emits unseen imports in
    /// each read. Follow waits on the workspace feed, with a fallback read every
    /// 30 seconds for writes without notices. If the feed cannot be followed,
    /// it polls with a backoff from 100 milliseconds to one second.
    Events {
        /// Continue emitting matching events appended after the replay
        #[arg(long)]
        follow: bool,
        /// Resolve one exact event ID across repository and change ledgers without
        /// replaying change state; emits one arc-event/1 JSON record or fails
        /// explicitly as missing, ambiguous, or unreadable
        #[arg(long = "id", conflicts_with_all = ["follow", "since", "tag", "exec_command"])]
        event_id: Option<String>,
        /// Limit events to one exact change ID or unique prefix
        #[arg(long, id = "change_flag")]
        change: Option<String>,
        /// Limit events to the changes carrying all supplied tags (repeatable)
        #[arg(long)]
        tag: Vec<String>,
        /// Read the repository's own events instead of a change's
        #[arg(long, conflicts_with_all = ["change_flag", "tag"])]
        repository: bool,
        /// Limit events to one raw kebab-case event_type value
        #[arg(long = "type")]
        event_type: Option<String>,
        /// Start replay with IDs strictly greater than this cursor. Local
        /// IDs are totally ordered by issuance across processes; imports keep
        /// origin IDs. Follow emits all subsequently discovered events,
        /// including imports below the cursor. To recover older imports
        /// already present at restart, replay without --since and deduplicate
        /// by event ID. Replay withholds IDs at or above unresolved provisional
        /// reservations; a cursor crossing one refuses and names the boundary
        #[arg(long)]
        since: Option<ulid::Ulid>,
        /// Run an operator command `sh -c <cmd>` for every emitted event, with its NDJSON line on
        /// stdin and ARC_EVENT_ID, ARC_EVENT_TYPE, and ARC_CHANGE_ID set. A
        /// handler may exit without reading its line. A failing handler is a
        /// warning and never stops the stream. Project write confinement does
        /// not apply to this operator handler.
        #[arg(long = "exec")]
        exec_command: Option<String>,
    },
    /// Wait for a change, or a tagged series, to reach a ledger-derived condition
    ///
    /// Aggregate reads name unreadable changes with their errors on stderr and retain
    /// readable changes; a selected unreadable change fails Records no events; ledger reads
    /// do not require a parseable append policy.
    ///
    /// Waits on the workspace feed, re-reading on a notice for a selected change,
    /// its repository, or unreadable or lost notices. Journal artifacts follow
    /// notices for their journal. A fallback read every 30 seconds covers writes
    /// without notices. If the feed cannot be followed,
    /// polling backs off from 100 milliseconds to one second. Stage and lease
    /// clocks wake at their deadlines; Git-derived conditions are checked each
    /// second using held ledger history.
    Watch {
        /// A bare `.md` filename held only by another known journal is refused,
        /// naming its owning journal and project.
        /// Change to act on. Omitted, it is inferred from the current branch,
        /// then from the worktree the command runs in
        change: Option<String>,
        /// Watch every change carrying all supplied tags (repeatable)
        #[arg(long)]
        tag: Vec<String>,
        /// With --tag: return when any one member reaches a condition
        #[arg(long, conflicts_with = "all")]
        any: bool,
        /// With --tag: return when every member has reached a condition
        #[arg(long)]
        all: bool,
        /// Condition to wait for (repeatable, comma-separated): `snapshot`,
        /// `stalled`, `reviewed`, `approved`, `gates-green`, `ready`,
        /// `blocked`, `brief-recorded`, `integrated`, or `closed`.
        ///
        /// `stalled` is a stage clock, not an activity check: it holds once
        /// the change's live claim has sat in one stage longer than that
        /// stage's budget (`arc claim --stage-budget`), counted from its last
        /// `arc stage`, or from the claim while it is still at `launch`. Only
        /// `arc stage`, re-reporting the current stage included, or a
        /// snapshot under the claim restarts the clock; output, logs, and
        /// claim renewals do not. The reached line and the JSON name the
        /// stage, its age, and its budget. On a journal artifact, whose
        /// claim takes stages but no stage budgets, `stalled` means the
        /// claim's lease ran out.
        ///
        /// `reviewed` returns on any verdict against the patchset under
        /// review, whatever it concluded, and names the verdict event so the
        /// caller can read which. `approved` returns on the latest approving
        /// verdict, including a provisional approval and its reason.
        /// `gates-green` waits for every required gate to be green at the
        /// current head. `blocked` and `brief-recorded` name their events.
        /// `ready` is stricter and different: approved, gates green, no
        /// blockers — a review asking for changes never satisfies it, so
        /// waiting on `ready` for a dispatched review cannot tell a reviewer
        /// still working from one that answered.
        #[arg(long, value_enum, value_delimiter = ',', required = true)]
        until: Vec<commands::WatchUntil>,
        /// With `--until item-ready` or `wave-done`: restrict the watch to one
        /// declared wave of the progress series
        #[arg(long)]
        wave: Option<String>,
        /// Fail with exit 2 after this many seconds. Each Git probe a check
        /// runs, and any other child it waits for without a timeout of its
        /// own, shares this deadline with its pipe cleanup: the child's
        /// process group is killed when the deadline passes, and unfinished
        /// pipe workers are detached. A child that dies or closes its input
        /// mid-check fails the check, and a check failing after the deadline
        /// reports the timeout
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
        timeout: Option<u64>,
        /// Run an operator command `sh -c <cmd>` once when a condition is reached, with the
        /// reached `arc-watch/1` document `--json` prints on stdin and
        /// ARC_EVENT_TYPE set to `watch-reached`. ARC_EVENT_ID and
        /// ARC_CHANGE_ID carry the document's values, empty where it names
        /// none. The hook may exit without reading its stdin; a hook that
        /// fails is a warning, and the watch still exits 0. Project write
        /// confinement does not apply to this operator handler.
        #[arg(long = "exec")]
        exec_command: Option<String>,
        /// Emit the outcome as one `arc-watch/1` JSON object: `schema`,
        /// `event_type` (`watch-reached` or `watch-timeout`), and
        /// `condition`, the one reached or, on a timeout and under `--all`,
        /// every awaited one joined by commas. A reached change adds
        /// `change_id`, `event_id` when an event satisfied the condition,
        /// `provisional` on a provisional approval, and for `stalled`
        /// `stage`, `age_seconds`, and `budget_seconds`. `--all` lists one
        /// such member object per change under `changes`. A journal artifact
        /// names `file` and `claim_id`
        #[arg(long)]
        json: bool,
    },
    /// Export one change as a deterministic, versioned JSON bundle.
    ///
    /// By default (`--scope change-closure`), exports the verified transitive
    /// dependency closure of the selected change: its own events, required
    /// related changes (supersession, forge sources and predecessors, candidate
    /// briefs), and only repository events referenced by that closure
    /// (transitive rewrites and withdrawals, candidate ancestry and reused
    /// evaluations/reads, baselines, landings, dispatches, retained cost facts,
    /// and disclosures). Unrelated repository events, unrelated rewrites, and
    /// `blocked_by` scheduling prerequisites stay out of ordinary delivery;
    /// cyclic, incomplete, or contradictory dependencies refuse before anything
    /// is written. Pass `--scope full-repository` for explicit full-repository
    /// event transport beside the change; `arc replica export` remains the
    /// distinct command for replica pairing and authority exchange.
    ///
    /// History checksums hash compact JSON with recursively sorted object keys and a
    /// newline after each event, independent of stored field order. Exporter/project
    /// metadata is distinct from the preserved event origins. Includes a role-labelled Git
    /// object list derived from the exported events, including a delta's suffix and
    /// repository events. The summary counts objects by role; transports must deliver them
    /// before import. The commits a recorded rewrite replaced and retained for this change
    /// or in repository scope are listed with the role `retention-commit`. A commit a forge fact records as the
    /// provider's own is listed with the role `observed-commit` only where this repository
    /// holds it; an exporter that never fetched it does not oblige the receiver to. The
    /// commits and trees the repository events' received candidate evidence names are
    /// listed as `received-commit` and `received-tree` on the same terms. --custody-dir
    /// writes an optional arc-custody-bundle/1 sidecar: the retained content the exported
    /// forge observations and the repository events' received candidate evidence reference,
    /// which ledger custody holds, copied once per digest beside a manifest.json. Content
    /// absent or damaged here gets an explicit unavailable entry and the manifest and
    /// summary say incomplete; no archive claims complete custody it does not hold. The
    /// bundle binds the manifest's digest. The sidecar is finished beside its directory.
    /// --output, --objects-json, --git-bundle and --custody-dir must name separate locations,
    /// none inside another, and file destinations must not be directories; an overlap is
    /// refused before anything is written. The sidecar is published first, then the object
    /// list, Git bundle and event bundle; a failure removes what was published and restores
    /// what it replaced, so a previous file keeps its bytes, an empty directory stays empty
    /// and no bundle names a missing sidecar. Nonportable cost facts or bindings refuse
    /// transport; recording locators and unclassified cost reasons are never emitted.
    /// Recorded events are preserved. Records no events, initializes no replica and writes
    /// nothing to the ledger or Git refs, so a read-only ledger exports; ledger reads do not
    /// require a parseable append policy.
    /// Export one change as a deterministic, versioned JSON bundle.
    ///
    /// By default (`--scope change-closure`), exports the verified transitive
    /// dependency closure of the selected change: its own events, required
    /// related changes (supersession, forge sources and predecessors, candidate
    /// briefs), and only repository events referenced by that closure
    /// (transitive rewrites and withdrawals, candidate ancestry and reused
    /// evaluations/reads, baselines, landings, dispatches, retained cost facts,
    /// and disclosures). Unrelated repository events, unrelated rewrites, and
    /// `blocked_by` scheduling prerequisites stay out of ordinary delivery;
    /// cyclic, incomplete, or contradictory dependencies refuse before anything
    /// is written. Pass `--scope full-repository` for explicit full-repository
    /// event transport beside the change; `arc replica export` remains the
    /// distinct command for replica pairing and authority exchange.
    ///
    /// History checksums hash compact JSON with recursively sorted object keys and a
    /// newline after each event, independent of stored field order. Exporter/project
    /// metadata is distinct from the preserved event origins. Includes a role-labelled Git
    /// object list derived from the exported events, including a delta's suffix and
    /// repository events. The summary counts objects by role; transports must deliver them
    /// before import. The commits a recorded rewrite replaced and retained for this change
    /// or in repository scope are listed with the role `retention-commit`. A commit a forge fact records as the
    /// provider's own is listed with the role `observed-commit` only where this repository
    /// holds it; an exporter that never fetched it does not oblige the receiver to. The
    /// commits and trees the repository events' received candidate evidence names are
    /// listed as `received-commit` and `received-tree` on the same terms. --custody-dir
    /// writes an optional arc-custody-bundle/1 sidecar: the retained content the exported
    /// forge observations and the repository events' received candidate evidence reference,
    /// which ledger custody holds, copied once per digest beside a manifest.json. Content
    /// absent or damaged here gets an explicit unavailable entry and the manifest and
    /// summary say incomplete; no archive claims complete custody it does not hold. The
    /// bundle binds the manifest's digest. The sidecar is finished beside its directory.
    /// --output, --objects-json, --git-bundle and --custody-dir must name separate locations,
    /// none inside another, and file destinations must not be directories; an overlap is
    /// refused before anything is written. The sidecar is published first, then the object
    /// list, Git bundle and event bundle; a failure removes what was published and restores
    /// what it replaced, so a previous file keeps its bytes, an empty directory stays empty
    /// and no bundle names a missing sidecar. Nonportable cost facts or bindings refuse
    /// transport; recording locators and unclassified cost reasons are never emitted.
    /// Recorded events are preserved. Records no events, initializes no replica and writes
    /// nothing to the ledger or Git refs, so a read-only ledger exports; ledger reads do not
    /// require a parseable append policy.
    Export(ExportCliArgs),
    /// Import arc-bundle/6 or /5 into this repository's local store.
    ///
    /// Imported events retain their origin IDs, including IDs below a previously observed
    /// cursor; subsequent local IDs follow the held floor. Received-byte digest,
    /// dependency-closure completeness and acyclicity, object availability, and publishing
    /// authorization are checked before publication; any refusal writes nothing. An
    /// authorization refusal names the blocking event, its origin and missing capability,
    /// whether it is required by or outside the change's dependency closure, and a bounded
    /// remedy (re-export with a scoped bundle when outside; obtain an explicit grant or an
    /// authority-native replacement when inside). Unless --provenance-only is selected,
    /// every listed Git
    /// object must exist locally before any events or refs are written. Availability checks
    /// never fetch from a promisor remote. Bundles without an objects field retain advisory
    /// commit checks. Received source/tested/report heads that are held must be raw commits
    /// with their claimed trees; absent heads remain external claims. Tags are not peeled.
    /// These checks precede event, ref and custody publication. Held received originals are
    /// pinned under `refs/arc/retained/`. A candidate's optional original evidence-request
    /// digest binds its received document and declarant. Records without that intent remain
    /// readable and importable without establishing a registration retry. New rewrite
    /// events discard sender judgments and establish dependency-consistent approval carry
    /// against local objects (`arc guide rewrites-evidence`). Cyclic judgment states refuse
    /// with "rewrite judgments do not stabilize; nothing was imported" before publication.
    /// A rewrite event's retention refs are held under `refs/arc/retained/` for the imported
    /// change, and in repository scope, where the commit is here; a name that is no retention
    /// ref is refused, and events naming none import unchanged. Once the events are published,
    /// every commit the ledger cites that the bundle's object list delivered, that is here,
    /// and that no ref reaches is held under `refs/arc/retained/<change>/<subject>/<commit>`
    /// once per commit, leaving every name that already stands, and printed as `retained:
    /// <ref> <commit>`; --dry-run creates none (`arc guide change-bundles`). A projected
    /// falsification revision requires an active, uncontradicted rewrite admitted with
    /// rewrite authority. Legacy transport without an authorization receipt cannot move
    /// a revision or prove identity. Full and delta histories replay with the same
    /// admitted proof before publication. Paired stores and receivers
    /// with enrollments require a transport-asserted publisher and exact received-byte
    /// SHA256. Operator enrollment authorizes each introduced origin and capability; actor
    /// strings remain claims. Admission and its private authorization receipt publish
    /// atomically. Receipt permissions bind full canonical content and scope. Enrollment is
    /// revalidated under the publication lock; unpublished failures leave the format stamp
    /// unchanged. --provenance-only permits missing objects; it never bypasses
    /// authorization. --custody-dir installs an arc-custody-bundle/1 sidecar into the
    /// ledger's custody. The bundle must bind the manifest's digest; the manifest, its
    /// change, its entries against the references of the bundled change and repository
    /// events, every path, length and sha256, and the absence of symlinks are all checked
    /// before any event, ref or file is written, and corrupt content or an unsafe path
    /// refuses the whole import. Content already held is not copied again, and installation
    /// is reported only after the events are published; a failure there says so and
    /// repeating the import finishes it. A ledger `custody/` or `custody/sha256` directory
    /// that is a symlink refuses the import before any event is published. Unavailable
    /// entries stay unavailable and the summary says incomplete. A bundle that binds a
    /// sidecar imported without one reports how many references stay unavailable, the
    /// manifest it binds and the flag that installs it. Import initializes no replica. A
    /// listed `observed-commit` held here is pinned under `refs/arc/retained/` for the
    /// imported change. Candidate events stamp store format 7, including evaluations,
    /// selections, and promotions without a registration in the bundle. Events without
    /// model provenance retain that absence. Admitted map withdrawals apply even to maps
    /// already held; invalid withdrawal targets are refused before anything is written. So
    /// is a change history no command could have written: work after the change closed, an
    /// audit or post-integration disposition before it integrated, or a post-integration
    /// disposition on a finding that was resolved, accepted-risk, or obsolete when the
    /// change shipped, or a landing completion naming a member at a patchset or source
    /// head that member's ledger here does not hold. The bundled member and held
    /// partners follow the same combined repository history, including admitted rewrites
    /// arriving with the completion; a signature-only successor needs no newer
    /// partner patchset. Nonportable cost facts or bindings
    /// refuse transport: recording
    /// locators and unclassified cost reasons are not admitted. A newly admitted candidate
    /// evidence attachment requires its registration's original requested-evidence digest
    /// and matching declarant. Already-held attachments without an intent stay readable as
    /// unbound claims; their presence never implies producer consent
    Import(ImportCliArgs),
    /// Prepare a delivered change on the paired integration authority (lead only).
    ///
    /// Admission precedes local checkout binding, exclusive scoped signing, snapshotting at
    /// the delivered base and bound brief, local gates, and baseline/final probes.
    /// Execution or observation errors remain distinct from failed gates and probe
    /// discrimination. Preparation records evidence and returns readiness; it records no
    /// judgment. A local review still owed normally exits 3. JSON includes structured
    /// custody counts from the latest import step, with phase planned, installed or
    /// not-supplied. Moved authoritative history requires explicit rebase, snapshot, and
    /// review. Stops at the first failure and reports refs, objects, events and pending
    /// rewrite recovery state, including effects preceding event publication. Unpublished
    /// bindings report administrative ownership and allocation proof; retry can finish a
    /// locally owned, empty, index-free checkout after guarded identity checks. Unrelated
    /// contents or changed ownership refuse recovery. Commands carry executable argv/cwd;
    /// internal bindings and signature checks are identified separately. Local event IDs
    /// follow admitted history even when the sender's clock is ahead. Retrying the same
    /// delivery reuses admission, checkout binding, signature recovery, and snapshot.
    /// Dry-run validates admission and local state without allocating, signing, executing
    /// checks, creating objects, or recording evidence; future outcomes are conditional.
    /// JSON emits one arc-accept/1 transcript. A delivery whose bundle binds an
    /// arc-custody-bundle/1 sidecar installs it with --custody-dir, judged as `arc import
    /// --custody-dir` judges it, in the import preview and before any effect. Without the
    /// flag the transcript says custody is unavailable, names the bound manifest digest and
    /// the flag. Populated checkouts use .arc/worktrees.toml preparation. Path-stable build
    /// storage remains outside checkout cleanup and is leased while used.
    Accept(AcceptCliArgs),
    /// Pair independent stores and move integration authority with files.
    ///
    /// Checkout paths and ownership belong to the recording replica. Local checkout
    /// bindings take precedence; relayed bindings grant no cleanup rights.
    Replica {
        #[command(subcommand)]
        cmd: Option<ReplicaCmd>,
    },
    /// Integration preflight under the resolved target shape or --shape; exit code identifies the first blocker.
    ///
    /// arc-check/4 reports recorded origins, admission provenance, content
    /// coverage, gating eligibility, and the selected authorizing verdict.
    /// A `none = "<reason>"` declaration in the invoking checkout's
    /// .arc/changelog.toml silences no-changelog-entry and prints its reason;
    /// JSON includes the optional changelog_none reason. This declaration
    /// uses the invoking checkout, like debt advisory thresholds, rather than
    /// the change's target branch. An unreadable declaration warns on stderr
    /// and declares nothing; readiness and the exit code are unchanged.
    /// Contribution-trailer advice never changes readiness or the exit code:
    /// a commit lacking an applicable projected role trailer (`Planned-by`,
    /// `Implemented-by`, `Reviewed-by`, `Orchestrated-by`) notes auto-stamping
    /// by `arc integrate` and `arc land` when enabled and names `arc rewrite
    /// trailers --sync` (plus `--from <rev> --append <line>` when bulk-safe),
    /// and a role line carrying a placeholder or a session id names `arc
    /// rewrite trailers --from <rev> --edits <file>`, to run before
    /// integration.
    ///
    /// Invalid `Witness:` or `Change-size:` gate trailers (or unreadable
    /// target-branch `invariants` lists) appear in `gate_declaration_errors`
    /// and raise `gates-not-green` (exit 5), alongside invalid budget
    /// declarations (`budget_errors`).
    ///
    /// A change behind its target lists `merged-tree-unevaluated` beside
    /// `needs-rebase` under every shape, `ff-only` included, until the merge
    /// is evaluated; the exit code is the first listed, so `needs-rebase`
    /// (11) shadows `merged-tree-unevaluated` (14).
    ///
    /// Unreadable neighboring changes are named with their errors on stderr;
    /// an unreadable selected change fails and an unreadable prerequisite
    /// cannot authorize integration
    ///
    /// Human blocker reports name the guide topics owning their recovery rules.
    #[command(after_help = blockers::exit_status_help())]
    /// Operator correction history and affected dispatches follow status.
    /// With a registry file, bindings and author facts appear as
    /// `review_context`; see `arc guide debt-clearance`.
    Check {
        /// Evaluate explicit unsigned staging preparation and local provisional prerequisites.
        /// An authority offer in flight reports an integrate --provisional --dry-run
        /// command with an explicit recipient for the same readiness evaluation.
        /// The command retains the selected staging destination.
        #[arg(long, conflicts_with = "tag")]
        provisional: bool,
        /// Staging destination under arc/provisional/<local-replica>/; requires --provisional.
        #[arg(long, requires = "provisional")]
        into: Option<String>,
        /// Change to act on. Omitted, it is inferred from the current branch,
        /// then from the worktree the command runs in
        change: Option<String>,
        /// Integration shape to evaluate; defaults resolve from each selected
        /// destination's local branch ref, independently of same-named tags
        #[arg(long, value_enum)]
        shape: Option<integration::Shape>,
        /// Check every change carrying all supplied tags
        #[arg(long)]
        tag: Vec<String>,
        /// Print a full readiness checklist of every gate condition
        #[arg(long)]
        explain: bool,
        /// Emit all blockers and the resulting exit code as JSON
        #[arg(long, conflicts_with = "tag")]
        json: bool,
    },
    /// Acquire or renew an advisory executor claim on a change or a journal artifact.
    ///
    /// Journal artifact claims require a declared actor (--actor/ARC_ACTOR), harness
    /// (--harness/ARC_HARNESS), and session (--session/ARC_SESSION).
    Claim {
        /// A bare `.md` filename held only by another known journal is refused,
        /// naming its owning journal and project.
        /// Change to act on, or a journal artifact filename ending in `.md`.
        /// Omitted, the change is inferred from the current branch, then from
        /// the worktree the command runs in
        change: Option<String>,
        /// Lease duration (positive integer with s, m, or h suffix; default 2h).
        /// A journal artifact renewal retains its current duration when omitted;
        /// a supplied duration replaces it and runs from the renewal timestamp
        #[arg(long)]
        ttl: Option<String>,
        /// Override one stage budget as <name>=<duration> (repeatable; a
        /// change's stages are budgeted, an artifact's lease is not). Defaults:
        /// launch=60s, started=5m, spec-read=2m, implementing=30m,
        /// verifying=15m, blocked-on=15m, snapshotted=1h
        #[arg(long = "stage-budget")]
        stage_budget: Vec<String>,
        /// Explicitly displace a claim that may be taken over: a stale one on
        /// a change, an expired one on an artifact
        #[arg(long)]
        takeover: bool,
        /// Why a lease that is not yet reclaimable is cut short, recorded on
        /// the displaced claim and verified by nobody (requires --takeover;
        /// `agent-status-absent` and `delegate-exit:<handle>` are the
        /// expected evidence, and any text is accepted)
        #[arg(long)]
        because: Option<String>,
        /// Take over another session's stale or expired claim (same takeover as `rescue --take`)
        #[arg(long, conflicts_with_all = ["ttl", "stage_budget", "takeover", "because", "release", "outcome"])]
        take: bool,
        /// Release the advisory executor claim instead of acquiring one
        #[arg(long, conflicts_with_all = ["ttl", "stage_budget", "takeover", "because", "take"])]
        release: bool,
        /// How work on a journal artifact stopped (with --release, artifacts only; default paused)
        #[arg(long, requires = "release", value_parser = ["paused", "abandoned", "expired"])]
        outcome: Option<String>,
    },
    /// Release the advisory executor claim on a change or a journal artifact
    ReleaseClaim {
        /// A bare `.md` filename held only by another known journal is refused,
        /// naming its owning journal and project.
        /// Change to act on, or a journal artifact filename ending in `.md`.
        /// Omitted, the change is inferred from the current branch, then from
        /// the worktree the command runs in
        change: Option<String>,
        /// How work on an artifact stopped (artifacts only; default paused).
        /// `paused` leaves it open for a successor, `abandoned` ends this
        /// approach, `expired` closes a lease that has run out
        #[arg(long, value_parser = ["paused", "abandoned", "expired"])]
        outcome: Option<String>,
    },
    /// Record typed executor progress (requires an owned live claim)
    #[command(allow_missing_positional = true)]
    Stage {
        /// A bare `.md` filename held only by another known journal is refused,
        /// naming its owning journal and project.
        /// Change to act on, or a journal artifact filename ending in `.md`.
        /// Omitted, the change is inferred from the current branch, then from
        /// the worktree the command runs in
        change: Option<String>,
        /// Progress stage recorded on the owned claim
        #[arg(value_enum)]
        stage: commands::StageArg,
        /// Acquire a default claim first when this session has no live claim
        #[arg(long)]
        claim: bool,
        /// Free-text detail recorded with the stage
        #[arg(long)]
        note: Option<String>,
        /// Read the stage note from a file ('-' for stdin)
        #[arg(long, conflicts_with = "note")]
        note_file: Option<String>,
        /// Structured blocked-on referent: brief:vN, finding:ID, change:ID, or external
        #[arg(long)]
        blocker: Option<String>,
    },
    /// Rewrite a change as one commit on its base, with the same tree, and record it as a
    /// new patchset.
    ///
    /// Evidence and verdicts on the earlier heads stay with those heads; the single commit
    /// is gated and reviewed like any other patchset. A failed commit or hook-modified tree
    /// restores the original head, index, and tracked files; untracked files are retained.
    /// Obstructing paths are moved to a reported recovery directory under
    /// <git-common-dir>/arc/squash-recovery/. Over another actor's live claim, a squash
    /// without --contributors or --solo refuses before the branch moves. The change stays
    /// locked from that check until the patchset is recorded, so a command acting on the
    /// change while the commit is made reports the lock busy
    Squash {
        /// Change to act on. Omitted, it is inferred from the current branch,
        /// then from the worktree the command runs in
        change: Option<String>,
        /// Message for the single commit
        #[arg(long, short = 'm')]
        message: String,
        #[command(flatten)]
        attribution: AttributionOpts,
    },
    /// Record the current branch head as a patchset with explicit base and brief binding.
    ///
    /// Refuses reserved-domain author or committer addresses in introduced commits,
    /// regardless of --base; see `arc guide change-integration` for the domains and re-authoring.
    /// Accept preserves the delivered binding and contributor declaration through
    /// signature-only preparation; snapshots record evidence, never a judgment. A head
    /// whose rewrite invalidated approval requires a fresh patchset, even when the latest
    /// patchset's mapped head already matches the branch. Re-approval requires a verdict on
    /// that fresh patchset. The replay `arc rebase` performs itself carries a matching
    /// patchset's author coordinates, or completed bound-run attribution established at
    /// the original head before replay; the replaying session is not its implementer.
    /// That replay runs where the project's configuration cannot define a merge driver or filter, and arc reads its result from the ref Git updated, not from
    /// command output. Ordinary snapshots derive executor authorship from completed, bound
    /// runs when no --contributors, --solo or --on-behalf-of is supplied; the exact evidence
    /// and conservative fallback rule is in `arc guide debt-review`. Explicit attribution
    /// takes precedence. At unchanged content, an explicit --on-behalf-of (also supplied by ARC_ON_BEHALF_OF) differing from the
    /// latest effective author records a fresh patchset. An equal or omitted subject
    /// preserves that patchset and its attribution; the unchanged output names the
    /// effective subject. Earlier verdicts remain bound to their original patchsets.
    /// Each recorded patchset stores its own `merge_base(base, head)..head` diff
    /// footprint and prints compact footprint and post-review scope-drift lines.
    Snapshot {
        /// Change to act on. Omitted, it is inferred from the current branch,
        /// then from the worktree the command runs in
        change: Option<String>,
        /// Override the recorded base revision
        #[arg(long)]
        base: Option<String>,
        /// Brief version this patchset implements (defaults to latest)
        #[arg(long)]
        brief_version: Option<usize>,
        /// Run verification after recording the patchset, reusing the newest
        /// green evidence at the same tree and running the rest
        #[arg(long)]
        verify: bool,
        /// Gate name from .arc/gates.toml (repeatable with --verify). Names must
        /// be unique and declared; invalid names refuse before any write
        #[arg(long)]
        gate: Vec<String>,
        /// Run every gate declared for the change profile
        #[arg(long)]
        all: bool,
        /// Run the selected gates even where a pass would be reused (with --verify)
        #[arg(long)]
        rerun: bool,
        #[command(flatten)]
        attribution: AttributionOpts,
        /// Amend one patchset's contributors before any verdict exists
        #[arg(
            long,
            value_name = "PATCHSET",
            conflicts_with_all = [
                "base",
                "brief_version",
                "verify",
                "gate",
                "all",
                "rerun",
                "journal_ref",
                "thread",
                "squash",
                "message"
            ]
        )]
        amend: Option<String>,
        /// Squash commits in base..head into one commit before snapshotting.
        /// Requires --message; conflicts with --amend and --base. Refuses merge
        /// commits (naming `arc rebase`) and lists trailer lines absent from
        /// --message on stderr.
        #[arg(long, requires = "message", conflicts_with_all = ["amend", "base"])]
        squash: bool,
        /// Commit message for the squashed commit (with --squash)
        #[arg(long, short = 'm', requires = "squash")]
        message: Option<String>,
        #[command(flatten)]
        links: LinkOpts,
    },
    /// Keep a fact this work discovered, so `arc resume` hands it back to a
    /// compacted or cold session instead of it being re-derived
    Keep {
        /// What kind of fact: a premise checked, an approach abandoned, a
        /// constraint discovered, or something believed but not established
        #[arg(long, value_enum)]
        kind: KeptKindArg,
        /// Change to act on. Omitted, it is inferred from the current branch,
        /// then from the worktree the command runs in
        change: Option<String>,
        #[command(flatten)]
        body: BodyOpts,
        /// What established it. A fact with no evidence reads as a claim
        #[arg(long)]
        evidence: Option<String>,
        /// An event on this change the fact rests on (repeatable, exact id):
        /// a verification or reused verification, a verdict, external
        /// verdict, or audit verdict, a finding or audit finding, a
        /// disposition or audit disposition, or an earlier kept fact. An id
        /// that names no event on this change, or an event of any other kind,
        /// is refused and nothing is kept. A citation names the record the
        /// fact rests on; it does not make the fact verified, and `--kind`
        /// means what it means without one
        #[arg(long = "cites", value_name = "EVENT")]
        cites: Vec<String>,
    },
    /// Add a discussion comment
    Comment {
        /// Change to act on. Omitted, it is inferred from the current branch,
        /// then from the worktree the command runs in
        change: Option<String>,
        #[command(flatten)]
        body: BodyOpts,
        /// Patchset the comment is about (defaults to the latest)
        #[arg(long)]
        patchset: Option<String>,
        #[command(flatten)]
        anchor: AnchorOpts,
    },
    /// Record a standalone review finding
    Finding {
        /// Change to act on. Omitted, it is inferred from the current branch,
        /// then from the worktree the command runs in
        change: Option<String>,
        /// One-sentence statement of the defect
        #[arg(long)]
        summary: String,
        #[command(flatten)]
        body: BodyOpts,
        /// Record it as blocking, so integration refuses until a disposition
        /// releases it: resolved, accepted-risk, obsolete, or deferred
        #[arg(long)]
        blocking: bool,
        /// Classify the finding (repeatable). Data-safety covers loss, leaks and actions under the wrong principal
        #[arg(long = "tag", value_enum)]
        tags: Vec<crate::model::FindingTag>,
        /// Severity of the recorded finding
        #[arg(long, value_enum, default_value = "major")]
        severity: Severity,
        /// Patchset the finding is against (defaults to the latest)
        #[arg(long)]
        patchset: Option<String>,
        /// Exact observed content used by this finding (repeatable OBS:GENERATION)
        #[arg(long)]
        forge_source: Vec<String>,
        #[command(flatten)]
        anchor: AnchorOpts,
    },
    /// Reply to a comment or finding event
    #[command(allow_missing_positional = true)]
    Reply {
        /// Change to act on. Omitted, it is inferred from the current branch,
        /// then from the worktree the command runs in
        change: Option<String>,
        /// The comment or finding event being replied to
        event_id: String,
        #[command(flatten)]
        body: BodyOpts,
    },
    /// Record a finding disposition (supersedes current tips automatically)
    ///
    /// A review finding takes its disposition while the change is open. On an
    /// integrated change, a review finding left open or deferred at shipment
    /// can take a post-integration disposition. Readers show it beside the
    /// disposition the change shipped with. Recorded dispositions replay independently
    /// of receiver trust; eligibility is assessed in the receiver's projection.
    /// An audit finding takes its disposition after integration.
    /// On an open change, a `resolved` disposition citing `--commit` stands
    /// only when that commit (after admitted rewrites) is an ancestor of the
    /// change head or matches a non-merge commit in `base..head` by exact Git
    /// patch-id, and its fix survives at the head without being reverted
    /// (failing closed if history cannot be tracked); otherwise the finding
    /// remains open. A later commit-less `resolved` disposition supersedes
    /// the prior tip and leaves the finding resolved without a commit check.
    /// This survival check applies only to review findings on open changes,
    /// not to closed changes or audit findings.
    /// A disposition is not a verdict and discharges no review debt.
    #[command(
        override_usage = "arc resolve [OPTIONS] [CHANGE] <FINDING> --status <STATUS>\n       arc resolve [OPTIONS] [CHANGE] --batch-json <FILE|->"
    )]
    Resolve {
        /// Change to act on. Omitted, it is inferred from the current branch,
        /// then from the worktree the command runs in
        #[arg(
            required_unless_present = "batch_json",
            value_name = "CHANGE_OR_FINDING"
        )]
        change: Option<String>,
        /// The finding being disposed of
        finding: Option<String>,
        /// Record a nonempty JSON array of dispositions from a file or stdin (-)
        ///
        /// Each object requires finding, status and a nonblank reason (stored as evidence).
        /// Optional strings commit, evidence_event, to and override_data_safety
        /// follow the corresponding flags. Only a lead may defer. Unknown fields,
        /// repeated findings (including aliases) or any invalid item reject the
        /// whole batch. Events are published together in input order. Multiple
        /// events require Linux with hard links and atomic directory exchange
        /// on the ledger filesystem.
        ///
        /// [{"finding":"<id>","status":"disputed","reason":"Probe still fails"}]
        #[arg(long, value_name = "FILE|-", conflicts_with_all = ["finding", "status", "to", "override_data_safety", "commit", "evidence", "evidence_event"])]
        batch_json: Option<String>,
        /// How the finding stands. Resolved, accepted-risk, obsolete and deferred
        /// release a blocking finding
        #[arg(long, value_enum, required_unless_present = "batch_json")]
        status: Option<DispositionStatus>,
        /// Existing home for a deferred finding: [project::]series:item, a journal todo or feature request, or an open change
        #[arg(long)]
        to: Option<String>,
        /// Reason the lead explicitly permits deferring a data-safety finding
        #[arg(long, value_name = "REASON")]
        override_data_safety: Option<String>,
        /// Fixing commit, when one exists. On an open change, a `resolved`
        /// disposition citing a commit survives across `git rebase` and
        /// `arc rebase` when an ancestor or a non-merge commit in `base..head`
        /// carries the exact same Git patch-id and its fix survives at head;
        /// dropped, altered, reverted, or ambiguously rewritten fixes reopen
        /// the finding across `status`, `check`, `show`, and `findings` and
        /// name the invalidating commit when known. After integration it may
        /// be a commit another change landed
        #[arg(long)]
        commit: Option<String>,
        /// What supports the disposition: a probe, a command, or the reasoning
        #[arg(long)]
        evidence: Option<String>,
        /// The verification event that justifies it: a full event ID on this
        /// change, recorded or reused. Prefixes are not resolved, and this
        /// neither implies nor is implied by --evidence
        #[arg(long, value_name = "ID")]
        evidence_event: Option<String>,
    },
    /// Read review state, or record a verdict with an optional findings batch.
    /// Recorded history includes imported inputs; receiver eligibility requires
    /// admitted review-authority and operator trust for a foreign origin.
    /// Foreign verdicts cannot replace the receiver's local judgment.
    ///
    /// Once a verdict is recorded, review says whether an approval gates. That
    /// is advice about a verdict that already stands: a failure to evaluate it
    /// is a warning naming the recorded verdict, and the review still succeeds.
    /// An unreadable tie-break election grants no exception; the verdict
    /// records and reports the lookup failure.
    /// An implicit verdict on the latest patchset is refused if a rewrite
    /// invalidated its review head; run `arc snapshot` or use `--snapshot`.
    /// Explicit `--patchset` judgments may name historical work; they retain
    /// that patchset's review head and may be stale for the branch head.
    ///
    /// Authorship is read from the ledger, not from commit trailers: the
    /// patchset's recorded contributors, else its effective author, and its
    /// production record's implementer. Unless the dated tie-break election
    /// in `arc guide debt-review` applies, an approval under that implementer's
    /// model, at any effort, warns that it shows a review happened and not that
    /// it was independent of whoever wrote the work. Where `forbid_self_approval`
    /// applies, the gate rejects it as a self-approval, exactly as it rejects
    /// a reviewer matching a contributor, and says so when the verdict is
    /// recorded. Such a read never discharges review debt, regardless of
    /// self-approval policy: permission to approve does not establish
    /// independent coverage. `[policy] tiebreak_reviewers` on the committed
    /// target or operator layer waives only the model-match test on mixed-model
    /// work. The recorded model#effort and any observation must exactly match
    /// an entry in force at created_at; author actors, sessions, contributors
    /// and assumed identities remain barred. Each read retains its election
    /// or absence despite later policy edits. Its election binds to the recorded
    /// destination and supplies no exception for another `--into` target.
    /// Planning and orchestrating never
    /// refuse. The warning, the gate and debt discharge judge the verdict under
    /// the model
    /// it records and, where the reviewer's session store observed another,
    /// the observed one: either matching counts, and the warning or rejection
    /// names which model matched, with the recorded model beside an observed
    /// one.
    ///
    /// Under assessed policy an approval gates only when it clears. A target
    /// ladder must establish agent capability.
    /// Other approvals are findings reads. Integration requires declared debt
    /// over such a read and derives ineligible-review; all other bars remain.
    #[command(group(clap::ArgGroup::new("snapshot_attribution").args(["contributors", "solo"]).requires("snapshot")))]
    /// Verdicts retain observed publication authority.
    ///
    /// A verified authority refusal on a provisional delivery remains applicable across
    /// authority transfer. Clearing it requires applicable explicit supersession; event-ID
    /// order and wall clock cannot make an earlier approval supersede an unobserved
    /// refusal. Scoped admission, trust and independence determine review eligibility.
    /// Operator correction history and affected dispatches follow status.
    /// With a registry file, bindings and author facts appear as
    /// `review_context`; see `arc guide debt-clearance`.
    /// Under assessed policy with a target ladder, arc decides capability
    /// from rank, author floors and families. The
    /// complete rule and coordinate cutoff are in `arc guide debt-clearance`.
    Review {
        /// Change to act on. Omitted, it is inferred from the current branch,
        /// then from the worktree the command runs in
        change: Option<String>,
        /// The conclusion recorded
        #[arg(long, value_enum)]
        verdict: Option<Verdict>,
        /// Record that this session began reviewing the change, on
        /// `--patchset` or the latest, before or after integration. A cost
        /// view counts the reviewer's session toward the change from this
        /// start to its last event on the change
        #[arg(long, conflicts_with_all = ["verdict", "json", "snapshot", "findings_json", "provisional"])]
        start: bool,
        /// Emit the read view as a versioned JSON object
        #[arg(long, conflicts_with = "verdict")]
        json: bool,
        #[command(flatten)]
        body: BodyOpts,
        /// Snapshot the clean change worktree before recording the verdict;
        /// attribution follows `arc snapshot`, including completed bound runs.
        /// Explicit flags take precedence. The findings
        /// batch and the verdict are validated first, so a refused review
        /// records no patchset. The change stays locked from the snapshot
        /// until the verdict on that patchset is recorded, so a command
        /// acting on the change in between reports the lock busy.
        /// A head whose rewrite invalidated approval gets a fresh patchset;
        /// the verdict binds to that patchset, leaving older approvals stale
        #[arg(long)]
        snapshot: bool,
        #[command(flatten)]
        attribution: AttributionOpts,
        /// Patchset under review, by id or by the revision it recorded.
        /// Defaults to the latest — which is what the verdict then claims,
        /// whatever the reviewer actually read
        #[arg(long)]
        patchset: Option<String>,
        /// Root cause of requested rework; repeat for a mixed round. Required
        /// with `--verdict changes-requested` and refused with any other
        /// verdict
        #[arg(long, value_enum)]
        cause: Vec<ReviewCause>,
        /// Exact observed content used by this judgment and inline findings
        /// (repeatable OBS:GENERATION). Later forge edits expose drift and
        /// never invalidate this local verdict
        #[arg(long)]
        forge_source: Vec<String>,
        /// Findings batch: a path to a JSON array, or '-' for stdin. Each
        /// element is an object with a required `severity` (critical, major,
        /// minor, or note) and `summary` (string), and optional `blocking`
        /// (bool, default false), `body` (string), and `anchor`. An anchor is
        /// an object with a required `path` and optional `side` (base or head,
        /// default head), `line_start`, `line_end`, and `context`. An unknown
        /// field of a finding or anchor that looks like a misspelling of one
        /// it omits (`blocker` for `blocking`, `title` for `summary`, `path`
        /// for `anchor`, `line` for `line_start`, `lines` for `line_start` and
        /// `line_end`, or one edit away) refuses the batch; any other is
        /// ignored with a warning, except a finding's `id`, ignored silently
        /// because IDs are assigned by arc. An approval cannot carry a
        /// blocking finding. Optional tags is an array containing data-safety.
        /// Optional forge_sources is an array of exact
        /// OBS:GENERATION references; review-level sources are inherited
        #[arg(long)]
        findings_json: Option<String>,
        /// What this verdict does to the verdicts already standing on the
        /// change. `supersedes` replaces the standing eligible tips it
        /// observed (recording an empty observation list on a first judgment);
        /// `corroborates` supports them without becoming a second authority
        /// (such as discharging a provisional approval) and is refused when no
        /// eligible verdict stands yet
        #[arg(long, value_enum, default_value = "supersedes")]
        relation: VerdictRelationKind,
        /// Say this verdict is owed corroboration, and why. It gates like any
        /// other verdict — independence and staleness are unchanged — but the
        /// change carries a recorded obligation until somebody else supplies
        /// a second judgment, and `arc query --provisional` finds it until
        /// they do. Obligation selection follows approval's local-first
        /// verdict history; a trusted foreign claim cannot create one beside
        /// an authoritative local judgment. Use it when the reviewer's
        /// judgment has not been validated: an unproven model, a rushed pass,
        /// a reviewer outside their competence. arc never infers this; naming
        /// which reviewers are proven would be a routing opinion it does not
        /// hold
        #[arg(long, value_name = "REASON")]
        provisional: Option<String>,
        /// Record every verdict item of an `arc-review-receipt/1` file from
        /// `arc receipt template --verdict`, each on its own change, for the
        /// reviewer the receipt names (`arc receipt --help` has the shape).
        /// Each item is recorded as `--verdict` records one: the receipt's
        /// reviewer is the represented subject and the invoker the writer,
        /// under the same locks, independence and clearance rules. A receipt holding audit items, or both kinds, is
        /// refused. `--json` emits `arc-receipt-result/1`. Exits 1 when any
        /// item was refused; the others still record
        #[arg(long, value_name = "FILE", conflicts_with_all = [
            "change", "verdict", "start", "snapshot", "patchset", "cause", "forge_source",
            "findings_json", "provisional", "body", "body_file",
        ])]
        receipt: Option<PathBuf>,
    },
    /// Review receipts: what a delegated reader read and concluded, in one
    /// file arc records.
    ///
    /// `arc-review-receipt/1` is a JSON object: `schema`, `issued_at` and
    /// `vocabulary` (kept from the template; `vocabulary` names the closed-set
    /// values accepted for `verdict`, `causes[]`, `findings[].severity`,
    /// `findings[].tags[]`, and `dispositions[].disposition`, while older
    /// templates carrying only `findings[].severity` remain accepted, and any
    /// changed vocabulary is refused),
    /// `reviewer` (`harness`, its full native `session`, and `model` as
    /// `model#effort`), and `items`. Each item carries `key`,
    /// `kind` (`verdict` or `audit`) and `subject`, copied unchanged from
    /// the template, and what the reader fills in: `verdict` (approved,
    /// changes-requested, comment-only), `causes` (`brief`, `executor`,
    /// `integration-staleness`, with changes-requested on a verdict item;
    /// valid causes are refused elsewhere, while unrecognized free-text strings
    /// are dropped with item warnings and `dropped_causes` in
    /// `arc-receipt-result/1` while keeping the raw receipt unmodified in
    /// custody), optional RFC 3339 `judged_at`,
    /// `body`, `findings` (each with
    /// `severity` (`critical`, `major`, `minor` or `note`), `blocking` and
    /// `summary` required, `body` and `tags` (an array containing `data-safety`) optional, and on
    /// a verdict item an optional `path` and `line` anchoring it to the
    /// head), `dispositions` (each naming a `finding` by finding id or
    /// finding event id, a `disposition` of `fixed`, `still-open` or
    /// `not-a-defect`, and optional `evidence`). An audit item also carries `extent`, what its reader
    /// covered: null when not established, `{"whole": true}`, or `{"paths":
    /// [<glob>...]}` with optional `"exclude": [<glob>...]`, either with an
    /// optional `"domain"` of `diff` (the default) or `tree`. Its globs
    /// resolve against the subject `arc audit --extent-paths` resolves them
    /// against (`arc guide debt-obligations`), and only the resolved entries
    /// are recorded. Unknown fields are refused with their JSON field path,
    /// item parse and validation errors name the failing path (such as
    /// `items[0].causes[0]`), and an `extent` on a verdict item is refused
    /// (`extent-not-accepted`).
    ///
    /// `fixed` records `resolved`, `still-open` records `still-open`, and
    /// `not-a-defect` records `disputed`, which releases no blocking
    /// finding. A verdict item disposes the change's review findings, an
    /// audit item its audit findings; dispositions are part of the read's
    /// own event.
    ///
    /// Recording, by `arc review --receipt` or `arc audit --receipt`, keeps
    /// the receipt's bytes in the ledger's custody under their sha256, which
    /// each read records with their length so an export's custody sidecar
    /// carries them, and refuses the whole receipt, writing nothing, for an
    /// unreadable file, a
    /// wrong schema, a missing `issued_at`, mixed kinds, or a reviewer whose
    /// session is not a full native id (Antigravity conversation ids are UUIDv4,
    /// claude, codex and pi ids are UUIDs,
    /// opencode ids start `ses_`; a prefix, a delegate handle or another
    /// harness is refused) or whose model names no effort. Each item is then
    /// recorded or refused on its own, under the change's locks: an item
    /// whose key an identical item already published for the same represented
    /// reviewer and model prints that event and writes nothing. Both the
    /// declared model and the binding model must match: the session store's
    /// observed model where present, otherwise the declared model. Different
    /// content, reviewer identity or either model is refused (`key-conflict`),
    /// naming both digests and the recorded and submitted reviewers, declared
    /// models and binding models; a subject that no longer
    /// matches (`subject-mismatch`: store, change, patchset, head, base,
    /// brief digest, or for an audit the closure, integrated revision,
    /// source patchset and outstanding debts), a head two patchsets record
    /// (`ambiguous-head`), a key that does not derive from the subject and
    /// `issued_at` (`invalid`), a verdict, finding or disposition recorded
    /// after the template (`stale-frontier`, naming them), and a
    /// contradiction (`contradiction`: approved with a blocking finding,
    /// changes-requested without causes, a disposition of a finding not on
    /// the subject or of one finding twice) and an extent whose glob matches
    /// nothing (`extent-unresolved`) are refused, never normalised.
    /// A recorded read that clears nothing is not refused; its bar is
    /// reported. Where the reviewer's session store holds the session, the
    /// model it observed is compared with the receipt's: a difference is
    /// recorded on each read and both coordinates are judged.
    ///
    /// A receipt's basis uses an existing reviewer session reply naming the
    /// exact item key and verdict, else bounded `judged_at`, else recording
    /// time. Echo `<key>: <verdict>` on its own line or return the JSON item
    /// or receipt. `judged_at` outside `issued_at`..ingestion (inclusive) or
    /// malformed refuses the item (`judged-at`). Basis fields survive transport;
    /// the receiver judges its own ladder at that time. See `arc guide debt-clearance`.
    /// Receipt reads use the same target ladder, coordinate admission,
    /// binding, authority and coverage checks as direct reads; see
    /// `arc guide debt-clearance`.
    Receipt {
        #[command(subcommand)]
        cmd: Option<ReceiptCmd>,
    },
    /// Record a review decision made outside the local ledger
    External {
        #[command(subcommand)]
        cmd: Option<ExternalCmd>,
    },
    /// Require publication gates at a local target branch's current head.
    ///
    /// Use this guard from push and release tooling before publishing that revision.
    /// Scratch checkout preparation and build leases follow .arc/worktrees.toml; stable
    /// storage never substitutes for complete publication evidence. Fresh and cached
    /// receipts must meet current budgets on the strict publication surface
    /// (advisory mode resolves to legacy; hard stays hard); --skip-green never retries a budget refusal.
    Publication {
        /// Local branch to check; budget authority comes from accepted integration
        /// history or its associated change (--change selects that change)
        #[arg(long)]
        target: String,
        /// Require the full commit ID queued by the caller's push or release
        #[arg(long)]
        revision: Option<String>,
        /// Gate profile required for publication
        #[arg(long, default_value = "local")]
        profile: String,
        /// Reuse a complete publication pass at the same tree and environment;
        /// a gate declaring `binds = "commit"` also needs the same target
        /// revision
        #[arg(long)]
        skip_green: bool,
    },
    /// Run a declared gate (or ad hoc command) and record the evidence.
    ///
    /// Gate evidence only counts at the change's own head, so the command runs in the
    /// change's recorded worktree whichever checkout it was typed in; `--attest` records
    /// evidence arc did not run, and `--after-integration` keeps an integrated change's
    /// later check as a receipt that is never gate evidence. Acceptance executes local head gates even when imported
    /// evidence passed, and selects probes from the delivered patchset's bound brief.
    /// Baselines run in scratch checkouts. Declared timeouts also bound output-pipe cleanup
    /// after the shell exits. Arc kills the process group and does not wait for escaped
    /// descendants; unfinished readers supply no output tail, diagnostic artifact or
    /// environment identity. A gate's process group is killed when it ends, so nothing
    /// left in it outlives the run. SIGINT, SIGTERM or SIGHUP during a gate kills its group,
    /// records nothing from the run and ends arc with that signal. Executed gates capture combined stdout and stderr as private
    /// local artifacts: the first 16 MiB per run, retaining 16 completed captures. Events
    /// and status carry the producing store, relative path, retained and observed SHA-256
    /// digests and sizes, and truncation or capture errors. Exports carry metadata only;
    /// expired files are unavailable diagnostics. Attested evidence carries no output
    /// capture. Configured path-stable build storage is leased through preparation,
    /// environment probes and gates. Probes never prepare or compile; unavailable storage
    /// supplies no environment identity. Storage reuse never supplies a passing gate
    /// result. A result whose evidence a busy ledger lock kept from being recorded prints
    /// as `not recorded:` and is not evidence; see `arc guide rules-claims`. A command
    /// exiting 75 within its timeout records `not-admitted`; see `arc guide change-gates`.
    /// Executed receipts separate `wait_ms`, `prepare_ms`, and command `run_ms`;
    /// `duration_ms` spans execution, including slot acquisition and in-run preparation.
    /// `prepare_ms` also includes preparation before environment probes; a batch
    /// charges shared preparation to its first executed command. `cpu_user_ms`
    /// and `cpu_system_ms` exclude the holder and are absent unless every
    /// descendant was accounted for.
    /// `load_average` and `core_count` describe the host at command start.
    /// These fields appear in `show --json` and `status`; attestations carry none.
    /// Budgets judge command run_ms under arc guide gates (`budget_mode`:
    /// `advisory` accepts completed measured integration passes with a warning,
    /// `legacy` requires busy-host proof or active `arc gates suspend`, `hard`
    /// refuses even on busy hosts). A refusal exits 1 and needs --rerun.
    /// Untimed evidence is unmeasured.
    /// Validated `Witness:` and `Change-size:` trailers over `merge-base..head`
    /// (`arc guide contributions`) bind reuse identity and pass via `ARC_WITNESSES`
    /// and `ARC_CHANGE_SIZE`; target-branch `invariants` files pass via `ARC_INVARIANTS`.
    /// Declared timeout_seconds and effective execution_limit_ms are recorded apart.
    /// On bare external work trees or repositories setting `status.showUntrackedFiles=no`,
    /// worktree snapshots copy the real index privately and stage only tracked updates
    /// (`git add -u`) without traversing or storing untracked files; executed runs are
    /// labeled `(executed)` apart from `--attest` (`(attested)`).
    /// See `arc guide change-gates` for accounting boundaries.
    Verify {
        /// Change to act on. Omitted, it is inferred from the current branch,
        /// then from the worktree the command runs in
        change: Option<String>,
        /// Run every gate required for the selected event and change profile
        #[arg(long)]
        all: bool,
        /// Run all declared gates concurrently, each in its own isolated
        /// detached worktree at HEAD, and append evidence in name order.
        ///
        /// Requires a clean change worktree at HEAD and refuses --waive-dirty.
        /// Each gate's isolated checkout observes cleanliness and post-run
        /// state independently, so clean passing runs produce green gating
        /// evidence. Temporary worktrees are removed on exit.
        #[arg(long)]
        parallel: bool,
        /// Run each declared gate even where a pass would be reused.
        ///
        /// By default a declared gate run by --all, --gate or --against is not
        /// run again where a pass already answers for the content: at the
        /// head's tree, or with --against at the merged tree, under the same
        /// declaration and environment. Evidence counts for its tree whichever
        /// commit it ran on, as it does for readiness, and only the newest
        /// evidence readiness counts there is a candidate; a gate declaring
        /// `binds = "commit"` takes only evidence for the head's own commit. The
        /// reuse is recorded as `verification-reused` naming that tree and
        /// requires that evidence to carry the same content key. A gate reruns
        /// when its newest evidence failed, was not admitted, was bypassed, or
        /// has neither tree nor tested_tree, and when its environment probe
        /// yields no identity. --falsified-by always runs.
        /// Integration may reuse a clean passing source across a delta when
        /// a complete project selector excludes the gate and echoes the
        /// complete input object in its response's request field. Its provenance
        /// is recorded; unavailable, mismatched or uncertain selection runs the gate.
        /// Publication checks the complete tier on changed trees.
        #[arg(long)]
        rerun: bool,
        /// Accepted and ignored: reuse is the default. See --rerun
        #[arg(long = "skip-green", conflicts_with = "rerun")]
        skip_green: bool,
        /// Select integration or publication gates for --all or --against
        #[arg(long, value_enum)]
        event: Option<GateEvent>,
        /// Gate name from .arc/gates.toml
        #[arg(long)]
        gate: Option<String>,
        /// Ad hoc command (recorded, but not a declared gate)
        #[arg(long)]
        command: Option<String>,
        /// Named acceptance probe declared by a brief
        #[arg(long)]
        probe: Option<String>,
        /// Brief version containing --probe (defaults to latest)
        #[arg(long)]
        brief_version: Option<usize>,
        /// Acceptance-probe evidence phase (defaults to final).
        /// Baseline commands run at the brief's base, in a detached scratch
        /// checkout under the configured worktrees directory when HEAD differs.
        /// If the probe declares `overlay_paths` (or `.arc/gates.toml`
        /// `[probes].test_paths` matches changed paths between base and HEAD),
        /// arc overlays those HEAD blobs onto the scratch checkout before
        /// running and records `overlaid_paths`. Baseline output is checked
        /// for zero-test outcomes (`zero-tests`) and overlay compile/import
        /// errors against base (`base-compile-error`), recording inconclusive
        /// runs fail-closed so they never discharge discrimination.
        /// Relative directories resolve against the invoking checkout's root;
        /// creation, cleanup and printed commands use the same absolute path.
        /// The scratch checkout is removed after the run. Failed creation
        /// cleans only this attempt's allocation and administrative entries
        /// whose gitdir names its path, preserving unrelated registrations.
        /// Cleanup confirms the path is absent from Git's worktree inventory
        /// before offering manual recreation commands.
        /// Failed cleanup reports the retained path and its removal command.
        /// Attested baseline evidence requires --tested-revision equal to the base.
        #[arg(long, value_enum)]
        probe_phase: Option<ProbePhase>,
        /// Record externally observed evidence without running the command
        /// (e.g. a sandboxed executor or another host ran the gate)
        #[arg(long)]
        attest: bool,
        /// Record the attestation as a check observed after the change
        /// integrated, retained beside its gate evidence and never among it.
        ///
        /// Requires --attest and an integrated change, and names one --gate or
        /// --command. The tested revision's tree must equal the integrated
        /// commit's tree; a receipt for other content is refused, so it never
        /// reads as verification of what shipped. The receipt records the
        /// producer, the execution host and runner, the command, the gate's
        /// declared timeout, the result, the tested revision and tree, and
        /// when it was recorded. It names the integrated commit as the
        /// integration recorded it, which views follow through rewrite maps,
        /// so withdrawing a map strands none. It changes no authorization
        /// basis, discharges no review debt, and satisfies no gate. An open
        /// change takes the ordinary attestation instead
        #[arg(long = "after-integration", requires = "attest")]
        after_integration: bool,
        /// The attested result; required with --attest, rejected without it
        #[arg(long, value_enum)]
        result: Option<VerifyResult>,
        /// Revision actually tested; required with --attest
        #[arg(long)]
        tested_revision: Option<String>,
        /// Host or environment that executed the attested command; required
        /// with --attest. Local runs record the hostname, or `unknown` when
        /// it cannot be read
        #[arg(long)]
        execution_host: Option<String>,
        /// Stable identity of the external runner or job; required with --attest
        #[arg(long)]
        runner: Option<String>,
        /// Environment identity the attested evidence applies to, as the
        /// gate's declared environment probe yields it.
        ///
        /// Required with --attest for a gate whose declaration has an
        /// environment probe, and rejected for a declaration that has none:
        /// an identity is only meaningful against the probe that produces it.
        /// Omit it for a run arc observes itself; arc reads the environment
        /// from the declared probe
        #[arg(long, value_name = "IDENTITY")]
        environment: Option<String>,
        /// Optional note recorded alongside the evidence
        #[arg(long)]
        note: Option<String>,
        /// Let evidence from a dirty worktree count, saying why.
        ///
        /// Dirt is fatal by default: a passing run whose tree no checkout
        /// reproduces is recorded and declines to satisfy the gate. The waiver
        /// binds the way the evidence binds — to this head alone — so the next
        /// commit ends it rather than leaving a standing exemption. It is
        /// visible to a reviewer, who is free to disagree with it.
        /// A baseline probe requiring a clean scratch checkout refuses this
        /// flag before recording; a baseline at HEAD can waive that HEAD.
        #[arg(long = "waive-dirty", value_name = "REASON")]
        waive_dirty: Option<String>,
        /// Earlier failing evidence for this same check that this run answers.
        ///
        /// A gate that has only ever passed and a gate watched to fail and
        /// then fixed leave the same record. Naming the failure separates
        /// them. The event must be a failing verification of the same gate or
        /// command on this change; the reference stores the failure event's
        /// original revision even when an admitted rewrite projects it elsewhere.
        /// Replay accepts a rewritten reference only along an active admitted
        /// rewrite chain from that original revision. A withdrawn map supplies
        /// no proof: a reference only it carried is set aside and reported by
        /// `show`; restore the actual map with `arc history rewrite` to recover
        /// it. The candidate event is replayed before append;
        /// unreadable evidence is refused before recording or pinning its tree.
        /// Requires --predicted, and is advisory: it changes no gate result,
        /// readiness decision, or exit code.
        ///
        /// Only this declaration makes a gate `discriminating`. Separately, a
        /// pass that follows a failure of the same gate (or command, when
        /// unnamed) on this change records the newest such failure as
        /// `falsification_inferred`, whether or not this flag is given; that
        /// inference decides nothing. Acceptance-probe evidence neither
        /// records one nor serves as the failure one names.
        #[arg(long = "falsified-by", value_name = "EVENT_ID")]
        falsified_by: Option<String>,
        /// Why the check was expected to fail, stated before it ran.
        ///
        /// A reason read off the failure afterwards restates the output; one
        /// stated beforehand is a claim that could have been wrong, which is
        /// what makes the pass that followed mean something. Requires
        /// --falsified-by.
        #[arg(long, value_name = "REASON")]
        predicted: Option<String>,
        /// Run every required gate against the merge with this branch, not
        /// against the change's own head.
        ///
        /// A change that is behind its target merges to content neither branch
        /// committed, and evidence at the head says nothing about it. This
        /// synthesizes that merge, checks it out on its own, runs the declared
        /// gates there, and records the result against the merged tree. The
        /// scratch checkout is removed after gates and preparation errors;
        /// source-mutating preparation keeps it for inspection. It is not
        /// created when no gate is left to run. The evidence is spent
        /// as soon as the target moves again, because that is a different
        /// merge. A gate already green at that merged tree records reuse
        /// rather than running a second time, unless --rerun is given.
        ///
        /// Gate declarations come from this destination's local branch ref,
        /// including when it differs from the change's recorded target. A
        /// same-named tag cannot select the destination.
        /// A textual conflict, including a modify/delete conflict, refuses
        /// before any gate runs or evidence is recorded; rebase first.
        #[arg(long, value_name = "BRANCH")]
        against: Option<String>,
        /// Preview selected gates and reuse/execute dispositions without running
        /// gates, preparation work, or writing receipts. Supports --all, --gate,
        /// and --against (with optional --event, --rerun, and --parallel).
        #[arg(long)]
        dry_run: bool,
        /// With --dry-run, emit `arc-verify-preview/1` JSON
        #[arg(long, requires = "dry_run")]
        json: bool,
        /// Refuse retired gate bypass. Make the gate fit its budget (`arc gates over`),
        /// or integrate with recorded debt.
        #[arg(long, value_name = "REASON")]
        bypass: Option<String>,
    },
    /// Finish implementation: snapshot, verify all gates, then print check state.
    ///
    /// A profile with no declared gate records no evidence and prints that no gate is
    /// declared instead of a pass.
    ///
    /// The caller's live claim moves to `verifying` before the snapshot, and
    /// only after every snapshot input is accepted: the attribution,
    /// --thread, and each --journal-ref. An input it refuses leaves the
    /// claim's stage and its clock as they were.
    Done {
        /// Change to act on. Omitted, it is inferred from the current branch,
        /// then from the worktree the command runs in
        change: Option<String>,
        #[command(flatten)]
        attribution: AttributionOpts,
        #[command(flatten)]
        links: LinkOpts,
    },
    /// Replay a change's branch onto its target or an explicit open parent, then snapshot the new head.
    ///
    /// Without `--parent`, `--continue`, or `--abort`, replays onto the change's target
    /// branch. With `--parent <CHANGE>`, replays only the child's own linear commit range
    /// (`previous_base..head`) onto the named open parent change's exact head while keeping
    /// the child's final integration target unchanged: the prior patchset base (or opening
    /// base) bounds the range to replay, the checked parent head becomes the new patchset
    /// `--base`, and final integration checks (`arc check`, `arc integrate`) continue to
    /// validate ancestry, approval, and gates against the child's integration target.
    ///
    /// Parent selection is explicit and never inferred from branch names. Before any branch
    /// mutation, arc pins the child head, previous base, parent change, and parent head,
    /// then re-verifies under canonical transition locks that the parent is still open on
    /// the same integration target, has not moved, is not self/cyclic, and that branch
    /// identity, worktree cleanliness, active claims, and actor/commit authority hold.
    /// Completing a stacked rebase records the new patchset with `--base <parent-rev>` and
    /// an exact old-to-new `history-rewritten` map without auto-granting approval; clean
    /// mechanical replay preserves inherited author coordinates and retention holds cited
    /// commits before mutation.
    ///
    /// A conflicting stacked rebase leaves Git's rebase in progress with persisted state
    /// naming the pinned parent revision and prior base; finish with `arc rebase --continue`
    /// (which re-verifies locks and the pinned parent revision before recording the map and
    /// patchset) or restore the pre-rebase branch with `arc rebase --abort` (recording no
    /// ledger events).
    ///
    /// Where Git can, arc replays with `git replay`: it runs no hooks, leaves the worktree
    /// alone, and writes the new tip to a ref arc reads. The replay runs in a temporary
    /// repository with no project configuration, sharing only the object store, so a merge
    /// driver or filter the project configures cannot run. The commits it creates carry no
    /// signature, whatever the repository configures for commits it makes; `arc rewrite
    /// sign` signs a replayed range. Such a replay carries a matching patchset's author
    /// coordinates, or completed bound-run attribution established at the original head
    /// before replay under `arc guide debt-review`, model included; the replaying session is
    /// not its implementer, and the patchset names exactly the tip that replay wrote.
    /// A `post-rewrite` hook, a reflog entry, a merge driver, or an inherited `GIT_REFLOG_ACTION` cannot make ordinary work
    /// look replayed. A Git that cannot replay, a refusal, or a conflict falls back to `git
    /// rebase`; an eligible approval carries only through an identical target replay
    /// (`arc guide repair`). A stopped rebase leaves its partial resolution in progress. Before either replays, each commit of the replayed
    /// range that the ledger cites and none of the change's keep pins reaches is held under
    /// `refs/arc/retained/<change>/<subject>/<commit>`, and each ref created is printed as
    /// `retained: <ref> <commit>` (`arc guide rewrites-evidence`); a ref that cannot be
    /// created refuses the rebase before anything is replayed. `--contributors` and `--solo` decide the replayed
    /// patchset's contributor set; a declared member the replay carries over keeps its
    /// recorded coordinate, and one it does not carry is credited as declared. The snapshot
    /// links the artifact the change was opened from (`via: begin`) and the plan its brief
    /// names (`via: brief`), one link per file; a file named by both is linked once as
    /// `begin`. An unavailable artifact is omitted with a warning on stderr. Over another
    /// actor's live claim, a rebase without --contributors or --solo refuses before the
    /// branch moves. The change stays locked from that check until the replayed head is
    /// recorded, so a command acting on the change during the replay reports the lock busy.
    /// The recorded patchset carries when the rebase started (`rebase_started_at`), which
    /// `arc stats --round-trip` reports as the landing's rebase phase. The gates the
    /// replayed head owes are named after it is recorded; a failure to evaluate them is a
    /// warning, and the rebase still succeeds
    Rebase {
        /// Change to act on. Omitted, it is inferred from the current branch,
        /// then from the worktree the command runs in
        change: Option<String>,
        /// Replay the child's own commit range onto this open parent change's
        /// exact head while keeping the child's integration target unchanged
        #[arg(long, value_name = "CHANGE", conflicts_with_all = ["continue_rebase", "abort"])]
        parent: Option<String>,
        /// Continue an interrupted guarded stacked rebase after resolving conflicts
        #[arg(long = "continue", conflicts_with_all = ["parent", "abort"])]
        continue_rebase: bool,
        /// Abort an interrupted guarded stacked rebase and restore pre-rebase state
        #[arg(long, conflicts_with_all = ["parent", "continue_rebase", "verify"])]
        abort: bool,
        /// Run every required gate at the replayed head
        #[arg(long)]
        verify: bool,
        #[command(flatten)]
        attribution: AttributionOpts,
    },
    /// Print shell exports for a detected harness session, for `eval`:
    /// `eval "$(arc env)"`.
    ///
    /// Detection reads the session variable a harness exports for itself —
    /// `ANTIGRAVITY_CONVERSATION_ID`,
    /// `CLAUDE_SESSION_ID` or `CLAUDE_CODE_SESSION_ID`, `CODEX_THREAD_ID`,
    /// `OPENCODE_SESSION`, or `PI_SESSION_ID` — and then that harness's own
    /// session store for the model, and the effort where the store records
    /// one. A harness exports its session id into the processes it starts, so
    /// when several harnesses' variables are present it is the nearest
    /// ancestor that exported one that owns this process: a pi run inside a
    /// Claude Code tool shell reports pi, not the shell's claude. Where the
    /// ancestry names no single owner the ambiguity is reported and no
    /// harness, session, or model is set, rather than choosing by variable
    /// order; an ancestry that cannot be read, or that shows no exporter,
    /// says why beside the ambiguity. The store root is the harness's own override —
    /// `CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `PI_CODING_AGENT_SESSION_DIR`, or
    /// `PI_CODING_AGENT_DIR` — before its default under `$HOME`. Antigravity
    /// uses T3’s `T3CODE_HOME` (default `~/.t3`). The store's
    /// answer for the exact canonical session id is reported with the exports:
    /// an id the store does not hold is uncorroborated; an ambiguous or
    /// unreadable lookup, one that resolves to a recording under another id,
    /// a recording file named for one session that records another, and an
    /// unread subagent lineage are unresolved, and the report names the
    /// reason, both ids included. A failed lookup is never reported as
    /// absence, nor as the absence of subagents. An unreadable Claude subagent
    /// directory or child ending leaves the model unresolved and reports the
    /// read failure.
    ///
    /// Recordings and child metadata must be regular files; FIFOs are refused
    /// without waiting for writers. A plugin child's ending must name the
    /// parent's native session; a foreign or absent identity leaves lineage
    /// unresolved and reports the identity failure.
    ///
    /// Every event naming a harness and session carries the
    /// store's verdict, with its reason unless corroborated, whether the
    /// session was detected or declared. Every established harness, session,
    /// and session link is exported; absent fields are explicitly unset.
    /// The resolved model is a comment and
    /// ARC_MODEL is always unset, so each write resolves its own model. Pi re-sets
    /// `PI_SESSION_FILE`, `PI_MODEL`, and `PI_REASONING_LEVEL` for every tool
    /// call, so those answer in preference to the recording while
    /// `PI_SESSION_ID` is the acting session, and a Claude subagent shares
    /// its parent's session id. An unfinished child recording leaves the
    /// invoking shell's owner ambiguous even if the parent's recording is newer
    /// or `ARC_ROLE=lead` is set, so no model is named, and no other model
    /// stands in for it; the reason names each blocking child by the agent id
    /// and role its store records (three at most and then a count), names which
    /// stop evidence is missing (no completion timestamp, truncated parent
    /// notification history, or unreadable child metadata), and gives
    /// the explicit declaration route (`--model` or `ARC_MODEL` and `--actor`,
    /// recorded strictly as declared rather than observed). Claude Code exposes
    /// no evidence that distinguishes a subagent's tool shell from its parent's.
    /// Parent attribution is permitted only when every resolved child carries
    /// an authoritative stop event bound to the exact parent and child (a
    /// parent result, a matching task notification including killed tasks, or
    /// finished metadata with a usable timestamped ending). Writes emit this
    /// diagnostic once on stderr when model attribution is withheld. For a
    /// corroborated Claude recording without a
    /// model selection, `arc env` and write-time model resolution re-read every
    /// 50 ms for up to 1 second to allow the model-bearing record to reach disk.
    /// Other store answers return immediately. A missing recording and a
    /// recording still without a model after the wait each receive an explicit
    /// diagnostic. A recorded model that is a placeholder (unknown,
    /// <synthetic>, ...) or a session id names no model: the diagnostic names
    /// the value and no write records it, and a live Pi value of that kind
    /// leaves the recording to answer. A live Pi variable that is set but not
    /// valid Unicode is unreadable, not absent: no model is named, since the
    /// recording may predate the turn in flight, and the diagnostic names the
    /// variable. Lookup reasons carry tapes' structured failure causes directly
    /// under their one-line, 240-character bound (omitting tapes' debug-quoted
    /// native-query failure prefix when present), and unresolved lookups with
    /// store coverage report it separately as `# lookup coverage:`.
    /// Launch configuration does not establish an observed acting model. Not every
    /// harness exports a session variable, and a harness that
    /// does may not in every mode. OpenCode v2 exports none and is recognized
    /// by `OPENCODE_TERMINAL` or its process ancestry, printing the harness
    /// export, unsetting the session and model, and leaving the session as a
    /// comment to set by hand.
    ///
    /// With nothing to detect at all, or several harnesses and no owner the
    /// ancestry can name, it prints the export template as a comment, unsets
    /// every identity field, and
    /// exits non-zero, which is a report that identity must be
    /// set by hand rather than a failure. Every value it emits can be set
    /// directly: explicit identity always wins over a detected one.
    ///
    /// The model comment includes the newest selection's timestamp and native
    /// id, and whether it is inside or before the recording's newest operator
    /// turn. An earlier observation may predate an effort change. ARC_MODEL
    /// stays unset so each write resolves its own model; declare one by hand
    /// with ARC_MODEL or --model only when it is known, since a write refuses
    /// a placeholder or a session id. When a write's lookup cannot identify a
    /// model, the event records a bounded typed `model_unavailable` cause and
    /// stderr explains it once for store-backed or live lookups. Missing boundaries and incomplete head
    /// coverage are reported.
    /// A Codex selection outside the transcript tail is sought through at most
    /// sixteen 1 MiB metadata pages per invocation. A private checkpoint under
    /// the AI home's arc/cache/model-lookups resumes an unchanged recording;
    /// rerun env after a bounded lookup to continue. Changed recordings restart
    /// the search, and skipped records or source changes remain unresolved.
    /// Records no events; ledger reads do not require a parseable append policy.
    /// Leaves ARC_ACTOR untouched. Even a corroborated session needs a
    /// declared auditor or an explicit choice to record an undischarged
    /// read. See `arc audit --help`.
    /// Prints the build commit and tracked-tree clean/dirty state as a comment;
    /// builds outside Git and reusable invariant builds report unknown.
    Env,
    /// Print a shell completion script to stdout
    ///
    /// Records no events; ledger reads do not require a parseable append policy.
    Completions {
        /// Target shell
        #[arg(value_enum)]
        shell: clap_complete::Shell,
    },
    /// Render the man page (arc.1) into a directory
    ///
    /// Records no events; ledger reads do not require a parseable append policy.
    Mangen {
        /// Output directory (created if absent)
        out_dir: std::path::PathBuf,
    },
    /// Resume one change with its brief, live state, and journal context
    ///
    /// See status.operator_corrections for assignment history and arc guide
    /// orient for bounded startup references.
    /// Records no events; ledger reads do not require a parseable append policy. Recorded
    /// producer models that are missing, placeholders or session ids print as model not
    /// recorded. JSON production identities and review coverage retain raw values with
    /// model_recorded: false; valid models omit the flag.
    Resume {
        /// Read bounded startup context without a handoff. With no selector,
        /// require agreement between branch and checkout. A chooser or an
        /// incomplete result is a successful read. See arc guide orient.
        #[arg(long, conflicts_with_all = ["get", "fields"])]
        startup: bool,
        #[command(flatten)]
        comparison: context::startup::Comparison,
        /// Inspect an exact CHANGE or --change without checking peers. Always
        /// incomplete. Supply fresh --actor, --harness and --session together
        /// to compare the claim. See arc guide orient for routing limits.
        #[arg(long, requires = "startup")]
        subject_only: bool,
        /// Inspect one bare local journal filename, including archived evidence.
        /// This read selects no change and transfers no authority.
        #[arg(long, value_name = "FILE", requires = "startup", conflicts_with_all = ["change", "change_flag", "subject_only", "item"])]
        journal: Option<String>,
        /// Inspect one local progress item by series name or filename and item ID.
        #[arg(long, value_name = "SERIES:ITEM", requires = "startup", conflicts_with_all = ["change", "change_flag", "subject_only"])]
        item: Option<String>,
        /// Change to inspect. Ordinary resume infers from the current branch,
        /// then from the recorded worktree. See --startup for stricter selection
        change: Option<String>,
        /// Emit the machine-readable JSON view instead of text
        #[arg(long)]
        json: bool,
    },
    /// Recover work abandoned by another session
    ///
    /// Rescues an abandoned change, journal artifact, or interrupted planning
    /// session. Pass `--session <ID>` (with optional `--harness <HARNESS>`) to
    /// rescue a session directly without an open change; when invoked with no
    /// positional change and no change can be inferred from cwd/branch, falls
    /// back to rescuing the most recent interrupted/active planning session
    /// when open workbenches, open journal artifacts, or recent sessions exist.
    ///
    /// When a local T3 host projection holds delegates for the rescued thread,
    /// prints a non-authoritative `T3 Delegates` section (`t3_delegates` in
    /// `--json`, `basis: "t3-projection"`, `authoritative: false`) with
    /// recorded status counts and a `tapes exchange --delegates` drill-down
    /// command. Absent or unreadable T3 stores are omitted silently.
    Rescue {
        /// A bare `.md` filename held only by another known journal is refused,
        /// naming its owning journal and project.
        /// Change to act on. Omitted, it is inferred from the current branch,
        /// then from the worktree the command runs in; if none can be inferred
        /// and planning context exists, falls back to session-level rescue
        change: Option<String>,
        /// Rescue an interrupted session directly without an open change
        /// (session-level rescue mode; refuses `--take`)
        #[arg(long, value_name = "ID", env = "ARC_SESSION")]
        session: Option<String>,
        /// Emit the machine-readable JSON view instead of text
        #[arg(long)]
        json: bool,
        /// Include an exact claimed or rescued session's sensitive transcript
        /// (supports `antigravity`, `claude`, `codex`, `opencode`, and `pi`),
        /// or a cause and reason (one bounded line) when its recording cannot be
        /// read; file reads take the newest 4 MiB. For Claude sessions with
        /// unfinished children lacking stop evidence or unreadable lineage,
        /// reports the diagnostic under `Subagents:` and
        /// `transcript.lineage_diagnostic`
        #[arg(long)]
        transcript: bool,
        /// Maximum operator turns to include from the operator projection
        #[arg(long, default_value_t = 5, requires = "transcript")]
        tail: usize,
        /// Take over another session's stale or expired claim (change or artifact only)
        #[arg(long)]
        take: bool,
        /// Populated by `parse_cli` when `--harness` was passed explicitly on the command line
        #[arg(skip)]
        target_harness: Option<String>,
    },
    /// Print one stable statusline summary for the current change
    ///
    /// Records no events; ledger reads do not require a parseable append policy.
    Prompt {
        /// Change to act on. Omitted, it is inferred from the current branch,
        /// then from the worktree the command runs in
        change: Option<String>,
    },
    /// Leased fixed-path checkouts kept across changes, declared by [slots]
    /// in .arc/worktrees.toml (see arc guide slots).
    ///
    /// begin --slot leases a slot; integrate and close release it. These
    /// commands show the pool, warm stale slots, and release or recover a
    /// lease whose holder is gone. Leases never expire: the operator decides.
    Slots {
        #[command(subcommand)]
        command: Option<SlotsCmd>,
    },
    /// Fork this repository: a worktree on a fork/<slug> branch, outside the change
    /// lifecycle.
    ///
    /// Unintegrated by intent; the operator decides what to merge, rebase, or discard
    Fork {
        #[command(subcommand)]
        command: Option<ForkCmd>,
    },
    /// Set or release an integration hold
    Hold {
        /// Change whose integration is held or released
        change: String,
        /// Hold event ID to release (unique prefix accepted; with --release unless --hold is given)
        #[arg(requires = "release")]
        hold_positional: Option<String>,
        /// Release an existing hold instead of setting one
        #[arg(long)]
        release: bool,
        /// Hold event ID to release (unique prefix accepted)
        #[arg(long, requires = "release", conflicts_with = "hold_positional")]
        hold: Option<String>,
        /// Why integration is being held or released
        #[arg(long, required_unless_present_any = ["reason_file", "release"])]
        reason: Option<String>,
        /// Read the hold or release reason from a file ('-' for stdin)
        #[arg(long, conflicts_with = "reason")]
        reason_file: Option<String>,
    },
    /// Release one hold by the event that set it (a unique prefix is enough)
    ReleaseHold {
        /// Change whose hold is released
        change: String,
        /// The hold event to release (a unique prefix is enough)
        hold: String,
        /// Why the hold is being released, recorded with the release
        #[arg(long)]
        reason: Option<String>,
    },
    /// Explicit --provisional prepares one unsigned no-ff merge into an unchecked staging ref
    /// under refs/heads/arc/provisional/<local-replica>/<recorded-target>. Canonical policy,
    /// review and gate requirements apply. Publication and closure remain owed to the
    /// recipient, defaulting to the known authority holder. Recipient flags route an
    /// obligation and grant no authority. Provisional prerequisites satisfy local preparation
    /// only; authority publication requires canonical closures. Replacing provisional ancestry
    /// requires a content replay, a new patchset and fresh review or explicit debt.
    /// An unapplied retained reservation on an abandoned change is released by
    /// recovery only when the saved refs prove no transition occurred; the intent
    /// remains evidence. ID cursors wait until publication or this abandonment.
    /// Guarded integration of one change, or of a dependency-ordered queue named
    /// by several changes or by --tag.
    ///
    /// Refuses a shipped patchset holding a reserved-domain author or committer
    /// address, which `arc check` reports as `reserved-identity`; see `arc guide
    /// change-integration` for the domains, the range read and re-authoring.
    /// Readiness must have read the target revision and merge tree the decision
    /// observes; a disagreement refuses with exit 1 and writes nothing (`arc guide
    /// change-integration`).
    /// Integration runs where the target is checked out. That checkout's tracked
    /// modifications refuse, staged or unstaged. Untracked or ignored paths
    /// integration does not write are left in place and named in the report; a
    /// path integration would write that is already there without being tracked
    /// is refused by name. A head the target already contains closes at the
    /// target revision that holds it, without a merge commit. When no checkout
    /// holds the target, integration takes over the change's own checkout if it
    /// still holds the change branch and leaves it on the target. Integration
    /// in a slot requires exclusive use before takeover or merge and retains
    /// it through the slot's release; a busy slot refuses before either
    /// checkout or target changes.
    /// A gate's declared environment probe runs against the content being
    /// integrated: in this checkout or the change's worktree when either holds
    /// it clean, otherwise in a checkout made for it and removed before the
    /// merge or the refusal. Probe-only checkouts skip build preparation.
    /// The integration event records when the command started on the change
    /// (`started_at`), which `arc stats --round-trip` times its integration
    /// phase from. The integrated revision and closure event are printed
    /// before retention cleanup. A retention cleanup failure, including a ref lock or a hook
    /// rejecting deletion, warns with the ref prefixes that may still hold
    /// pins and does not fail the recorded integration.
    /// Style and history constraints are validated under the target and change
    /// locks against each authorization policy reading, retaining the original
    /// flags and enforcing the destination's declared actor requirement.
    /// Contribution trailers never block integration. By default (`[trailers]
    /// auto = true`), integration stamps missing applicable projected role
    /// trailers (`Planned-by`, `Implemented-by`, `Reviewed-by`,
    /// `Orchestrated-by`; see `--no-trailers` and `arc guide contributions`);
    /// post-integration audits stay in the ledger. A role line carrying a
    /// placeholder or a session id remains advisory to fix with
    /// `arc rewrite trailers --from <rev> --edits <file>` before integration.
    /// Approval clearance and debt derivation use destination plus operator policy;
    /// the invoking checkout's unmerged clearance setting does not apply.
    /// Destination declarations are pinned to the transition's observed revision;
    /// their actor requirement and agreement with authorization are required.
    /// Configuration disagreement refuses before merging. A queue's
    /// summary includes style and history refusals and all unattempted members.
    /// Known history, style, divergence and lifecycle constraints refuse before
    /// queue replay or gate preparation, including invoking-store and destination
    /// declared-actor requirements. Each member opens the landing store afresh,
    /// so earlier landings govern its append policy. Review refusals name the
    /// required local or external reviewer's next decision. The integrating
    /// role is this command's actor; `--on-behalf-of` records a ceremony
    /// subject beside it and never becomes the displayed integrator.
    /// Destination names select local branch
    /// refs even when a tag has the same name.
    /// Ready-to-send reuse requires matching patchset, destination branch and
    /// revision, contribution history and authorization. Its event and state
    /// retain those coordinates.
    /// Fast-forwards bind the ref update to the observed revision and update
    /// the checkout with read-tree; checkout failure attempts a guarded ref
    /// rollback. Both shapes isolate merge-shaping Git defaults. Transition
    /// failure, including checkout takeover, reports ref, HEAD, index and checkout
    /// state and preserves local and competing work. Fast-forwards changing
    /// initialized submodules refuse before Git mutation regardless of Git
    /// submodule ignore settings; use --shape no-ff or
    /// integrate manually with submodule updates. Closure publication
    /// failure reports whether the event is published, absent or unreadable;
    /// inspect publication and durability before retrying. An active claim
    /// warns as foreign unless the caller supplies a complete matching actor,
    /// harness, and session; absent or empty coordinates cannot match its owner.
    /// A change in a slot (arc guide slots) keeps its checkout under any
    /// cleanup setting: after recording, arc detaches the clean slot at the
    /// landed commit, deletes the merged branch with git branch -d, records
    /// slot-released and frees the lease; a slot in use or holding work keeps
    /// its lease and the output names the release command. With [slots]
    /// warm_after_integrate = true, a successful integration then starts one
    /// detached `arc slots warm --limit 1` when no slot's use lock is held,
    /// writing its output to warm.log in the pool root; it never blocks or
    /// fails the integration, and the output says what it started or why not.
    /// On a bare repository, guarded integration accepts an explicit `GIT_DIR` +
    /// `GIT_WORK_TREE` checkout whose `HEAD` holds the target branch cleanly;
    /// without one, integration refuses and names that route alongside
    /// `arc close --assert-integrated`.
    #[command(
        group(clap::ArgGroup::new("integration_json_mode").args(["dry_run", "provisional", "preview"]).multiple(true)),
        after_help = "Queue mode (default) and atomic landing (--together) are selected strictly by flag, never by change count. Arc exits 2 on flags belonging to the other mode or bare worktree inference with --together; 11 when --shape ff-only encounters divergence or a --together replay conflicts; 17 when a paired replica lacks integration authority; 3/5/19/20 for --together blockers (approval/debt, empty or failed gates, lands-with, pending landing). See `arc guide change-integration` and `arc guide change-landing`."
    )]
    Integrate {
        /// Select atomic landing mode (even for a single change); never chosen by count.
        /// Uses --into as the target branch and refuses queue-only flags with exit 2.
        #[arg(long)]
        together: bool,
        /// Compute layer trees and replay obligations in disposable storage (with --together).
        #[arg(long)]
        preview: bool,
        /// Compare one exact check with --together --preview (GATE:TARGET:NAME).
        #[arg(long, value_name = "GATE:TARGET:NAME")]
        diagnose: Option<String>,
        /// Bound diagnosis sets (1 to 32) with --together --preview --diagnose.
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u8).range(1..=32))]
        max_comparisons: Option<u8>,
        /// Explicit local terminal per diagnosis set (with --together --preview --diagnose).
        #[arg(long, value_name = "SET=CHANGE:STORE:RUN:EVENT:PATH")]
        evidence: Vec<String>,
        /// Finish an interrupted atomic landing attempt (no change arguments).
        #[arg(long, value_name = "ATTEMPT")]
        recover: Option<String>,
        /// Abandon an atomic landing attempt whose target did not move (requires --reason).
        #[arg(long, value_name = "ATTEMPT")]
        abandon: Option<String>,
        /// Why an atomic landing attempt is abandoned (with --abandon).
        #[arg(long)]
        reason: Option<String>,
        /// Maximum atomic landing attempts including the first (with --together).
        #[arg(long = "max-attempts", value_name = "N")]
        max_attempts: Option<u32>,
        /// Prepare an unsigned merge in this replica's staging namespace; publication remains owed.
        #[arg(long)]
        provisional: bool,
        /// Route the obligation to a paired replica; grants no authority.
        #[arg(long, requires = "provisional", conflicts_with = "for_forge")]
        for_replica: Option<String>,
        /// Route the obligation to an opaque forge reference without transport.
        #[arg(long, requires = "provisional", conflicts_with = "for_replica")]
        for_forge: Option<String>,
        /// Changes to integrate. Several run as a queue, in dependency order,
        /// stopping at the first that needs a person. Omit to infer the change
        /// from the current worktree, or when selecting with --tag
        change: Vec<String>,
        /// Integrate every change carrying all supplied tags, in dependency order
        #[arg(long)]
        tag: Vec<String>,
        /// Provisional mode selects an unchecked staging branch in the local replica namespace.
        /// Its declarations may add gates but cannot weaken canonical policy.
        /// Integrate into this branch; its gate, actor, contribution and
        /// authorization declarations govern every integration check
        #[arg(long)]
        into: Option<String>,
        /// Local integration shape: ff-only advances to the approved head
        /// and refuses divergence; no-ff creates a merge commit. Resolution: flag,
        /// operator defaults, target project defaults, user config, then ff-only.
        /// Project and operator allowed shapes intersect; squash history permits
        /// one commit above the member's destination, projected during queue dry runs.
        #[arg(long, value_enum)]
        shape: Option<integration::Shape>,
        /// Merge commit message, requires resolved no-ff shape (defaults to "merge(<slug>): <title>")
        #[arg(long)]
        message: Option<String>,
        /// Delete the merged branch and remove only a clean worktree inside the
        /// sandbox, excluding the integration checkout. Arc removes only the checkout
        /// instance it created, identified by an owner record in that checkout’s
        /// Git administrative directory. The registered
        /// checkout must still hold the change branch. An ignored directory outside
        /// .arc/ identified as a build artifact by a valid CACHEDIR.TAG, a built-in
        /// recognizer (`arc` lists them), or a configured integration.disposable
        /// rule's path and marker
        /// is eligible for removal only if a scan finds no nested Git repository
        /// and encounters no read error. This applies under either discard scope;
        /// a worktree containing another repository is never removed. The whole
        /// filesystem tree is walked independently of Git status, excluding only
        /// the checkout's own .git file at its root, without following symlinks.
        /// A recorded worktree path that is itself a symlink keeps the checkout.
        /// integration.discard defaults to artifacts; --discard ignored also discards
        /// other ignored files and directories outside .arc/. Tracked edits,
        /// untracked files and index entries marked skip-worktree or assume-unchanged
        /// keep it. Ignored .arc/ entries, including recognized artifacts, keep
        /// the checkout under either scope.
        /// An outbox holding only the spool's regular .gitignore with "*" and a
        /// trailing newline is disposable only when its Git administrative ownership
        /// record identifies the file and records successful promotion. Foreign
        /// metadata, unrecorded ownership and other outbox content keep the checkout.
        /// Kept checkouts retain checked-out branches. Failed worktree removal
        /// skips branch deletion even if Git dropped the registration. See
        /// `arc guide cleanup` for recovery. Cleanup failures warn after
        /// closure and do not fail integration or stop a queue. Overrides integration.cleanup;
        /// absent either flag, the resolved style default applies (built-in false).
        #[arg(long, conflicts_with = "no_cleanup")]
        cleanup: bool,
        /// Select integration.discard: artifacts (built-in) discards recognized build
        /// artifacts; ignored uses the parent checkout's Git ignore rules outside
        /// .arc/. A worktree containing another repository is never removed under
        /// either scope. Cleanup walks the whole filesystem tree independently of
        /// Git status for .git entries and bare repositories (HEAD, objects/, refs/).
        /// Repository paths are named. The checkout's own .git file at its root is
        /// the only exclusion. The walk never follows symlinks; any read error
        /// keeps the checkout. Tracked edits, untracked files and index
        /// entries marked skip-worktree or assume-unchanged keep the checkout.
        /// Ignored .arc/ entries, including recognized artifacts, keep it under
        /// either scope; only owned, emptied outbox metadata is exempt.
        /// Ownership checks apply under either scope. Cleanup uses cleanup, discard
        /// and disposable values selected before the merge; a change's policy edits
        /// do not govern its own cleanup.
        /// Implies --cleanup; overrides configured discard scope for single changes
        /// and queues.
        #[arg(long, value_enum, conflicts_with = "no_cleanup")]
        discard: Option<style::Discard>,
        /// Keep the merged branch and worktree, overriding integration.cleanup
        #[arg(long, conflicts_with = "cleanup")]
        no_cleanup: bool,
        /// Report what would happen without merging, closing, or writing.
        /// With `--debt`, the plan reads the change as it would once that debt
        /// is declared and says which debt it would declare; a declaration
        /// the real run would refuse is refused with the same message. Queues
        /// stop at known blockers before projection; future gates,
        /// replay and checkout guards are conditional. Style, history, approval,
        /// danger and provenance resolve against each member's projected destination.
        /// Exact-patchset review vetoes stop even an unresolved projection.
        /// After a divergent merge or replay, later destination ancestry,
        /// merged policy, style, history and
        /// authorization remain conditional. Prerequisites follow
        /// supersession successors through projected closures, rejecting missing
        /// successors and cycles
        #[arg(long)]
        dry_run: bool,
        /// With --dry-run, print the plan as `arc-integration-plan/1` JSON:
        /// the authorization basis the integration event would record, the
        /// target revision it was decided at, the approved head, and the tree
        /// the integration would ship, and its shape. The same decision governs
        /// the dry run and execution; a refusal prints the blocker on stderr
        /// and nothing on stdout. With `--debt`, the plan's `debt` object names
        /// the kind, reason, bound patchset and, for `ineligible-review`, the read,
        /// and qualifiers, with `disposition` `would-declare`
        /// or `already-declared`; a debt not yet declared has no event in
        /// `authorization`. Provisional retries identify a completed
        /// preparation through reuse_event_id and reuse_commit, with merge_commit
        /// false. With provisional execution, emit `arc-provisional-transition/2`
        /// with observed refs, event publication, retained intent and recovery command.
        /// A later refusal includes any debt written or reused earlier in the
        /// invocation, including a failure to reread the ledger after declaration.
        /// A debt whose publication failed is reported too, with its
        /// `publication` observed as durable, visible-unconfirmed, absent or unknown.
        /// Applied intent recovery precedes eligibility checks for a fresh preparation.
        /// Unapplied retries enforce current readiness and the saved basis. Explicit
        /// destination or recipient conflicts refuse with the exact retry parameters.
        /// One change only
        #[arg(long, requires = "integration_json_mode")]
        json: bool,
        /// Compare the fresh decision with a plan an earlier
        /// `--dry-run --json` printed. The fresh readiness evaluation alone
        /// decides; the file never changes the decision. When the approved
        /// head, the target revision, the gate or policy declarations
        /// (a gate's `binds` among them), or the approval moved since, a
        /// refusal adds one line naming what moved.
        /// A permitted integration proceeds with a warning naming what moved.
        /// Provisional plans also compare recipient and prerequisite references.
        /// An unchanged basis adds nothing. One change only
        #[arg(long = "expect-basis", value_name = "FILE", conflicts_with = "dry_run")]
        expect_basis: Option<PathBuf>,
        /// Integrate without an independent verdict, recording the review this
        /// change still owes. One change only: the reason binds to one
        /// patchset, so it has nothing to say about a queue. It stands in
        /// for a verdict nobody recorded — and
        /// for a self-approval policy would reject — in the same invocation.
        /// The waiver binds to the patchset's review head, following only
        /// signature-only and role-addition rewrites; any other message or
        /// content rewrite requires a fresh snapshot and declaration.
        /// The debt's production record names the ledger's planner,
        /// implementer, orchestrator and integrator. It also keeps the
        /// `Implemented-by` values of the commits in the range verbatim as a
        /// projection for comparison; a range naming none records an empty
        /// list. Trailers never decide a role.
        /// Debt cannot override a standing request for changes on this patchset,
        /// even when contested (see `arc guide debt-obligations`). The obligation
        /// survives closure and `arc query --debt` finds it; discharge it
        /// with `arc audit`. A refused integration keeps the debt it
        /// declared, and a retry with the same reason reuses it, including a debt
        /// held in an import batch. Reuse confirms its backing publication. Divergence
        /// observed under the target and change locks refuses before declaration.
        /// External Git moving the target after that observation can retain debt.
        /// With `--dry-run` nothing is declared: the plan shows the debt. A
        /// provisional execution that refuses after the declaration ends its
        /// text output with `debt event <id> <written|reused> publication=<state>`;
        /// `--json` carries the same receipt
        #[arg(long = "debt", value_name = "REASON")]
        debt: Option<String>,
        /// Explicit triage importance rank for the debt (`critical`, `high`,
        /// `normal`, `low`). Recorded as a separate append-only fact without
        /// altering the debt event or integration authorization. Changes
        /// touching declared `[danger]` paths default to `high` when undeclared
        /// (overridable by an explicit declaration); changes opened
        /// `--dangerous` carry a hard `high` floor
        #[arg(
            long = "importance",
            value_enum,
            value_name = "RANK",
            requires = "debt"
        )]
        debt_importance: Option<DebtImportance>,
        /// What kind of deficit the debt records. Omitted, arc derives it from
        /// the ledger; a declared kind wins, because arc cannot tell a merge
        /// resolution from a repair. `ineligible-review` records that a read
        /// did not clear. A declaration takes the reason from
        /// `--qualifier`, and the read from `--read`; arc derives it only
        /// under `review_clearance = "assessed"`, for an approval that finds
        /// without clearing.
        /// `findings-deferred` and `replayed-unread` are derived only:
        /// final-round integration and `arc land` record them respectively, and
        /// declaring it is refused
        #[arg(long = "kind", value_enum, requires = "debt")]
        debt_kind: Option<DebtMissing>,
        /// The verdict event of the read an `ineligible-review` debt names.
        /// Omitted, the latest verdict on the patchset the debt covers.
        /// Refused when the patchset has no verdict, or the event is not one
        /// of its verdicts
        #[arg(long = "read", value_name = "EVENT", requires = "debt")]
        read: Option<String>,
        /// A qualifier named by hand, repeatable: `same-model`, `same-family`,
        /// `below-floor`, `floor-unknown`, `reviewer-unseated`, `below-clearance`. The record
        /// reads as declared, which nothing corroborates
        #[arg(
            long = "qualifier",
            value_name = "QUALIFIER",
            value_enum,
            requires = "debt"
        )]
        qualifiers: Vec<ReviewQualifier>,
        /// Skip automatic contribution trailer stamping on this integration.
        /// By default (`[trailers] auto = true`), fast-forward integration
        /// stamps applicable missing projected role trailers (`Planned-by`,
        /// `Implemented-by`, `Reviewed-by`, `Orchestrated-by`) over
        /// `target..head` via a `role_additions` rewrite applied atomically
        /// with the target ref move (no-op when nothing is missing, respecting
        /// `commit.gpgsign`, refusing commits shared with other branches, tags,
        /// or stacked open changes, and moving only source, target, and
        /// required `refs/arc/*` pins), and `--shape no-ff` appends applicable
        /// missing trailers directly onto the merge commit message without
        /// rewriting branch commits (omitting `Reviewed-by` when the merged
        /// tree differs from the approved tree). `--dry-run` (single and
        /// queued) previews trailers and enforces shared-history checks.
        #[arg(long = "no-trailers")]
        no_trailers: bool,
    },
    /// Land several changes on their target in one guarded transition
    ///
    /// The members land in dependency order: each after every member it is
    /// `blocked_by`, ties in the order given; an earlier member satisfies a
    /// prerequisite. A member whose recorded base is the revision before it
    /// (the target for the first, the previous member's landed head after)
    /// lands as it is; when every member does, the landing is a stack. Any
    /// other member is replayed with `git replay` onto that revision, and the
    /// landing is composed: its head is pinned by `refs/arc/landing/<attempt>`
    /// and each member's original and landed commits are recorded in the
    /// attempt's intent alone, never as a rewrite. A replay that conflicts
    /// stops the attempt and names `arc rebase <member>`.
    ///
    /// A stack needs no replay debt. On replay, an eligible local approval
    /// can carry as `replayed-identical` without debt for an identical edit.
    /// A dry run names the approval. Preview and execution check the edit and
    /// refuse a changed edit without `--debt` (exit 3), even on a clean replay.
    ///
    /// Name every open member of each must-land-together component. Arc judges
    /// each member separately under the destination's policy at the revision
    /// where the landing starts. Planning and execution refuse an empty
    /// required-gate union (exit 5) before preparing either kind of attempt.
    /// The gates every member requires run once: a stack's planned gate
    /// union at its top head, using the selected destination even when the
    /// recorded target differs; a composed landing's at its composed head in a
    /// checkout the attempt owns (a leased slot when `[slots]` is declared, else a worktree
    /// of its own), with the attempt on their evidence; a gate two members
    /// declare differently refuses, and so, for a stack, does one the top head
    /// does not declare the same way. Under the commit guards everything
    /// pinned is read again and any difference refuses naming the field. The
    /// target and `refs/arc/landing-applied/<attempt>` move in one ref
    /// transaction, the target checkout follows, and one `landing-completed`
    /// event closes every member: each reads integrated via the landing, with
    /// its own range. Until then the members show `pending landing <attempt>`
    /// and refuse every other terminal transition. See `arc guide
    /// change-landing`
    #[command(
        group(clap::ArgGroup::new("land_diagnostic").args(["dry_run", "preview"])),
        group(clap::ArgGroup::new("land_comparison")
            .args(["diagnose", "max_comparisons", "evidence"]).multiple(true)
            .conflicts_with_all(["dry_run", "recover", "abandon", "reason", "max_attempts"])),
        after_help = "Exit status: 0 for a successful plan, landing, recovery or abandonment. A refusal before anything moved exits with its blocker's `arc check` code (3 no valid approval, including a changed replay without --debt, 7 prerequisite, 11 a replay that conflicts, 19 lands-with, 20 a pending landing, 5 no required gates or a gate failed). Other refusals exit 1, including a field that moved during the gate or an attempt recovery cannot finish. Exit 17 applies when a paired replica lacks integration authority."
    )]
    Land {
        /// The changes to land (`<change>` for this repository, or
        /// `<project>::<change>` for registered partner repositories). Within
        /// one repository prerequisites come first; across repositories,
        /// repositories integrate in declared command order after all pass
        /// read-only preflight
        #[arg(required_unless_present_any = ["recover", "abandon"])]
        changes: Vec<String>,
        /// The branch to land on, for every member, as `integrate --into`
        /// names one; without it the members must share a recorded target
        #[arg(long)]
        target: Option<String>,
        /// For an approved member replayed onto a different parent, select
        /// `replayed-unread` even for an identical edit. Completion records
        /// the approval, recorded base and landed parent. For a member without
        /// approval, the ordinary `arc integrate --debt` rules apply. Debt
        /// cannot override an external refusal on the member's recorded head
        #[arg(long, value_name = "REASON")]
        debt: Option<String>,
        /// Print the plan without writing anything
        #[arg(long = "dry-run")]
        dry_run: bool,
        /// Compute layer trees and replay obligations in disposable storage.
        /// Runs no gates or environment probes and grants no permission to land.
        #[arg(long, conflicts_with_all = ["recover", "abandon", "reason", "max_attempts"])]
        preview: bool,
        /// With --preview in one local repository (2–8 members), compare
        /// one exact check (TARGET is cli or unit). The optional diagnosis
        /// in the preview is `arc-composition-diagnosis/1`. A matching failure
        /// needs the same scoped diagnostic. An interaction candidate needs
        /// distinct, comparable passes for the target and every proper subset
        /// of the observed group. No cause, permission or minimality is implied.
        /// Runs no commands from the project, attempts or splits.
        #[arg(long, value_name = "GATE:TARGET:NAME", requires_all = ["preview", "max_comparisons"])]
        diagnose: Option<String>,
        /// Bound diagnosis to 1–32 sets including the full selection, then
        /// the baseline, then supplied subsets in argument order. At most
        /// one missing legal comparison is suggested within the limit.
        #[arg(long, value_name = "N", requires = "diagnose", value_parser = clap::value_parser!(u8).range(1..=32))]
        max_comparisons: Option<u8>,
        /// One explicit local terminal per set (up to 32). SET is full,
        /// base, or comma-separated full change IDs in preview order.
        /// CHANGE owns the receipt. STORE:RUN:EVENT:PATH follows
        /// `arc gates compare --help` including private file and digest rules.
        /// Full requires a failed check from the exact abandoned landing.
        /// Controls must match the target, tree (exact projected revision
        /// for commit gates), declaration, environment and check selection.
        /// A missing or changed observation leaves the comparison open.
        #[arg(
            long,
            value_name = "SET=CHANGE:STORE:RUN:EVENT:PATH",
            requires = "diagnose"
        )]
        evidence: Vec<String>,
        /// With --preview, print `arc-composition-preview/1`. With --dry-run,
        /// print `arc-landing-plan/1` or `arc-multi-repo-landing-plan/1`.
        #[arg(long, requires = "land_diagnostic")]
        json: bool,
        /// Finish an interrupted attempt: publish its saved completion when its
        /// applied ref exists, abandon it when the target never moved, and
        /// otherwise report the movement and close nothing. A finished
        /// attempt frees the slot it leased, its checkout left detached.
        /// Running it again changes nothing
        #[arg(long, value_name = "ATTEMPT", conflicts_with_all = ["changes", "abandon", "debt", "dry_run"])]
        recover: Option<String>,
        /// Abandon an attempt whose target arc did not move, freeing the slot
        /// it leased; needs --reason
        #[arg(long, value_name = "ATTEMPT", requires = "reason", conflicts_with_all = ["changes", "debt", "dry_run"])]
        abandon: Option<String>,
        /// Why the attempt is abandoned
        #[arg(long)]
        reason: Option<String>,
        /// How many attempts the landing may make, its first included. When
        /// a gate fails and more remain, arc splits it between
        /// must-land-together components: a prefix and a suffix of their
        /// dependency order, each a new attempt naming its parent, the suffix
        /// only once the prefix landed, and a failed child split again.
        /// Finding every failing one of n components takes at most 2n-1
        #[arg(long = "max-attempts", value_name = "N", default_value_t = 1, conflicts_with_all = ["recover", "abandon", "dry_run"])]
        max_attempts: u32,
        /// Skip automatic contribution trailer stamping for every member of
        /// this landing. By default (`[trailers] auto = true`), each landed
        /// layer stamps its own applicable missing projected role trailers
        /// bottom-to-top onto its commits while preserving trees and
        /// respecting `commit.gpgsign`. `--dry-run` previews per-member
        /// trailers without mutating Git state or ledger events.
        #[arg(long = "no-trailers", conflicts_with_all = ["recover", "abandon"])]
        no_trailers: bool,
    },
    /// List owed reviews in inbox order or export a batch for audit
    ///
    /// Filters intersect. Repeat a filter to accept any of its values.
    /// Unestablished session or model matches appear separately under
    /// `unresolved`. An unreadable change refuses the listing.
    /// See `arc guide debt-recovery` for packet contents and receipt use.
    DebtList(commands::debt_list::Args),
    /// Record a review obligation this change carries, or set its triage importance rank
    ///
    /// To list obligations or export an audit packet, use `arc debt-list`.
    ///
    /// Pass `--reason` to declare a debt (optionally alongside `--importance`
    /// and `--note`), or pass `--importance` alone to rank an in-force debt
    /// without altering its bound patchset or discharge rules. Importance is
    /// orthogonal to deficit kind (`arc guide debt-recovery`) and never weakens
    /// or discharges an obligation.
    ///
    /// A waiver binds to the patchset's review head, following only
    /// signature-only and role-addition rewrites. Any other message or content
    /// rewrite requires a fresh snapshot and declaration before debt can waive
    /// review of that head. For contested verdicts see `arc guide debt-obligations`.
    /// The production record names the ledger's planner, implementer,
    /// orchestrator and integrator. It also keeps the `Implemented-by` values
    /// of the commits in the range verbatim as a projection for comparison; a
    /// range naming none records an empty list. Trailers never decide a role.
    ///
    /// With `--extent` or `--extent-paths` the debt names what the owed
    /// review must cover, resolved against the patchset it binds to, or once
    /// the change closed against what shipped: for a member landed by
    /// replay, the range it landed as. Only a
    /// read whose extent covers it discharges it; any other read is listed
    /// beside it as partial coverage (`arc guide debt-obligations`).
    Debt {
        /// Change that owes the review
        change: String,
        /// What review is owed, and why it could not run. Required unless
        /// `--importance` is given to rank an in-force debt. The debt already
        /// in force, declared again unchanged, is reused rather than recorded
        /// twice. Extents compare at their signature-only or role-addition
        /// successors; confirmation syncs the unchanged backing publication.
        /// Imported obligations confirm the event in its backing import batch.
        #[arg(long, required_unless_present = "importance")]
        reason: Option<String>,
        /// Explicit triage importance rank for this change's review debt
        /// (`critical`, `high`, `normal`, `low`). Attaches to the change and
        /// carries forward across debt re-declarations without modifying the
        /// debt event or its patchset binding. Changes integrated touching a
        /// declared `[danger]` path default to `high` when undeclared
        /// (overridable by an explicit declaration); changes opened
        /// `--dangerous` carry a hard `high` floor.
        #[arg(long, value_enum)]
        importance: Option<DebtImportance>,
        /// Optional explanation recorded beside `--importance`
        #[arg(long, value_name = "WHY", requires = "importance")]
        note: Option<String>,
        /// What kind of deficit this records. Omitted, arc derives it from the
        /// ledger; a declared kind wins, because arc cannot tell a merge
        /// resolution from a repair. `ineligible-review` records that a read
        /// did not clear. A declaration takes the reason from
        /// `--qualifier`, and the read from `--read`; arc derives it only
        /// under `review_clearance = "assessed"`, for an approval that finds
        /// without clearing.
        /// `findings-deferred` and `replayed-unread` are derived only:
        /// final-round integration and `arc land` record them respectively, and
        /// declaring it is refused
        #[arg(long, value_enum, requires = "reason")]
        kind: Option<DebtMissing>,
        /// The verdict or audit event of the read an `ineligible-review` debt
        /// names: a verdict on the patchset the debt covers or, once the
        /// change integrated, an audit of what shipped. Omitted, the latest
        /// such verdict, else the latest audit. Refused when there is
        /// neither, or the event is not one of them
        #[arg(long = "read", value_name = "EVENT", requires = "reason")]
        read: Option<String>,
        /// A qualifier named by hand, repeatable: `same-model`, `same-family`,
        /// `below-floor`, `floor-unknown`, `reviewer-unseated`, `below-clearance`. The record
        /// reads as declared, which nothing corroborates
        #[arg(
            long = "qualifier",
            value_name = "QUALIFIER",
            value_enum,
            requires = "reason"
        )]
        qualifiers: Vec<ReviewQualifier>,
        /// What the owed review must cover: the whole subject, which is the
        /// patchset the debt binds to (once the change closed, what shipped;
        /// for a member landed by replay, the range it landed as), in the
        /// domain `--extent-domain` names.
        /// With neither this nor `--extent-paths`, the obligation's extent is
        /// not established, and a read naming one discharges it only when
        /// whole
        #[arg(
            long = "extent",
            value_enum,
            value_name = "whole",
            requires = "reason",
            conflicts_with = "extent_paths"
        )]
        extent: Option<crate::extent::WholeExtent>,
        /// What the owed review must cover: the entries of the subject these
        /// path globs match (`**` spans directories, `*` stops at one, a
        /// trailing `/` names a subtree). Each glob resolves, before anything is written,
        /// to every matching path with its blob at the subject's revision,
        /// and in the diff domain to each deletion with its blob at the base.
        /// The glob is never stored. A glob matching nothing is refused
        #[arg(long = "extent-paths", value_name = "GLOB", num_args = 1.., requires = "reason")]
        extent_paths: Vec<String>,
        /// Entries `--extent-paths` leaves out, as globs resolved the same
        /// way and recorded as the extent's exclusions. A glob matching
        /// nothing, or exclusions leaving no entry, is refused
        #[arg(long = "extent-exclude", value_name = "GLOB", num_args = 1.., requires = "extent_paths")]
        extent_exclude: Vec<String>,
        /// The extent's domain: `diff`, the change from its patchset's base
        /// to its head (the default), or `tree`, the candidate tree at that
        /// head. A read of one domain never covers an obligation of the other
        #[arg(
            long = "extent-domain",
            value_enum,
            value_name = "DOMAIN",
            requires = "reason"
        )]
        extent_domain: Option<crate::extent::Domain>,
    },
    /// Record a review performed after integration (never a late verdict)
    ///
    /// Declare the auditor with --actor or ARC_ACTOR, or use --on-behalf-of
    /// to name the reviewer represented. A receipt names its own reviewer.
    /// An identity inferred from Git or the harness session, even after
    /// `eval "$(arc env)"` corroborates the session, cannot discharge debt.
    /// A direct audit under that identity refuses before writing unless
    /// --record-undischarged is given.
    ///
    /// An audit discharges a debt when it approves or requests changes and its
    /// auditor is independent of the work's ledger authorship: the patchset's declared
    /// contributors, else its effective author, and its production record's
    /// implementer. Planning and orchestrating never refuse; the audit
    /// records those roles beside the verdict. A `changes-requested` audit is
    /// the review the debt owed; its findings carry what remains. A
    /// `comment-only` audit judged nothing: it is listed as a read and the
    /// debt stays owed. Under assessed policy, an agent needs a clearing judgment
    /// from the applicable review ladder. Other agent reads record findings only.
    ///
    /// After writing, the audit prints `debt discharged` when it discharged
    /// the debt, `debt already discharged by <event>` when an earlier read
    /// had, and otherwise what the debt still owes and why this read leaves
    /// it owed.
    ///
    /// Unless the dated tie-break election in `arc guide debt-review` applies,
    /// an approving audit recorded under the model of the ledger's implementer
    /// of the audited range, at any effort, warns that it shows a review
    /// happened and not that it was independent of whoever wrote the work.
    /// Where the ledger records no implementer model, the audit says so and is
    /// judged by the actor, session and harness; `Implemented-by` trailers are
    /// reported as declared text only. A debt recorded before production
    /// summaries existed still reads the shipped patchset's ledger authorship,
    /// including a historical integrated closure that recorded only its
    /// integrated commit.
    /// Where `forbid_self_approval` is on it is refused, with the remedy a
    /// contributor match gets. Such a read never discharges review debt,
    /// regardless of self-approval policy: permission to approve does not
    /// establish independent coverage. `[policy] tiebreak_reviewers` is read
    /// from the destination's current committed policy layered with operator
    /// policy, never the candidate. Only mixed-model work qualifies; recorded model#effort
    /// and any observed coordinate must match an entry in force at created_at.
    /// Contributor, actor, authoring-session and assumed-identity bars remain.
    /// An unavailable election grants no exception; ordinary audit rules decide
    /// whether the read can record, and a recorded audit reports the lookup failure.
    /// The audit retains its election and destination, or absence, despite later date edits;
    /// capability and coverage requirements still apply. `--verdict changes-requested` is
    /// available to authors under the same identity rules. The warning,
    /// the refusal, debt discharge, and the
    /// planner and orchestrator roles the audit records its auditor holding
    /// compare the model the audit records and, where the auditor's session
    /// store observed another, the observed one: either matching counts, and
    /// the warning, refusal or discharge bar names which model matched, with
    /// the declared model beside an observed one.
    ///
    /// With `--extent` or `--extent-paths` the audit records what it read,
    /// resolved against what the change shipped: its patchset, or for a
    /// member landed by replay the range the landing replayed it as. It
    /// discharges a debt only when that extent covers the debt's, and is otherwise listed
    /// beside the obligation as partial coverage, as is an audit naming no
    /// extent against a debt that names one (`arc guide debt-obligations`).
    /// Audits of a ladder-changing range use its
    /// pre-integration registry; other audits use the destination head. Read-time
    /// debt projection keeps the stricter checkout or target clearance policy.
    /// `arc guide debt-clearance` defines the complete rule and cutoff.
    Audit {
        /// Change whose integrated revision was reviewed
        #[arg(required_unless_present = "receipt")]
        change: Option<String>,
        /// Record a read under an assumed identity without discharging debt.
        /// Refused for a declared or represented auditor. All policy and role
        /// restrictions still apply, including any ban on self-approval
        #[arg(long, conflicts_with = "receipt")]
        record_undischarged: bool,
        /// The auditor's verdict on the integrated revision
        #[arg(long, value_enum, required_unless_present = "receipt")]
        verdict: Option<Verdict>,
        /// Inline body text
        #[arg(long)]
        body: Option<String>,
        /// Read body from file ('-' for stdin)
        #[arg(long, conflicts_with = "body")]
        body_file: Option<String>,
        /// Findings batch: a path to a JSON array, or '-' for stdin, in the
        /// shape `arc review --help` states for `--findings-json`, without an
        /// `anchor`: an audited revision has no patchset diff to anchor to
        #[arg(long = "findings-json")]
        findings_json: Option<String>,
        /// What the auditor read: the whole subject, which is what the change
        /// shipped (its patchset, or for a member landed by replay the range
        /// the landing replayed it as), in the domain `--extent-domain` names. With
        /// neither this nor `--extent-paths`, the audit's extent is not
        /// established, and it discharges no obligation that names one
        #[arg(
            long = "extent",
            value_enum,
            value_name = "whole",
            conflicts_with = "extent_paths"
        )]
        extent: Option<crate::extent::WholeExtent>,
        /// What the auditor read: the entries of the subject these path globs
        /// match (`**` spans directories, `*` stops at one, a trailing `/`
        /// names a subtree). Each glob resolves, before anything is written,
        /// to every matching path with its blob at the subject's revision,
        /// and in the diff domain to each deletion with its blob at the base.
        /// The glob is never stored. A glob matching nothing is refused
        #[arg(long = "extent-paths", value_name = "GLOB", num_args = 1..)]
        extent_paths: Vec<String>,
        /// Entries `--extent-paths` leaves out, as globs resolved the same
        /// way and recorded as the extent's exclusions. A glob matching
        /// nothing, or exclusions leaving no entry, is refused
        #[arg(long = "extent-exclude", value_name = "GLOB", num_args = 1.., requires = "extent_paths")]
        extent_exclude: Vec<String>,
        /// The extent's domain: `diff`, the change from its patchset's base
        /// to its head (the default), or `tree`, the candidate tree at that
        /// head. A read of one domain never covers an obligation of the other
        #[arg(long = "extent-domain", value_enum, value_name = "DOMAIN")]
        extent_domain: Option<crate::extent::Domain>,
        /// Record every audit item of an `arc-review-receipt/1` file from
        /// `arc receipt template --audit`, each on its own integrated change,
        /// for the reviewer the receipt names (`arc receipt --help` has the
        /// shape). Each item is recorded as `--verdict` records one, and
        /// discharges exactly what that audit would; a read that discharges
        /// nothing is recorded and reports its bar. A receipt holding verdict
        /// items, or both kinds, is refused. Exits 1 when any item was
        /// refused; the others still record
        #[arg(long, value_name = "FILE", conflicts_with_all = [
            "change", "verdict", "body", "body_file", "findings_json",
            "extent", "extent_paths", "extent_exclude", "extent_domain",
        ])]
        receipt: Option<PathBuf>,
        /// With --receipt, emit `arc-receipt-result/1`
        #[arg(long, requires = "receipt")]
        json: bool,
    },
    /// Close a change without arc performing the merge
    ///
    /// The change and closure event are printed before retention cleanup.
    /// A retention cleanup failure, including a ref lock or a hook rejecting
    /// deletion, warns with the ref prefixes that may still hold pins; the
    /// recorded closure succeeds. A change in a slot (arc guide slots) has a
    /// clean checkout detached at its HEAD, its branch kept, slot-released
    /// recorded and the lease freed; a slot in use, or holding uncommitted or
    /// untracked work, keeps its lease and the output says so.
    Close {
        /// Change to close
        change: String,
        /// Assert an integration arc did not perform, at this revision. Carries
        /// no authorization: arc did not guard this merge
        #[arg(long = "assert-integrated")]
        assert_integrated: Option<String>,
        /// The patchset that was integrated (defaults to the latest)
        #[arg(long, requires = "assert_integrated")]
        patchset: Option<String>,
        /// The branch it was integrated into (defaults to the target branch)
        #[arg(long, requires = "assert_integrated")]
        into: Option<String>,
        /// Assert where the target stood before, naming an ancestor of the
        /// asserted revision regardless of its parent count. If omitted, a
        /// merge head supplies its first parent; other heads record no base
        #[arg(long = "target-before", requires = "assert_integrated")]
        target_before: Option<String>,
        /// Assert that the patchset's commits landed as other commits (a
        /// cherry-pick, a rebase, or a squash merge arc did not perform), in
        /// place of the asserted revision containing the source head. FILE
        /// ('-' for stdin) is `arc-correspondence/1` JSON: {"schema",
        /// optional "mode": "commit"|"squash", "change" (the change id),
        /// "patchset", "source_head", "target_before", "revision",
        /// "commits": [{"source", "landed"}]}. The binding fields must name
        /// this change, the closed patchset and its head, --target-before
        /// (required) and the asserted revision. In commit mode (default),
        /// every commit of the patchset, oldest first, maps to one commit in
        /// target-before..revision, one to one, each landed commit
        /// descending from the one before it, with equal stable Git patch
        /// ids or parent/result trees. In squash mode, every source commit
        /// maps to one non-merge landed commit matching the combined diff or
        /// tree of base..source_head. A merge or an empty commit on either
        /// side is refused. Each refusal names the commit and the rule. The
        /// closure stays asserted, carries no gate evidence and records the
        /// pairs
        #[arg(
            long,
            value_name = "FILE",
            requires_all = ["assert_integrated", "target_before"],
            conflicts_with_all = ["external_reference", "derive_correspondence"]
        )]
        correspondence: Option<PathBuf>,
        /// Derive and verify an `arc-correspondence/1` commit or squash
        /// correspondence automatically from base..patchset-head and
        /// target-before..revision when commits match unambiguously by stable
        /// Git patch ids or tree equivalence. Refuses ambiguous or mismatched
        /// ranges, naming the commit and rule
        #[arg(
            long = "derive-correspondence",
            requires_all = ["assert_integrated", "target_before"],
            conflicts_with_all = ["correspondence", "external_reference"]
        )]
        derive_correspondence: bool,
        /// Close as abandoned: the work stopped and nothing was merged
        #[arg(long)]
        abandoned: bool,
        /// Superseded by another change
        #[arg(long, visible_alias = "superseded-by")]
        superseded: Option<String>,
        /// Clean up the closed change's worktree, branch, and slot lease when
        /// safe (requires --abandoned, --superseded, or --assert-integrated)
        #[arg(long)]
        cleanup: bool,
        /// Opaque upstream reference for an external approval at this patchset
        #[arg(long = "external-reference")]
        external_reference: Option<String>,
    },
    /// Record or withdraw rewrite maps, and resolve recorded revisions
    History {
        #[command(subcommand)]
        cmd: Option<HistoryCmd>,
    },
    /// Rewrite this repository's history, carrying every recorded revision
    /// forward
    Rewrite {
        #[command(subcommand)]
        cmd: Option<RewriteCmd>,
    },
    /// Register, show, list, judge, and retire candidates: alternative
    /// answers to a brief, recorded without opening a change
    Candidate {
        #[command(subcommand)]
        cmd: Option<CandidateCmd>,
    },
    /// Record what a change or a candidate read, declared, and captured:
    /// read records from a tool's record, attributed declarations, and
    /// capture reports
    Context {
        #[command(subcommand)]
        cmd: Option<ContextCmd>,
    },
    /// Record and list caller-declared review passes
    Pass {
        #[command(subcommand)]
        cmd: Option<PassCmd>,
    },
    /// Name a revision somebody is testing, with the changes and todos open
    /// at it, and read what landed, closed or was filed since.
    ///
    /// `arc journal checkpoint` is a different record: progress on a claimed
    /// journal artifact. See `arc guide ending`.
    Checkpoint {
        #[command(subcommand)]
        cmd: Option<CheckpointCmd>,
    },
    /// Record delegated run dispatches, the backend sessions that executed
    /// them, and their terminal outcomes
    Run {
        #[command(subcommand)]
        cmd: Option<RunCmd>,
    },
    /// Report what the executor sessions bound to a change's or a journal
    /// artifact's runs consumed, retain the facts the report rests on, and
    /// export the evidence its sessions are divided by
    Cost {
        #[command(subcommand)]
        cmd: Option<CostCmd>,
    },
    /// Import or inspect the repository's dated review capability registry.
    ///
    /// `import` validates `arc-review-ladder/1` JSON or TOML and writes
    /// `.arc/review-ladder.toml` only in the current open change's checkout.
    /// `show` reads the target branch's committed registry, never the
    /// candidate's file. See `arc guide debt-clearance` for the registry contract.
    ReviewLadder {
        #[command(subcommand)]
        cmd: Option<ReviewLadderCmd>,
    },
    /// Cold review mechanics: limits, ladders, guards, external verdicts, notes and passes
    Rounds {
        #[command(subcommand)]
        cmd: Option<RoundsCmd>,
    },
    /// Read or write policy kept with this repository's local Arc ledger
    Policy {
        #[command(subcommand)]
        cmd: Option<PolicyCmd>,
    },
    /// Record local forge facts without contacting providers.
    ///
    /// Typed observation admission preserves coverage, acquisition time and generation
    /// references; legacy flag forms assert unretained facts with unknown acquisition time.
    /// Recorded PR bindings survive import; provider/native identity separates replacement
    /// PRs, and ambiguous unbound history stays unknown. Stored conflicts and invalid facts
    /// remain readable as forge diagnostics; projections naming unusable observations
    /// remain unresolved.
    Forge {
        #[command(subcommand)]
        cmd: Option<ForgeCmd>,
    },
    /// Show resolved paths and style values with sources as arc-config/1 JSON
    ///
    /// Style precedence: flag, operator defaults, HEAD project defaults, user, builtin.
    /// Style inspection parses user configuration and repository policy; malformed style or
    /// constraint tables and known keys refuse with file and key. A missing user
    /// configuration selects built-in settings; filesystem access errors refuse with the
    /// path and cause. Records no events; ledger reads do not require a parseable append
    /// policy.
    Config {
        /// Probe every local path required to write the ledger
        #[arg(long)]
        check_writable: bool,
        /// Emit the writability probe as structured JSON
        #[arg(long)]
        json: bool,
    },
    /// Make, compare, and remove a disposable copy of this project under a
    /// sandbox prefix
    Sandbox {
        #[command(subcommand)]
        cmd: Option<SandboxCmd>,
    },
    /// Inspect ledger presence without creating or mutating ledger files
    Ledger {
        #[command(subcommand)]
        cmd: Option<LedgerCmd>,
    },
    /// Check the append-only ledger for malformed or stale state (read-only)
    ///
    /// Reports the build commit and tracked-tree clean/dirty state in text and arc-doctor/6
    /// JSON. Builds outside Git and reusable invariant builds report unknown.
    /// An unreadable or malformed project or operator policy is the problem
    /// `policy-unreadable`, naming the file and error.
    /// Unfinished provisional transitions report their merge, refs, event state, retained
    /// intent and exact recovery command as problems. A `refs/arc/retained` ref whose
    /// object is gone is the problem `retained-object-missing`; a commit the ledger cites
    /// as a patchset head or a verdict's revision, that a forge fact records as the
    /// provider's own, or that a checkpoint names, that no ref reaches is the advice
    /// `unretained-commit`, with the `git
    /// update-ref` that holds it. A custody file whose bytes do not hash to its name is the
    /// advice `custody-content-mismatch`, and a temporary file an interrupted custody write
    /// left over an hour ago is the advice `custody-temp-orphaned`; neither is removed. A
    /// receipt a read cites whose bytes custody does not hold is the advice
    /// `receipt-unavailable`, one whose held bytes fail verification `receipt-corrupt`,
    /// and a receipt reference that records no byte length `receipt-length-unrecorded`;
    /// each names the read, its change, the receipt key and digest. An
    /// unreadable custody directory, or one that is a symlink, is the problem
    /// `custody-unreadable`. A failed reachability walk is the problem
    /// `retention-reachability-failed`; the report retains all findings collected before
    /// that failure. A change whose events fail to reduce is the problem
    /// `unreplayable-change`, naming the change with the reduction error. Admitted active
    /// rewrites prove falsification identity without advancing recorded revisions; dangling
    /// revision diagnostics still inspect the recorded objects, a checkpoint's revision and
    /// recorded change heads among them, each finding naming the checkpoint. A reference
    /// replay set aside because only a withdrawn rewrite map carried it is the advice
    /// `set-aside-reference`,
    /// naming the change, the event, both revisions and the recovery. A hold release that names no
    /// active hold is the advice `hold-release-names-no-hold`; a change already reported with
    /// a problem is not checked for one. Under `[policy] review_clearance = "assessed"`, a
    /// debt it leaves owed that a read would discharge without it is the advice
    /// `clearance-keeps-debt-owed`, naming the change, the debt, that read and the debt's
    /// findings reads. Where gates declare budgets and `.arc/worktrees.toml` declares a
    /// `[prepare]` command that no dangerous path names, the advice `preparation-unguarded`
    /// names the policy line to add: preparation is read from the evaluated checkout, so a
    /// change could move gate work into it, outside every budget.
    ///
    /// Git identity, bare checkout and signing problems are included; the scoped
    /// project exception and shared orientation views are defined in `arc guide sandbox`.
    /// Exits 0 when the ledger is clean or carries only advice, and 1 when it
    /// reports a problem. A ledger that cannot be read at all also exits 1,
    /// with the error on stderr and no report; a usage error exits 2.
    /// Records no events; ledger reads do not require a parseable append policy.
    Doctor {
        /// Emit the machine-readable JSON view instead of text
        #[arg(long)]
        json: bool,
        /// Show every item behind grouped advice
        #[arg(long, conflicts_with = "json")]
        verbose: bool,
    },
    /// Manage the opt-in Git hook pack (never installed automatically)
    Hooks {
        #[command(subcommand)]
        cmd: Option<HooksCmd>,
    },
    /// Print a portable convention specification, independent of arc state
    Instructions {
        #[command(subcommand)]
        cmd: Option<InstructionsCmd>,
    },
    /// Aggregate changes, inboxes, or backlog across every known project,
    /// and retire or restore a project's registration
    Workspace {
        #[command(subcommand)]
        cmd: Option<WorkspaceCmd>,
    },
    /// Advise (never execute) rebases for open dependents of a change
    ///
    /// Aggregate reads name unreadable changes with their errors on stderr and retain
    /// readable changes; a selected unreadable change fails Records no events; ledger reads
    /// do not require a parseable append policy.
    Restack {
        /// Change to act on. Omitted, it is inferred from the current branch,
        /// then from the worktree the command runs in
        change: Option<String>,
        /// Print the rebase commands without running them
        #[arg(long)]
        advise: bool,
    },
    /// Internal hook entry point invoked by installed hook scripts
    #[command(hide = true)]
    HookRun {
        /// Hook name (e.g. post-commit, prepare-commit-msg)
        name: String,
        /// Remaining hook arguments, passed through verbatim
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Orient a session: ledger queue, journal backlog, live lanes, and recent sessions
    /// across harnesses.
    ///
    /// Recent activity without filed artifacts or a naming handoff/conclusion is marked
    /// unfiled. Filing counts include direct writes and published transition successors,
    /// with import and spool provenance. Stale filings name the `journal filed` query;
    /// plain reads record no activity. Project memories precede global memory titles with
    /// their ages in days; bodies are read on demand with journal show --global. An
    /// unavailable journal carries its own warning, including global_memory_error or
    /// project_journal_error in JSON; readable sources remain in the output. Each recording
    /// backend is queried once with an unrestricted candidate window. Backend scan bounds
    /// and failures appear in session_discovery_errors; readable rows remain ranked by
    /// recorded activity. Pending transitions carry a diagnostic and do not count as
    /// filings or naming handoffs/conclusions. Publication requires the supersedes link and
    /// a complete staged body match or the source's recorded retirement; a readable
    /// successor prefix is insufficient. Text warns when the running build differs from
    /// HEAD in an arc-ledger checkout: older for an ancestor, differs otherwise, with dirty
    /// builds identified. Other projects and unknown build revisions have no warning.
    /// Unreadable changes are named with their errors on stderr; readable changes remain in
    /// the output The worktree filesystem is measured at the configured worktree root; a
    /// configuration that cannot be loaded measures the current checkout and warns on
    /// stderr Provisional integration obligations have a separate section and do not count
    /// as review debt. Recorded producer models that are missing, placeholders or session
    /// ids print as model not recorded. JSON production identities and review coverage
    /// retain raw values with model_recorded: false; valid models omit the flag. JSON
    /// recent sessions retain raw models with model_recorded: false when the model is
    /// missing, a placeholder or a session id; valid models omit it.
    ///
    /// Human ledger sections name guide topics for the blockers already observed.
    /// Open changes with post-review scope expansion carry a derived `[scope-expanded]`
    /// marker (`scope_expanded` in JSON), computed solely from recorded patchset
    /// footprints and ledger events without per-change Git diffs.
    /// The text debt summary lists up to 8 whole paths in rank order with `(+N more)`
    /// (512 bytes of paths and separators unless `--all`),
    /// reports age buckets (`<=7d`, `8-30d`, `>30d`), and caps `debt-owed` entries to
    /// `--limit` with a `+N more — arc debt-list` pointer; unowned branches, merged
    /// branches with no owner, and unowned worktrees obey `--limit` with `(+N more)`.
    /// Default text puts recent sessions and the journal preview before ledger rows.
    /// The text journal queue reports exact tier counts with a compact preview of up to
    /// 3 primary open items (bounded by `--limit`) and a `full queue: arc journal open`
    /// pointer. Default text previews two memories per scope, one workbench,
    /// one handoff and conclusion per session and one row per unowned list.
    /// With more than three debts, debt-owed rows give ID, importance and kind.
    /// Across displayed changes, text expands up to three short touched debts once
    /// (1024 bytes each). Repeated, oversized or larger groups show the total,
    /// highest importance, up to three IDs in debt order (at most `--limit`),
    /// and `arc check <change>` for full details. With `--all`, each displayed
    /// change lists all its matches, including reasons and paths.
    /// Use `--all` for details and the full queue.
    /// JSON retains full lists and adds optional `debt_summary` with `age_buckets` and
    /// full `surfaces`.
    /// When `--sessions` is non-zero and a local T3 host projection holds delegates
    /// for a shown recent session's thread, adds a compact non-authoritative
    /// `t3 delegates` line (`recent_sessions[].t3_delegates` in JSON,
    /// `basis: "t3-projection"`, `authoritative: false`) with recorded status counts
    /// and a `tapes exchange --delegates` drill-down command; `--sessions 0` skips
    /// T3 reads entirely, and absent or unreadable T3 stores are omitted silently.
    /// A journal project outside Git reports its journal without a ledger;
    /// ledger, replica and worktrees are null in JSON.
    ///
    /// Each intake configured as `[intake.<name>]` in the user config adds one
    /// line, `intake: <name>: <n> open items`, and the JSON field `intake`
    /// lists `{name, open}` per intake. Catchup only counts: it never reads,
    /// prints, or triages an item. A command that cannot start, exits non-zero,
    /// overruns 2 s, or prints no top-level integer `total` gives
    /// `intake: <name>: unavailable (<reason>)` and `{name, unavailable}`,
    /// and leaves the exit code alone. Nothing configured prints no intake line.
    Catchup {
        /// Change or bare `.md` journal artifact to orient on. A change renders
        /// the 4-part summary (arc-resume/8 JSON with --json), or read-only rescue
        /// with --transcript; a `.md` artifact renders read-only rescue
        #[arg(conflicts_with_all = ["session", "journal", "workspace", "here", "thread", "assigned_to", "archived", "item"])]
        change: Option<String>,
        /// Inspect an active or interrupted session read-only (defaults to the most recent session)
        #[arg(
            long,
            value_name = "ID",
            num_args = 0..=1,
            default_missing_value = "",
            conflicts_with_all = ["change", "journal", "startup", "workspace", "here", "thread", "assigned_to", "archived", "subject_only", "item"]
        )]
        session: Option<String>,
        /// Orient on a T3 thread (t3-thread://v2/<env>/<thread>, t3-thread://v1/<thread>, or t3:<id>)
        #[arg(
            long,
            value_name = "THREAD",
            num_args = 0..=1,
            default_missing_value = "",
            conflicts_with_all = ["change", "startup", "journal", "workspace", "here", "session", "assigned_to", "archived", "subject_only", "item", "transcript"]
        )]
        thread: Option<String>,
        /// With --thread, also match native sessions from T3 child delegate threads
        #[arg(long, requires = "thread")]
        with_delegates: bool,
        /// Without --startup, render the project journal orientation view (same
        /// read-only view as `arc journal catchup`). With --startup, inspect one
        /// bare local journal filename including archived evidence
        #[arg(
            long,
            value_name = "FILE",
            num_args = 0..=1,
            default_missing_value = "",
            conflicts_with_all = ["change", "change_flag", "session", "thread", "workspace", "here", "transcript", "subject_only", "item", "assigned_to"]
        )]
        journal: Option<String>,
        /// With --journal, list cold archived artifacts (the journal tail remains hot)
        #[arg(
            long,
            requires = "journal",
            conflicts_with_all = ["startup", "change", "session", "thread", "workspace", "here", "assigned_to"]
        )]
        archived: bool,
        /// Emit bounded arc-startup/1 context with zero T3 projection reads
        #[arg(long, conflicts_with_all = ["transcript", "workspace", "here", "session", "thread", "archived", "assigned_to", "get", "fields"])]
        startup: bool,
        #[command(flatten)]
        comparison: context::startup::Comparison,
        /// Inspect an exact CHANGE or --change without checking peers. Always
        /// incomplete. Supply fresh --actor, --harness and --session together
        /// to compare the claim. See arc guide orient for routing limits
        #[arg(long, requires = "startup", conflicts_with_all = ["journal", "item", "assigned_to"])]
        subject_only: bool,
        /// Inspect one local progress item by series name or filename and item ID
        #[arg(long, value_name = "SERIES:ITEM", requires = "startup", conflicts_with_all = ["change", "change_flag", "subject_only", "session", "thread", "journal", "workspace", "here", "assigned_to"])]
        item: Option<String>,
        /// Restrict the ledger queue buckets to changes assigned to this harness
        #[arg(long = "assigned-to", conflicts_with_all = ["change", "session", "thread", "journal", "archived", "startup", "workspace", "here", "transcript", "subject_only", "item"])]
        assigned_to: Option<String>,
        /// Render the cross-project workspace orientation view
        #[arg(long, conflicts_with_all = ["change", "session", "journal", "archived", "startup", "transcript", "assigned_to", "subject_only", "item"])]
        workspace: bool,
        /// Scope the workspace orientation view to projects under the current directory
        #[arg(long, conflicts_with_all = ["change", "session", "journal", "archived", "startup", "transcript", "assigned_to", "subject_only", "item"])]
        here: bool,
        /// Include a rescued change or session's sensitive transcript (read-only, opt-in only)
        #[arg(long, conflicts_with_all = ["journal", "archived", "startup", "workspace", "here", "thread", "assigned_to", "subject_only", "item"])]
        transcript: bool,
        /// Maximum operator turns to include from the transcript
        #[arg(long, default_value_t = 5, requires = "transcript")]
        tail: usize,
        /// Number of recent sessions, selected after ranking every discovered
        /// candidate by its last recorded activity rather than file modification time.
        /// Backend scan bounds can hide sessions that would rank inside this limit
        #[arg(long, default_value = "5")]
        sessions: usize,
        /// Cap each ledger bucket (default 10, unowned lists 1 or 10 with --all)
        /// and bound the journal preview (up to 3 primary items). Use
        /// `arc journal open` for the full queue
        #[arg(long)]
        limit: Option<usize>,
        /// Expand memories, workbenches, session references, debt detail and the journal queue
        #[arg(long)]
        all: bool,
        /// Emit the machine-readable JSON view instead of text
        #[arg(long)]
        json: bool,
        /// Populated by `parse_cli` when `--harness` was passed explicitly with `--session`
        #[arg(skip)]
        target_harness: Option<String>,
    },
    /// File a feature request in the project journal: the discoverable alias for `arc
    /// journal note --kind feature-request`.
    ///
    /// Read the queue back with `arc journal open` or `arc journal list --kind
    /// feature-request`
    Fr {
        /// The alias mounts the kind verb's own arguments rather than
        /// restating them, so the two cannot drift apart.
        #[command(flatten)]
        write: journal::KindWrite,
    },
    /// File or list tool and workflow feedback reports for a registered project.
    ///
    /// Resolves `<project>` through the workspace registry from any directory,
    /// including outside any Git repository. Unknown projects refuse and list
    /// registered project names. Uses the `feedback` journal kind (private by
    /// construction, carried by journal exchange) with the default `feedback`
    /// scaffold unless `--no-scaffold` is given.
    ///
    /// With `--key <slug>`, an open feedback report matching that key receives
    /// an appended evidence block instead of creating a duplicate. `--list`
    /// prints open feedback keys, routes, and evidence counts for `<project>`
    /// without writing. `--route` classifies where the finding belongs
    /// (`local`, `upstream`, `operator`, or `delegate`; default `local` on
    /// creation). Triage with `arc journal transition` or `arc journal consume
    /// --outcome discarded`.
    Feedback(commands::feedback::FeedbackArgs),
    /// Where each series of work stands: its items, their stages, proof
    /// status, and what waits on a person.
    ///
    /// A series is a `progress` journal artifact whose items are journal
    /// events, one per edit. A linked item's stage is what its change's
    /// events in the ledger holding it record, this project's or another
    /// registered project's; `arc status` is the live reading. Multiple items
    /// may link to one change, and opt-in `proof = required` items block
    /// local readiness until covered by a discriminating brief probe. Without
    /// an argument, or with `arc progress list`, incomplete non-retired series
    /// print in full while 100%-complete unretired series collapse to one line
    /// with a retire hint (`--all` or `--plain` expands them), followed by each
    /// related series of another project in compact form. Also available via
    /// the `arc series` alias. The default is a view for a person, painted when
    /// standard output is a terminal; `--plain` prints every recorded fact as
    /// text and `--json` the versioned `arc-progress/1`. See `arc guide progress`
    /// and, for the separate `--settlement` report, `arc guide settlement`.
    #[command(alias = "series")]
    Progress(commands::progress::ProgressArgs),

    /// Show assignments, leases and dependencies for one explicit scope
    ///
    /// Select one series or milestone in this journal, a change, or one exact
    /// dispatch. A project qualifier names a unique registered label or slug.
    /// A dispatch selects only that span, even when its executor resumed.
    /// Series and milestone items keep every link to shared work. Only recorded
    /// links select work. Related series, routes, checkouts and shared sessions
    /// do not expand the selection.
    ///
    /// Each series item names its journal, series and item through its track.
    /// Changes and dispatches are unique by repository and local ID. Each
    /// dispatch carries every distinct binding, with no winner on conflict.
    /// Each change shows its recorded base and latest patchset revision.
    /// Dispatches show operator corrections separately from intent and
    /// binding. A foreign journal ruling stays unchecked.
    /// Journal revisions hash the replayed events of journals read for items
    /// and claims. Missing readings have no revision.
    ///
    /// Series blockers and additional milestone barriers are separate from
    /// ledger prerequisites and symmetric lands-with partners. Series and
    /// milestone scopes include dispatches naming their files, source files
    /// and linked changes. Dependency edges alone do not select assignments.
    /// Missing local selections and unreadable local ledgers fail the read.
    ///
    /// Ownership is advisory. A dispatch records no process liveness. Readings
    /// share an observation time for leases but are not an atomic workspace
    /// snapshot. Unavailable dependencies remain unknown with reasons.
    /// In default `--series` text output, integrated and closed changes collapse
    /// into one summary line (`--all` expands them; `--json` stays full).
    /// See `arc guide rules-runs`, `rules-claims`, `progress` and `milestones`.
    Coordinate(commands::coordinate::CoordinateArgs),

    /// Read milestones or record their waves, tracks, checkpoints, and closure
    Milestone(commands::milestone::MilestoneArgs),
    /// Cross-harness project and operator journals over plain Markdown.
    ///
    /// Events replay in append order; timestamps record observation time. Project reads
    /// also resolve from their journal directory; project writes name the checkout they
    /// need. --global works from any directory. Outside Git, `journal bind` creates
    /// a durable project. ARC_JOURNAL_DIR writes record no project binding.
    /// `journal questions` surfaces same-journal progress and milestone waits
    /// and groups `--handle` ballots into numbered slots; `journal answer`
    /// settles single questions or `--handle --batch` ballots and reports
    /// cleared waits with derived post-answer readiness.
    Journal {
        /// Target the operator journal at <ai-home>/arc/journals/global, from
        /// any directory. All journal kinds share this scope. With promote,
        /// the source is a project memory and the destination is global.
        #[arg(long, global = true)]
        global: bool,
        #[command(subcommand)]
        cmd: Option<journal::JournalCmd>,
    },
}

#[derive(Subcommand)]
enum ReplicaCmd {
    /// Reconcile retained provisional integration obligations with authoritative acceptance.
    Provisional {
        #[command(subcommand)]
        cmd: ReplicaProvisionalCmd,
    },
    /// Print this store's repository ID for an explicit pairing record
    ///
    /// Records no events; ledger reads do not require a parseable append policy.
    Id {
        /// Emit the machine-readable JSON view
        #[arg(long)]
        json: bool,
    },
    /// Start a logical project and hold its initial integration authority
    Init {
        /// Unique replica name within the logical project
        name: String,
    },
    /// Record a peer identity that can adopt the project by importing an export
    Pair {
        /// Unique name for the paired replica
        name: String,
        /// That replica's local repository ID from `arc replica id`
        #[arg(long = "repository-id")]
        repository_id: String,
    },
    /// Export this replica's known identity and authority events. source_replica_id
    /// identifies the exporter; event origins remain intact.
    ///
    /// Records no events; ledger reads do not require a parseable append policy.
    Export {
        /// Output file ('-' for stdout)
        #[arg(long)]
        output: String,
    },
    /// Import a pairing record or authority exchange from another replica.
    ///
    /// Imported IDs stay intact; local replica issuance shares the ledger's ID order across
    /// processes. Paired stores and enrolled receivers require --publisher and
    /// --received-sha256. Pairing grants membership, never publishing permission. Accepts
    /// arc-replica-bundle/3 and /2; absent model provenance stays absent
    Import {
        /// Input file ('-' for stdin)
        input: String,
        /// Publishing principal asserted by the authenticated receiving caller
        #[arg(long, requires = "received_sha256")]
        publisher: Option<String>,
        /// SHA256 of the exact received bytes, supplied by the receiving caller
        #[arg(long, requires = "publisher")]
        received_sha256: Option<String>,
        /// Validate and report without writing events or an import receipt
        #[arg(long)]
        dry_run: bool,
    },
    /// Export or import change closure bundles (distinct from replica pairing export/import).
    Bundle {
        #[command(subcommand)]
        cmd: Option<ReplicaBundleCmd>,
    },
    /// Prepare a delivered change on the paired integration authority (lead only).
    ///
    /// Canonical grouped form of `arc accept`; same admission, signing, gating,
    /// custody, dry-run, and JSON contract. See `arc accept --help` for full details.
    Accept(AcceptCliArgs),
    /// Show this store's replica, peers, and current authority
    ///
    /// Records no events; ledger reads do not require a parseable append policy.
    Status {
        /// Emit the machine-readable JSON view
        #[arg(long)]
        json: bool,
    },
    /// Offer authority or request and confirm its return
    Authority {
        #[command(subcommand)]
        cmd: ReplicaAuthorityCmd,
    },
}

#[derive(Subcommand)]
enum ReplicaBundleCmd {
    /// Export one change as a deterministic, versioned JSON bundle.
    ///
    /// Canonical grouped form of `arc export`; same closure, Git bundle, custody
    /// sidecar, dry-run, and JSON contract. See `arc export --help` for full details.
    Export(ExportCliArgs),
    /// Import arc-bundle/6 or /5 into this repository's local store.
    ///
    /// Canonical grouped form of `arc import`; same admission, provenance, custody,
    /// dry-run, and JSON contract. See `arc import --help` for full details.
    Import(ImportCliArgs),
}

#[derive(Subcommand)]
enum ReplicaProvisionalCmd {
    /// Resolve late delivery against this change's accepting integration.
    ///
    /// Requires current authority. Forge obligations require asserted integration with the
    /// exact external reference.
    Resolve {
        /// Change whose provisional delivery is being reconciled.
        change: String,
        /// Accepting change-integrated or integration-asserted event ID.
        #[arg(long)]
        integration: String,
        /// Obligation event IDs; omitted, resolve every matching outstanding obligation.
        #[arg(long)]
        provisional: Vec<String>,
        /// Reason for explicit reconciliation; never silently disposes of a refusal.
        #[arg(long)]
        because: String,
    },
}

#[derive(Subcommand)]
enum ReplicaAuthorityCmd {
    /// Relinquish authority and create an offer for a paired recipient
    Offer {
        /// Paired recipient's replica name
        #[arg(long)]
        to: String,
    },
    /// Request return of an active offer; authority stays blocked here
    Reclaim {
        /// Reason for requesting the recipient's confirmation
        #[arg(long)]
        because: String,
    },
    /// Relinquish an offered grant after importing its reclaim request
    ConfirmReturn,
}

#[derive(Subcommand)]
enum SlotsCmd {
    /// Show each slot: lease, the change holding it and that change's state,
    /// checkout HEAD, built revision and identity match, rank for the primary
    /// checkout's branch, and whether a command still runs in it. Tokens are
    /// shown for release and recovery. A declared pool not yet created is
    /// reported as such. JSON uses arc-slots/1. Records no events
    Status {
        /// Emit the machine-readable JSON view instead of text
        #[arg(long)]
        json: bool,
    },
    /// Free a slot whose holder is gone. Refuses an obsolete token, a lease
    /// whose change is still open (integrate or close it instead), a lease
    /// held by a pending landing attempt (`arc land --recover` frees it), a
    /// slot in use and a checkout with uncommitted or untracked work; leaves
    /// the checkout detached and records slot-released on a closed change
    Release {
        /// The slot: slot-NN, or its number
        slot: String,
        /// The lease's current token, as `arc slots status` shows it
        #[arg(long)]
        token: String,
    },
    /// Build stale free slots ahead of the changes that will lease them.
    ///
    /// Ranks the free slots as begin does and leases the best one not built
    /// at the target under this identity: a cold slot, even one whose HEAD is
    /// already there, or one built at another revision. Holding the slot's
    /// use lock exclusively throughout, it detaches the checkout at the
    /// target and runs [slots] warm there through the preparation and
    /// environment gates use, at the lowest CPU and I/O priority. A success
    /// that leaves the checkout reusable records the slot's built revision
    /// and frees it; a failure keeps the lease and prints the `arc slots
    /// recover` command. Warms one slot at a time. Refuses without [slots]
    /// warm. Records no events
    Warm {
        /// The commit or branch to build (default: the primary checkout's
        /// branch head)
        #[arg(long)]
        target: Option<String>,
        /// How many slots to warm, one after another
        #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..=32))]
        limit: u32,
    },
    /// Resume an interrupted lease phase. A begin whose change exists records
    /// the lease on it; one that opened no change is undone, deleting the
    /// branch it made only while it holds no commits. Detaching and releasing
    /// phases, leases of closed changes and warms finish their release.
    /// Takes exclusive slot use before lease or phase bookkeeping. An open
    /// change requires an owned, clean checkout holding its branch at its
    /// recorded worktree path, even when its lease event already exists.
    /// Refuses a busy slot, dirty or unowned checkout, an obsolete token and
    /// a lease held by a pending landing attempt, which `arc land --recover` ends
    Recover {
        /// The slot: slot-NN, or its number
        slot: String,
        /// The lease's current token, as `arc slots status` shows it
        #[arg(long)]
        token: String,
    },
}

#[derive(Subcommand)]
enum ForkCmd {
    /// Create the fork worktree and journal its marker
    ///
    /// The registered checkout must retain its allocated Git administrative
    /// directory after checkout hooks run. A changed identity refuses the
    /// marker and keeps all worktrees.
    /// Post-checkout receives Git's creation arguments (null old revision,
    /// HEAD, 1). Population or hook failure retains the branch and worktree
    /// and reports fork adoption and discard commands without recording a marker.
    Begin {
        /// Kebab-case slug naming the fork (and the fork/<slug> branch)
        slug: String,
        /// Branch to fork from; omitted, the current branch, or the
        /// repository's integration branch when standing on a fork
        #[arg(long)]
        from: Option<String>,
    },
    /// Journal a marker for a hand-made fork worktree
    Adopt {
        /// The fork slug: the name the fork is recorded and retired under
        slug: String,
        /// The branch this fork is; defaults to fork/<slug>, and an adopted
        /// fork keeps whatever name it has. An open change's branch is
        /// refused: a marker over it would make the change unintegrable
        #[arg(long)]
        branch: Option<String>,
        /// What the fork is for, recorded in the marker
        #[arg(long)]
        intent: Option<String>,
    },
    /// Record the fork's disposition and remove its worktree
    ///
    /// Failed removal leaves the branch and marker unchanged. Git may have
    /// dropped the registration. See `arc guide cleanup` for recovery.
    Retire {
        /// The fork slug
        slug: String,
        /// The disposition: merged, dropped, kept — with a word of why
        outcome: String,
        /// Keep the worktree on disk; the default removes it, the branch
        /// always stays
        #[arg(long)]
        keep_worktree: bool,
        /// Discard untracked work the removal refuses to destroy. The
        /// operator's decision, never arc's
        #[arg(long)]
        force: bool,
    },
    /// List every fork this repository knows about
    ///
    /// Unreadable change promotions are named with their errors on stderr; readable
    /// promotions remain in the output. JSON uses arc-forks/3; base_branch is null when no
    /// integration branch can be established. Text renders that missing base as unknown
    /// Records no events; ledger reads do not require a parseable append policy.
    List {
        /// Emit the machine-readable JSON view instead of text
        #[arg(long)]
        json: bool,
    },
    /// Who opened this fork, and how to reopen their session
    ///
    /// The marker records the harness, session, model, and actor that made
    /// the fork. A field the marker does not carry prints as absent, and a
    /// resume line appears only for a harness whose resume form is stable.
    /// Records no events; ledger reads do not require a parseable append policy.
    Thread {
        /// The fork slug — the part of the branch name after fork/
        slug: String,
    },
}

#[derive(Subcommand)]
enum InstructionsCmd {
    /// Git contribution trailers and commit provenance, with no arc state
    ///
    /// Records no events; ledger reads do not require a parseable append policy.
    Git {
        /// Report malformed role values, placeholder role values (a
        /// placeholder or session-id segment, or a person without an email),
        /// single-participant misuse (Planned-by whose participant is the sole
        /// Implemented-by, or Orchestrated-by with no Implemented-by from a
        /// different participant), and keys outside the convention in a commit
        /// message file ('-' for stdin); never rewrites it. Exits 1 on a
        /// malformed or placeholder role value; single-participant and
        /// unsupported issues are advisory. Agent harness, model and supplied
        /// effort segments must be nonempty
        #[arg(long, value_name = "FILE")]
        check: Option<String>,
    },
}

#[derive(Subcommand)]
enum RoundsCmd {
    /// Override the review-round limit for one open change without editing config files
    Limit {
        /// Open change whose review-round limit is updated
        change: String,
        /// New round limit: a positive integer (`3`, `4`, ...) or `unlimited`
        #[arg(value_name = "N|unlimited")]
        rounds: crate::model::ReviewRoundsArg,
        /// Optional reason recorded beside the override
        #[arg(long)]
        reason: Option<String>,
    },
    /// Import or inspect the repository's dated review capability registry
    Ladder {
        #[command(subcommand)]
        cmd: Option<ReviewLadderCmd>,
    },
    /// Record a lead's intent for one active review guard
    Guard(review_guards::Args),
    /// Record a review decision made outside the local ledger
    External {
        #[command(subcommand)]
        cmd: Option<ExternalCmd>,
    },
    /// Record a standalone review finding
    Finding {
        /// Change to act on. Omitted, it is inferred from the current branch,
        /// then from the worktree the command runs in
        change: Option<String>,
        /// One-sentence statement of the defect
        #[arg(long)]
        summary: String,
        #[command(flatten)]
        body: BodyOpts,
        /// Record it as blocking, so integration refuses until a disposition
        /// releases it: resolved, accepted-risk, obsolete, or deferred
        #[arg(long)]
        blocking: bool,
        /// Classify the finding (repeatable). Data-safety covers loss, leaks and actions under the wrong principal
        #[arg(long = "tag", value_enum)]
        tags: Vec<crate::model::FindingTag>,
        /// Severity of the recorded finding
        #[arg(long, value_enum, default_value = "major")]
        severity: Severity,
        /// Patchset the finding is against (defaults to the latest)
        #[arg(long)]
        patchset: Option<String>,
        /// Exact observed content used by this finding (repeatable OBS:GENERATION)
        #[arg(long)]
        forge_source: Vec<String>,
        #[command(flatten)]
        anchor: AnchorOpts,
    },
    /// Add a discussion comment
    Comment {
        /// Change to act on. Omitted, it is inferred from the current branch,
        /// then from the worktree the command runs in
        change: Option<String>,
        #[command(flatten)]
        body: BodyOpts,
        /// Patchset the comment is about (defaults to the latest)
        #[arg(long)]
        patchset: Option<String>,
        #[command(flatten)]
        anchor: AnchorOpts,
    },
    /// Reply to a comment or finding event
    #[command(allow_missing_positional = true)]
    Reply {
        /// Change to act on. Omitted, it is inferred from the current branch,
        /// then from the worktree the command runs in
        change: Option<String>,
        /// The comment or finding event being replied to
        event_id: String,
        #[command(flatten)]
        body: BodyOpts,
    },
    /// Record and list caller-declared review passes
    Pass {
        #[command(subcommand)]
        cmd: Option<PassCmd>,
    },
}

#[derive(Subcommand)]
enum ReviewLadderCmd {
    /// Validate a JSON or TOML ladder and store it in the current change.
    ///
    /// Refuses exclusive tops, duplicate ids or identities, invalid dated
    /// versions, empty effort sets, and corrections. Writes no other checkout;
    /// a symlinked `.arc` directory refuses before publication.
    Import {
        /// File with the `arc-review-ladder/1` shape
        file: PathBuf,
    },
    /// Print the target branch's accepted registry at its current head.
    ///
    /// `--change` selects a change's target, including a closed change's
    /// recorded integration destination.
    /// Otherwise the current change or repository default target is used.
    /// Uncommitted and candidate ladder files supply no accepted registry.
    /// Records no events.
    Show {
        /// Emit the registry in the shared `arc-review-ladder/1` JSON shape
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum PolicyCmd {
    /// Show effective policy, publishing enrollments, review trust, gate environment
    /// probes, and each declaring file.
    ///
    /// Replica grants are operator-only. Records no events; ledger reads do not require a
    /// parseable append policy.
    Show,
    /// Print the operator policy file path for this repository
    ///
    /// Records no events; ledger reads do not require a parseable append policy.
    Path,
    /// Replace the operator policy file with TOML from a file or stdin.
    ///
    /// Replacement shares the admission publication lock. Publishing principals and trusted
    /// review origins in [replica] are operator-only. Provisional preparation settings may
    /// also be declared by canonical project policy. Privileged roles require explicit
    /// actor allowlists. Style uses [defaults.change] and [defaults.integration];
    /// constraints use [integration] shapes and history. Malformed tables and invalid known
    /// keys refuse with file and key before writing.
    Write {
        /// Read TOML from a file ('-' for stdin)
        #[arg(long, required = true, value_name = "FILE")]
        body_file: String,
    },
}

#[derive(Subcommand)]
enum ReceiptCmd {
    /// Print an `arc-review-receipt/1` template with one item per change.
    ///
    /// Each item's `subject` pins what the reader is to read and what it had
    /// seen. A verdict item names the store, change, latest patchset, base,
    /// head and the `sha256:` digest of the patchset's brief; an audit item
    /// the store, change, integration closure event, integrated revision,
    /// source patchset and outstanding debts. Both carry the frontier: the
    /// change's verdict tips and every audit and external verdict, its open
    /// findings, and the tips of every finding's dispositions. The item's
    /// `key` hashes its kind, subject and the template's `issued_at`, so it
    /// is stable for this template. Reviewer fields and the verdict are left
    /// null for the reader to fill, as is optional `judged_at`. The reader
    /// echoes `<key>: <verdict>` in its reply to establish judgment time;
    /// otherwise `judged_at`, bounded by issuance and ingestion, supplies it.
    /// `vocabulary` names the severities a
    /// finding accepts under `findings[].severity`; `arc receipt --help` has
    /// the shape
    #[command(group(clap::ArgGroup::new("receipt_kind").args(["verdict", "audit"]).required(true)))]
    Template {
        /// Changes whose latest patchset a verdict item reads
        #[arg(long, num_args = 1.., value_name = "CHANGE")]
        verdict: Vec<String>,
        /// Integrated changes whose integrated revision an audit item reads
        #[arg(long, num_args = 1.., value_name = "CHANGE")]
        audit: Vec<String>,
    },
}

#[derive(Subcommand)]
enum ExternalCmd {
    /// Record an external verdict at the revision its decision covered.
    ///
    /// A rejection of the latest patchset closes the change as abandoned. An external
    /// approval never supersedes a local refusal
    Verdict {
        /// Change that received the external decision
        change: String,
        /// Decision made by the external reviewer or receiver
        #[arg(long, value_enum)]
        verdict: ExternalVerdict,
        /// Name supplied for who made the external decision
        #[arg(long = "decided-by", required = true)]
        decided_by: String,
        /// Opaque source reference such as a review URL
        #[arg(long, required = true)]
        reference: String,
        /// Commit revision the external decision covered
        #[arg(long, required = true)]
        revision: String,
        /// Findings batch for a changes-requested verdict: a path to a JSON
        /// array, or '-' for stdin, in the shape `arc review --help` states
        /// for `--findings-json`. A non-empty batch is refused with any other
        /// verdict
        #[arg(long = "findings-json")]
        findings_json: Option<String>,
    },
}

#[derive(Subcommand)]
enum AdmissionCmd {
    /// Safely cancel an owned waiting or running exclusive admission request
    ///
    /// Verifies the ownership capability token, owner project, and live process
    /// identity (PID start ticks and process-group leadership) at the point of
    /// action. Kills only the owned command process group and keeps the exclusive
    /// lock held until the last owned descendant exits.
    Cancel {
        /// Exclusive resource name
        name: String,
        /// Admission request ID to cancel
        request_id: String,
        /// Ownership capability token for the request
        #[arg(long)]
        token: String,
        /// Owner project path (defaults to the current repository when inside one)
        #[arg(long)]
        project: Option<String>,
        /// Optional cancellation reason recorded on the admission receipt
        #[arg(long)]
        reason: Option<String>,
        /// Wait until the cancelled holder and all owned descendants exit
        #[arg(long)]
        wait: bool,
        /// Emit arc-gate-admission/1 JSON
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum GatesCmd {
    /// Inspect active holders, queued waiters, and recent receipts for exclusive gate admission
    ///
    /// Strictly read-only when called without a subcommand: probes live lock and waiter state
    /// without acquiring or mutating admission queues. Pass NAME to inspect one named exclusive
    /// resource or omit it to list every resource in the active exclusive namespace. Use
    /// `arc gates admission cancel` to safely cancel an owned waiting or running request using
    /// its ownership token. JSON is `arc-gate-admission/1`.
    Admission {
        #[command(subcommand)]
        action: Option<AdmissionCmd>,
        /// Optional exclusive resource name (omitted: list all resources)
        name: Option<String>,
        /// Emit arc-gate-admission/1 JSON
        #[arg(long)]
        json: bool,
    },
    /// Preview or explicitly run a private diagnostic on a patchset's base and head
    ///
    /// Run with --preview first. Review both local commits, the destination
    /// declaration, commands, order and limits. Repeat the same selection with
    /// --execute TOKEN within five minutes. The token binds the displayed
    /// inputs. Each invocation authorizes one serial sequence without retries.
    /// Reads and previews never launch project commands. No verification,
    /// acceptance, approval or budget credit is recorded. Keep output private.
    ///
    /// The latest open local patchset must still match its branch. Its target
    /// must be the primary branch. Only an integration gate of its profile
    /// with matching committed declarations qualifies. Inputs are regular
    /// tracked files without Git administration, hooks, filters or overlays.
    /// Linux isolation requires bubblewrap, user and PID namespaces, prlimit
    /// and setpriv with Landlock. Each launch has read-only source and system
    /// tools, a fresh bounded /tmp, no network and a fixed environment.
    /// Source-bound preparation runs in private storage before each command.
    /// Persistent builds, external roots, selectors, commit gates and trailer
    /// inputs are unsupported. On refusal inspect the named inputs or run
    /// the printed selection manually in a suitable disposable environment.
    ///
    /// Default coverage is one command per side. --checks reads arc-checks/1
    /// from /tmp/checks.json when the declaration writes that file and emits
    /// only its digest line (see arc gates compare --help). The runner gets
    /// ARC_DIAGNOSTIC_TREE and must use private mode and one worker. Setup
    /// must be silent for this transport. For order controls
    /// select a standalone ./PATH libtest harness with --check. --after adds
    /// one same-process serial run per side. Only observed exact order counts.
    /// A different result suggests order sensitivity, never a cause.
    /// Side 0 is base, 1 is head. One launch includes setup, any preparation
    /// and one probe or command. The shortest of the remaining time, gate
    /// execution limit and preparation timeout applies to the whole launch.
    /// At most six launches each get 64 KiB combined output including framing,
    /// 8 MiB writable tmpfs, 64 processes per user and 512 MiB address space
    /// per process. Each source image holds up to 256 files and 16 MiB.
    /// Admission waits at most one second. Load over twice the logical cores
    /// or less than 32 MiB free in the cache stops dispatch. A missing probe
    /// leaves environment equivalence unknown. An isolated runner can still
    /// misreport its own checks. Timings are observations under these limits.
    /// A gate exit of 75 stops the sequence as not-admitted, even with
    /// --checks. Prior observations remain and the comparison is unresolved.
    /// Exit zero means a preview or all planned commands were observed,
    /// including test failures. Stops and incomplete evidence exit nonzero.
    Pair {
        /// Open local change with a current patchset
        change: String,
        /// Integration gate declared at the destination
        #[arg(long)]
        gate: String,
        /// Show the inputs and issue a short-lived execution token
        #[arg(long, required_unless_present = "execute", conflicts_with = "execute")]
        preview: bool,
        /// Run the reviewed plan once with its matching preview token
        #[arg(long, value_name = "TOKEN")]
        execute: Option<String>,
        /// Require the declared runner's private manifest
        #[arg(long, conflicts_with = "check")]
        checks: bool,
        /// Select an exact serial libtest name (repeat for a second name)
        #[arg(long, value_name = "UNIT_OR_CLI:NAME")]
        check: Vec<String>,
        /// Also run this exact predecessor before the check in one process
        #[arg(long, requires = "check", value_name = "NAME")]
        after: Option<String>,
        /// Total seconds including admission and preparation (1 to 60)
        #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u64).range(1..=60))]
        seconds: u64,
        /// Emit arc-gate-pair/1 JSON
        #[arg(long)]
        json: bool,
    },
    /// Compare two local verification receipts offline
    ///
    /// Supply BASE and HEAD as full CHANGE_ID:EVENT_ID references. Use a
    /// verification-run-started event for its whole selection or a terminal
    /// event for just that observation (see arc events). A full lowercase
    /// Git commit ID marks a requested revision with no selected evidence.
    /// Arc never chooses another attempt, checks out code, runs a probe or
    /// records evidence. Exit zero means the report was produced, including
    /// when coverage is incomplete or failures are present.
    ///
    /// Only clean direct observations with matching recorded inputs can
    /// suggest a new failure or recovery. Missing declaration or environment
    /// identity leaves a pair incomparable. Failures on both sides do not
    /// establish a common cause. Budgets are shown as recorded, independently
    /// of command results. See arc guide gates.
    ///
    /// Each optional check file is a private arc-checks/1 manifest (1 MiB,
    /// 512 checks, seven days). Prefix its path with the local producing
    /// store, run start and terminal event IDs separated by colons. The
    /// selected direct receipt must record exactly "arc-checks/1 HEX" and a
    /// newline, where HEX is the lowercase SHA-256 of the file. Capture must
    /// fall within the run on the tested tree. Only caller-owned regular
    /// files with no group or other access qualify. An absent or rejected
    /// file leaves check coverage unresolved. The report attributes explicit
    /// observations and withholds log content. A candidate needs matching
    /// inputs and selection. Scope excludes checks outside that selection.
    Compare {
        /// Baseline change and event, or a revision without evidence
        base: String,
        /// Head change and event, or a revision without evidence
        head: String,
        /// Supply baseline checks for one selected terminal
        #[arg(long, value_name = "STORE:RUN:EVENT:PATH")]
        base_checks: Option<String>,
        /// Supply head checks for one selected terminal
        #[arg(long, value_name = "STORE:RUN:EVENT:PATH")]
        head_checks: Option<String>,
        /// Emit arc-gate-comparison/1 JSON
        #[arg(long)]
        json: bool,
    },
    /// Record a patchset-bound budget increase; see arc guide gates
    Raise {
        /// Gate whose declared budget increases
        #[arg(required_unless_present = "total")]
        gate: Option<String>,
        /// Explicitly raise the integration total, alone or with the gate
        #[arg(long)]
        total: bool,
        /// What was tried before raising the budget
        #[arg(long)]
        reason: String,
    },
    /// Suspend budget judgement on this ledger for a bounded time
    ///
    /// While it is in force a passing run over its budget is accepted for
    /// integration and labelled with the suspension. A failing gate still
    /// fails, declaration errors still block and publication stays strict.
    /// It lasts at most 24h and never leaves this ledger. Without GATE it
    /// covers every gate. See arc guide gates.
    Suspend {
        /// How long from now, with ms, s, m or h units
        #[arg(
            long = "for",
            value_name = "DURATION",
            conflicts_with = "until",
            required_unless_present = "until"
        )]
        duration: Option<String>,
        /// The RFC 3339 instant it ends
        #[arg(long, value_name = "RFC3339")]
        until: Option<String>,
        /// Why budgets are set aside
        #[arg(long)]
        reason: String,
        /// Gates to cover; none covers every gate
        #[arg(value_name = "GATE")]
        gates: Vec<String>,
    },
    /// End every budget suspension in force on this ledger
    ///
    /// Judgement is strict again from the next reading. Open to any execution
    /// role (unlike `arc gates suspend`, which is lead-only). See `arc guide gates`.
    Resume,
    /// List every tracked path with its affected gates and paths nobody names
    ///
    /// Uses path-policy globs, inert exclusions and dangerous-path overrides.
    /// Reads one tracked inventory, with no per-path commands or ledger reads.
    Paths {
        /// Emit arc-gate-paths/1 JSON
        #[arg(long)]
        json: bool,
    },
    /// Write budgets with headroom from serial rounds; see `arc guide gates`
    ///
    /// Prints each gate's min, worst, spread and written budget, and names each
    /// publication-only gate it skipped. Operator policy is untouched and no
    /// verification evidence is recorded.
    Init {
        /// Number of measured rounds, greater than zero
        #[arg(long, default_value = "6", value_parser = clap::value_parser!(u32).range(1..))]
        runs: u32,
        /// Also measure and budget publication-only gates, outside the total
        #[arg(long)]
        publication: bool,
    },
    /// Show the newest over-budget run, cost kinds, checks and the order of work
    Over {
        /// Limit history to this change
        change: Option<String>,
        /// Inspect only this gate
        #[arg(long, value_name = "G")]
        gate: Option<String>,
    },
    /// Measure declared gates; accept a concurrent batch after five successful rounds
    ///
    /// Prints command wall and tree CPU time, instructions, other processes' CPU share,
    /// spread, and physical/logical host cores.
    /// Wall far above CPU indicates waiting inside the command; spread indicates load sensitivity.
    /// Execution and admission follow arc guide gates. Runs every gate unless --gate selects one.
    /// --concurrent follows arc guide gates-together and records local acceptance.
    /// Writes no ledger events or captured output files. Gate commands may write their
    /// own build outputs. Exits 1 if any run fails or is not measured.
    Measure {
        /// Measure the complete concurrent set five times and record host-local acceptance
        #[arg(long, conflicts_with = "gate")]
        concurrent: bool,
        /// Number of runs per gate; concurrent acceptance requires five
        #[arg(long, default_value = "5", value_parser = clap::value_parser!(u32).range(1..))]
        runs: u32,
        /// Measure only this declared gate
        #[arg(long, value_name = "G")]
        gate: Option<String>,
    },
}

#[derive(Subcommand)]
enum SandboxCmd {
    /// Copy this project (repository with its ledger, journal, registry
    /// entry, and configuration) into the prefix, so the copy answers
    /// `arc catchup` the way the source does
    ///
    /// Each workbench of the journal is made in the copy as its directory
    /// with arc's index, so its records and directories agree; its content,
    /// which arc never reads, stays in the source unless
    /// `--workbench-content` copies it, and the report says how much that is.
    /// A copied workbench keeps every link as the link it is. Every file a
    /// clone copies is readable by its owner alone until its content is in
    /// it, then takes exactly the source's mode and access ACL. A workbench in
    /// the copy without its content lists the size and staleness of what the
    /// copy holds. The cold archive is not copied. Versioned
    /// `arc-sandbox-clone/2`.
    Clone {
        /// Absolute prefix to build the sandbox under
        prefix: String,
        /// Copy each workbench's content too, not only its directory and index
        #[arg(long)]
        workbench_content: bool,
        /// Emit the report as structured JSON
        #[arg(long)]
        json: bool,
    },
    /// Report what a sandbox's ledger events, journal events, Git refs, and
    /// retained custody differ by from the project it was cloned from
    ///
    /// Compares referenced custody objects across both sides by presence and
    /// availability (`available`, `missing`, `unreadable`, `corrupt`) without
    /// revealing custody payload bytes. Versioned `arc-sandbox-diff/2`.
    /// Records no events; ledger reads do not require a parseable append policy.
    Diff {
        /// Prefix holding the sandbox
        prefix: String,
        /// Emit the report as structured JSON
        #[arg(long)]
        json: bool,
    },
    /// Remove a sandbox arc made, refusing any prefix that is not one
    Discard {
        /// Prefix holding the sandbox
        prefix: String,
    },
}

#[derive(Subcommand)]
enum HooksCmd {
    /// Install the arc hook scripts into this repository's hooks dir
    ///
    /// Both hooks are advisory and always exit 0. `post-commit` says when the
    /// commit staled an approval or landed on a closed change's branch;
    /// `prepare-commit-msg` appends an `Arc-Change: <change-id>` trailer on an
    /// open change's branch when the message lacks one. The hooks directory
    /// honours `core.hooksPath`
    Install {
        /// Replace a foreign hook, saving it as <hook>.pre-arc
        #[arg(long)]
        force: bool,
    },
    /// Remove arc-authored hook scripts (leaves foreign hooks untouched)
    Uninstall,
    /// Report which hooks are installed and whether arc manages them
    ///
    /// Records no events; ledger reads do not require a parseable append policy.
    Status,
}

#[derive(clap::Args)]
struct ForgeIngestCli {
    /// Change whose append-only ledger receives the read
    change: String,
    /// Pre-fetched provider PR JSON file ('-' for stdin)
    #[arg(long)]
    file: String,
    /// Input JSON flavor: auto (default), gh, github-rest, or mcp
    #[arg(long, value_enum, default_value = "auto")]
    format: forge_ingest::InputFormat,
    /// Provider name recorded in provider_identity (default: github)
    #[arg(long)]
    provider: Option<String>,
    /// Override or supply the forge host (e.g. github.com)
    #[arg(long)]
    host: Option<String>,
    /// Override or supply the repository as OWNER/REPO
    #[arg(long)]
    repo: Option<String>,
    /// Override or supply the pull request number
    #[arg(long)]
    pr: Option<u64>,
    /// Override or supply the canonical PR URL
    #[arg(long)]
    url: Option<String>,
    /// Override or supply the base repository (OWNER/REPO)
    #[arg(long = "base-repo")]
    base_repo: Option<String>,
    /// Override or supply the base branch ref
    #[arg(long = "base-ref")]
    base_ref: Option<String>,
    /// Override or supply the head repository (OWNER/REPO)
    #[arg(long = "head-repo")]
    head_repo: Option<String>,
    /// Override or supply the head branch ref
    #[arg(long = "head-ref")]
    head_ref: Option<String>,
    /// Override or supply the provider-observed head commit SHA
    #[arg(long = "head-sha")]
    head_sha: Option<String>,
    /// Override or supply the provider-observed base commit SHA
    #[arg(long = "base-sha")]
    base_sha: Option<String>,
    /// Optional supplemental JSON file of PR/issue comments
    #[arg(long = "comments-file")]
    comments_file: Option<String>,
    /// Optional supplemental JSON file of PR reviews
    #[arg(long = "reviews-file")]
    reviews_file: Option<String>,
    /// Optional supplemental JSON file of check runs or commit statuses
    #[arg(long = "checks-file")]
    checks_file: Option<String>,
    /// Mark a collection as truncated/incomplete (repeatable: comments, reviews, checks, pull-request)
    #[arg(long = "truncated", value_name = "COLLECTION")]
    truncated: Vec<String>,
    /// Explicit read_id (defaults to a fresh unique read-<ulid>)
    #[arg(long = "read-id")]
    read_id: Option<String>,
    /// Explicit RFC 3339 read_at acquisition timestamp (defaults to now UTC)
    #[arg(long = "read-at")]
    read_at: Option<String>,
    /// Override the adapter label recorded in the observation
    #[arg(long)]
    adapter: Option<String>,
    /// Also write the built arc-forge-observation/1 JSON manifest to FILE
    #[arg(long = "out-manifest", value_name = "FILE")]
    out_manifest: Option<PathBuf>,
    /// Also write materialized sha256/<digest> custody files into DIR
    #[arg(long = "out-custody-dir", value_name = "DIR")]
    out_custody_dir: Option<PathBuf>,
    /// Build and validate the observation (and optional outputs) without writing to the ledger
    #[arg(long = "dry-run")]
    dry_run: bool,
    /// Emit arc-forge-receipt/1 (or with --dry-run, the arc-forge-observation/1 manifest)
    #[arg(long)]
    json: bool,
}

#[derive(Subcommand)]
enum ForgeCmd {
    /// Reconstruct recorded forge content offline.
    ///
    /// Observation selection freezes forge content; local rewrite resolution and custody
    /// availability are current reads. Includes typed deliveries, disclosure selections,
    /// exact source/byte availability and candidate/manual acceptance relationships. Local
    /// integration and provider lifecycle are independent; closed means closed-unmerged.
    /// Coalesced event aliases remain exact sources; conflicting reads are labelled. This
    /// command records nothing and never contacts a provider.
    Show {
        /// Change whose recorded forge content is reconstructed
        #[arg(conflicts_with_all = ["provider", "host", "repo", "pr"])]
        change: Option<String>,
        /// Recorded provider identifier
        #[arg(long, requires_all = ["host", "repo", "pr"])]
        provider: Option<String>,
        /// Recorded forge host
        #[arg(long, requires_all = ["provider", "repo", "pr"])]
        host: Option<String>,
        /// Recorded repository as OWNER/REPO
        #[arg(long, requires_all = ["provider", "host", "pr"])]
        repo: Option<String>,
        /// Recorded positive pull request number
        #[arg(long, requires_all = ["provider", "host", "repo"])]
        pr: Option<u64>,
        /// Include every observation through the selected read
        #[arg(long)]
        history: bool,
        /// Exact observation event or read ID; exposes historical acquisition freshness.
        /// A provider lookup applies it to the changes that hold the read, shows the
        /// others without it, and refuses only when none holds it
        #[arg(long)]
        observation: Option<String>,
        /// Emit exact custody bytes to stdout, metadata to stderr. JSON uses
        /// base64; unavailable bytes are null, never an invented empty body
        #[arg(long)]
        body: Option<String>,
        /// Emit arc-forge-view/1
        #[arg(long)]
        json: bool,
    },
    /// Admit an adapter arc-forge-observation/1 file, including failed or truncated reads.
    ///
    /// Records references only, never fetches bytes or changes readiness. Retries of
    /// identical read IDs return the receipt. Generations use stable provider/PR/item
    /// identity across retargeting; repository/ref and URL snapshots retain the values from
    /// each read. Admission refuses invalid input. Import judges a received read against
    /// the reads before it and a received projection against the read, link and declaration
    /// it was recorded with, never against the state merged history makes current. Replay
    /// coalesces identical replica reads, retains conflicts and invalid facts with
    /// diagnostics, and quarantines their projections; it never refuses a stored fact on
    /// validation alone. --custody-dir copies adapter-materialized bytes into the ledger's
    /// custody: for each reference the document names, the file at DIR/sha256/<digest>
    /// (digest in lowercase hex), if the adapter supplied one. Each file must be a regular
    /// file inside DIR with exactly the reference's length and sha256; a symlink leaving
    /// DIR, a non-regular file or a mismatch refuses before any event or file is written.
    /// Files the document does not reference are never read, and a reference with no file
    /// stays unavailable. Arc resolves no provider handle. The receipt reads each reference
    /// as available, unavailable (no bytes held) or corrupt (held bytes fail length or
    /// sha256), and says which generation or response it supports; absent bytes are never
    /// read as empty. A retry of an already recorded read with --custody-dir publishes
    /// bytes that are missing or damaged. Custody never follows a symlink: a ledger
    /// `custody/` or `custody/sha256` that is one refuses the write.
    Observe {
        /// Change whose append-only ledger receives the read
        #[arg(required_unless_present = "example", conflicts_with = "example")]
        change: Option<String>,
        /// Local arc-forge-observation/1 JSON document
        #[arg(long, required_unless_present = "example", conflicts_with = "example")]
        file: Option<String>,
        /// Directory of adapter-materialized files at sha256/<digest>
        #[arg(long, value_name = "DIR", conflicts_with = "example")]
        custody_dir: Option<String>,
        /// Print a minimal valid arc-forge-observation/1 JSON document and exit without writing
        #[arg(long, conflicts_with_all = ["change", "file", "custody_dir", "json"])]
        example: bool,
        /// Emit arc-forge-receipt/1 metadata without response bodies
        #[arg(long, conflicts_with = "example")]
        json: bool,
    },
    /// Convert pre-fetched provider PR JSON into an admitted observation and custody bytes offline.
    ///
    /// Never contacts a provider. Reads pre-fetched JSON (`gh pr view --json`, GitHub REST API,
    /// or MCP `pull_request_read` output), hashes raw responses and normalized item bodies into
    /// ledger custody, reuses unchanged item generations from prior reads, and chains
    /// `previous_observation` from the change's latest usable admitted observation.
    Ingest(Box<ForgeIngestCli>),
    /// Declare the explicit projection tuple and policy for a change.
    ///
    /// Reads no provider and records no acquisition or retained content.
    Declare {
        /// Change the projection is declared for
        change: String,
        /// Forge host the pull request will live on (e.g. github.com)
        #[arg(long)]
        host: String,
        /// Repository the pull request merges into, as owner/name
        #[arg(long = "base-repo")]
        base_repo: String,
        /// Branch the pull request merges into
        #[arg(long = "base-ref")]
        base_ref: String,
        /// Repository the pull request is opened from, as owner/name
        #[arg(long = "head-repo")]
        head_repo: String,
        /// Branch the pull request is opened from
        #[arg(long = "head-ref")]
        head_ref: String,
        /// same-repository-only (default) | allowed-base-repo=<owner/name>
        #[arg(long, default_value = "same-repository-only")]
        policy: String,
    },
    /// Record the provider-observed PR tuple (validated, fail-closed).
    ///
    /// Observed SHAs are preserved; local rewrite successors are separate views. The source
    /// observation's provider/native PR identity is retained so a replacement native PR
    /// cannot inherit checks or lifecycle by URL or number.
    Link {
        /// Usable recorded observation event or read ID; explicit flags must agree.
        /// Conflicting and invalid observations are refused as projection sources.
        /// Without it, values are unretained assertions with unknown read time.
        #[arg(long)]
        observation: Option<String>,
        /// Emit an arc-forge-receipt/1 document
        #[arg(long)]
        json: bool,
        /// Change the pull request was opened for
        change: String,
        /// Pull request number as the forge assigned it
        #[arg(long, required_unless_present = "observation")]
        pr: Option<u64>,
        /// Canonical URL of the pull request
        #[arg(long, required_unless_present = "observation")]
        url: Option<String>,
        /// Repository it merges into, as observed, in owner/name form
        #[arg(long = "base-repo", required_unless_present = "observation")]
        base_repo: Option<String>,
        /// Branch it merges into, as observed
        #[arg(long = "base-ref", required_unless_present = "observation")]
        base_ref: Option<String>,
        /// Repository it was opened from, as observed, in owner/name form
        #[arg(long = "head-repo", required_unless_present = "observation")]
        head_repo: Option<String>,
        /// Branch it was opened from, as observed
        #[arg(long = "head-ref", required_unless_present = "observation")]
        head_ref: Option<String>,
        /// Exact commit at the pull request head when it was read
        #[arg(long = "head-sha", required_unless_present = "observation")]
        head_sha: Option<String>,
    },
    /// Record the provider-observed hosted-check rollup at an exact PR head.
    ///
    /// The rollup binds to the current link, which retains its observation's
    /// provider/native PR identity; matching numbers or URLs do not bind a replacement
    /// native PR. Import order never rebinds it; ambiguous legacy bindings remain unknown.
    /// Applicability compares the raw head to the patchset's approval anchor. Content and
    /// trailer rewrite successors require a fresh snapshot.
    Checks {
        /// Usable recorded observation event or read ID; explicit flags must agree.
        /// Conflicting and invalid observations are refused as projection sources.
        /// Without it, values are unretained assertions with unknown read time.
        #[arg(long)]
        observation: Option<String>,
        /// Emit an arc-forge-receipt/1 document
        #[arg(long)]
        json: bool,
        /// Change whose hosted checks were read
        change: String,
        /// Exact commit the rollup was read at
        #[arg(long = "pr-head", required_unless_present = "observation")]
        pr_head: Option<String>,
        /// The rollup the forge reported
        #[arg(long, value_enum, required_unless_present = "observation")]
        state: Option<forge::ForgeCheckState>,
        /// Current forge-link event the checks were read at
        #[arg(long)]
        link: Option<String>,
        /// Free-text detail for a legacy assertion. Typed reads retain raw
        /// prose through content references and refuse an unbound detail.
        #[arg(long)]
        detail: Option<String>,
    },
    /// Record the provider-observed PR lifecycle state.
    ///
    /// Local integration is independent of provider closure: closed means closed-unmerged;
    /// merged requires an observed merge SHA. Neither grants a local verdict or approval.
    /// The head is the current link's observed head, never its local successor.
    /// Applicability requires its stable provider/native PR identity; matching display
    /// URLs, numbers or refs do not identify a replacement native PR. Unbound older facts
    /// need a prior link from their recording repository and an unambiguous link history to
    /// describe the current PR.
    PrState {
        /// Usable recorded observation event or read ID; explicit flags must agree.
        /// Conflicting and invalid observations are refused as projection sources.
        /// Without it, values are unretained assertions with unknown read time.
        #[arg(long)]
        observation: Option<String>,
        /// Emit an arc-forge-receipt/1 document
        #[arg(long)]
        json: bool,
        /// Change whose pull request state was read
        change: String,
        /// The lifecycle state the forge reported
        #[arg(long, value_enum, required_unless_present = "observation")]
        state: Option<forge::ForgePrState>,
        /// Provider-reported merge SHA; required when state is merged
        #[arg(long = "merge-sha")]
        merge_sha: Option<String>,
        /// The forge-link event this state was read at (defaults to the
        /// current link); the head is taken from that link's provider observation
        #[arg(long)]
        link: Option<String>,
    },
}

#[derive(Subcommand)]
enum HistoryCmd {
    /// Withdraw a recorded history-rewritten map by event ID; other event types are
    /// refused.
    ///
    /// Ref moves are not undone and retention refs are kept; output names recorded moves
    /// and retention refs, or says when the map has no ref-move information. Withdrawals
    /// travel with maps in bundles. Each needs its own rewrite permission on the receiver
    /// to cancel a map, including one already held. A falsification
    /// reference storing a rewritten failure revision, or a receipt after integration naming
    /// the integrated commit's successor, that only a withdrawn map carried is set aside:
    /// the change stays readable, `show` reports it under `Set aside` (`set_aside` in
    /// `--json`), `doctor` lists it as the advice `set-aside-reference`, and it counts for
    /// nothing. Re-record the actual map with history rewrite to restore it
    Withdraw {
        /// Exact repository event ID of the history-rewritten map
        event_id: String,
        /// Why this map must not participate in revision resolution
        #[arg(long)]
        reason: String,
    },
    /// Record a rewrite performed elsewhere, or run `sign`/`trailers` rewrites.
    ///
    /// Pass `--map` and `--reason` to record an external rewrite map (moves no
    /// refs; holds cited commits under `refs/arc/retained/`). Run `sign` or
    /// `trailers` to recreate commits using the same contract as `arc rewrite`.
    #[command(args_conflicts_with_subcommands = true, subcommand_negates_reqs = true)]
    Rewrite {
        /// Commit map (`<old> <new>` per line, as git filter-repo writes), or
        /// '-' for stdin. An old revision may abbreviate a cited SHA-1 or
        /// SHA-256 commit from seven characters up to its full width, in
        /// either letter case; the map is recorded in lowercase and retention
        /// holds the full cited commit
        #[arg(long, required = true)]
        map: Option<String>,
        /// Why the history was rewritten
        #[arg(long, required = true)]
        reason: Option<String>,
        /// What performed the rewrite
        #[arg(long)]
        tool: Option<String>,
        #[command(subcommand)]
        cmd: Option<RewriteCmd>,
    },
    /// Follow a revision through active admitted rewrites.
    ///
    /// Each map and withdrawal needs rewrite permission. Excluded events along the
    /// path are identified on stderr. Exits 2 for no active admitted move and 3 for
    /// a dropped revision. Raw records remain available in `arc events --repository`.
    /// Records no events. See `arc guide rewrites-evidence`.
    Resolve {
        /// A revision a rewrite may have moved; the surviving one is printed
        revision: String,
    },
}

#[derive(Subcommand)]
enum RewriteCmd {
    /// Recreate every commit from --from to the branch head so it is signed by
    /// one key, moving the refs and recording the map
    ///
    /// Map validation and append policy precede ref movement. Every moved ref
    /// is named. A recording failure with no published event restores this
    /// attempt's ref moves and retains its intent for retry. Published or
    /// uncertain events retain the intent and applied refs for recovery.
    ///
    /// A commit that any recorded verdict or audit read, that a patchset
    /// recorded as its head, or that a checkpoint names stays reachable: each
    /// one the map replaces is held by
    /// `refs/arc/retained/<change>/<subject>/<commit>` (the subject is the
    /// patchset, or the event that recorded the verdict or the checkpoint; a
    /// checkpoint's `<change>` is `repository`), created in
    /// the transaction that moves the refs, restored with them on a failed
    /// recording, and named by the event's `retained` map. The keep pin moves
    /// to the successor; a retention ref never moves. --dry-run lists them
    Sign {
        /// The key to sign with; Git's configured signing key by default
        #[arg(long)]
        key: Option<String>,
        /// Oldest commit to recreate; the named commit itself is rewritten.
        /// Defaults to the oldest not signed by the key in target..head on a
        /// tracked change branch, or in
        /// the whole history outside a change. An explicit range includes
        /// merged ancestry beyond this commit's parents, including target
        /// history; refusal advice retains the default or explicit selection
        #[arg(long)]
        from: Option<String>,
        /// Permit recreating commits reachable from the target or another
        /// local or remote-tracking branch. Permission never widens the default
        /// target..head range; use --from to name an inclusive shared range.
        /// A remote-tracking ref is its own work only when its fetch source,
        /// read from `remote.<name>.fetch`, is a branch with this branch's
        /// name, or an unambiguous proven namespaced branch mapping for a
        /// non-protected branch (such as `+refs/heads/agent/*:refs/remotes/<r>/*`
        /// or `+refs/heads/agent/*:refs/heads/*`); unproven refs, ambiguous
        /// mappings, unrelated branches, and target refs stay protected.
        /// Every fetch source must name this branch, including for a
        /// configured upstream. Shared commits are refused without
        /// permission before any moves, including --dry-run
        #[arg(long)]
        include_shared: bool,
        /// For a fresh rewrite, check map consistency and append policy,
        /// print the map, every ref it would move and every commit it would
        /// retain, then stop
        #[arg(long = "dry-run")]
        dry_run: bool,
        /// Recreate the commits without signing them, for a repository with no
        /// signing key
        #[arg(long = "no-sign", conflicts_with = "key")]
        no_sign: bool,
        /// Recreate each annotated tag whose target was rewritten on the
        /// commit that replaced it, carrying its message, tagger and date, and
        /// signing it with the key the commits are signed with; --no-sign
        /// leaves it unsigned
        #[arg(long)]
        retag: bool,
    },
    /// Edit the trailers of every commit message from --from to the branch
    /// head, recreating only the commits that change and what sits on them
    ///
    /// --drop and --append apply to every commit in the range; --edits
    /// replaces or drops one exact trailer line of one named commit, which is
    /// how a placeholder line is corrected without touching the valid lines
    /// under the same key. A recreated commit keeps its tree, author,
    /// committer and both dates, and is signed with --key unless --no-sign.
    ///
    /// Appending complete Planned-by, Implemented-by, Reviewed-by or
    /// Orchestrated-by entries, and nothing else, keeps earlier approvals and
    /// waivers; see `arc guide rewrites-evidence`. Any other message edit
    /// leaves them stale. Run `arc snapshot` followed by a verdict on the
    /// fresh patchset, or `arc review --snapshot`, to re-approve the rewritten
    /// head. A rewrite grants no approval.
    /// Map validation and append policy precede ref movement. Every moved ref
    /// is named. A recording failure with no published event restores this
    /// attempt's ref moves and retains its intent for retry. Published or
    /// uncertain events retain the intent and applied refs for recovery.
    ///
    /// A commit that any recorded verdict or audit read, that a patchset
    /// recorded as its head, or that a checkpoint names stays reachable: each
    /// one the map replaces is held by
    /// `refs/arc/retained/<change>/<subject>/<commit>` (the subject is the
    /// patchset, or the event that recorded the verdict or the checkpoint; a
    /// checkpoint's `<change>` is `repository`), created in
    /// the transaction that moves the refs, restored with them on a failed
    /// recording, and named by the event's `retained` map. The keep pin moves
    /// to the successor; a retention ref never moves. --dry-run lists them
    Trailers {
        /// Replace or drop one exact trailer line of one named commit, from
        /// FILE in `arc-trailer-edits/1`; repeat for more than one file. A
        /// file's lines are `<full commit sha>`, `replace` or `drop`, the
        /// exact old trailer line and the new trailer line (empty for a drop),
        /// separated by tabs; blank lines and `#` comments are skipped, and a
        /// comment naming another `arc-trailer-edits` version refuses. A field
        /// beginning with a double quote is a JSON string: \t encodes a tab,
        /// \" a quote and \\ a backslash; unquoted fields keep literal backslashes.
        /// Quoted fields contain no carriage return or newline; malformed
        /// quoted fields refuse with the file and line. An edit
        /// applies only to its commit, which has to be in the --from range,
        /// and only to a trailer line of that commit's trailer block whose
        /// trimmed text equals the old line; the old line occurs there exactly
        /// once. `replace` puts the new line in the old one's place and `drop`
        /// removes the old line. A new line on Planned-by, Implemented-by,
        /// Reviewed-by or Orchestrated-by has to be a fresh coordinate, and on
        /// Assisted-by so does its value without a trailing `(role)`.
        /// Models equal to the invoking session refuse, including non-UUID ids.
        /// Agent harness, model and supplied effort segments must be nonempty.
        /// Any violation refuses before any commit is recreated, --dry-run
        /// included, naming the file and line. Combined with --drop and
        /// --append, edits apply first, then --drop, then --append; the edits
        /// read each commit's trailer block as the commit carries it
        #[arg(long = "edits", value_name = "FILE", required_unless_present_any = ["drop", "append", "sync"])]
        edits: Vec<PathBuf>,
        /// Remove every trailer with this key, matched without case; repeat
        /// for more than one
        #[arg(
            long = "drop",
            value_name = "KEY",
            required_unless_present_any = ["append", "edits", "sync"]
        )]
        drop: Vec<String>,
        /// Add this `Key: value` line to the trailer block where it is not
        /// already there; repeat for more than one. A Planned-by,
        /// Implemented-by, Reviewed-by or Orchestrated-by value, or an
        /// Assisted-by value without its trailing `(role)`, that is no
        /// fresh coordinate (malformed, carrying a placeholder or a session
        /// id, or a person without an email) refuses before any commit is
        /// recreated, --dry-run included.
        /// A model equal to the invoking session refuses, including a non-UUID id.
        /// Agent harness, model and supplied effort segments must be nonempty.
        #[arg(
            long,
            value_name = "LINE",
            required_unless_present_any = ["drop", "edits", "sync"]
        )]
        append: Vec<String>,
        /// Compute the open change's projected contribution trailers and append
        /// any missing lines across target..head via the role-addition rewrite
        /// pipeline. Mutually exclusive with --edits and --drop; --from is
        /// optional and defaults to the first commit in target..head
        #[arg(long, conflicts_with_all = ["edits", "drop"])]
        sync: bool,
        /// Oldest commit whose trailers are edited; the named commit itself
        /// is edited and rewritten when its message or ancestry changes.
        /// The range includes merged ancestry beyond this commit's parents,
        /// including target history. Refusals name protected target commits
        /// and affected refs. Required unless --sync is given
        #[arg(long, required_unless_present = "sync")]
        from: Option<String>,
        /// Permit recreating commits reachable from the target or another
        /// local or remote-tracking branch. A remote-tracking ref is its own
        /// work only when its fetch source, read from `remote.<name>.fetch`,
        /// is a branch with this branch's name, or an unambiguous proven
        /// namespaced branch mapping for a non-protected branch (such as
        /// `+refs/heads/agent/*:refs/remotes/<r>/*` or
        /// `+refs/heads/agent/*:refs/heads/*`); unproven refs, ambiguous
        /// mappings, unrelated branches, and target refs stay protected. Every
        /// fetch source must name this branch, including for a configured
        /// upstream.
        /// Without permission shared commits are refused before any ref moves,
        /// including --dry-run; unchanged commits are left alone. Permission
        /// never changes the inclusive range named by --from
        #[arg(long)]
        include_shared: bool,
        /// The key to sign a recreated commit with; Git's configured signing
        /// key by default
        #[arg(long)]
        key: Option<String>,
        /// For a fresh rewrite, check map consistency and append policy,
        /// print each edit as `<short sha> <action> <old line> -> <new line>`,
        /// the map, every ref it would move and every commit it would
        /// retain, then stop
        #[arg(long = "dry-run")]
        dry_run: bool,
        /// Recreate the edited commits without signing them, for a repository
        /// with no signing key
        #[arg(long = "no-sign", conflicts_with = "key")]
        no_sign: bool,
        /// Recreate each annotated tag whose target was rewritten on the
        /// commit that replaced it, carrying its message, tagger and date, and
        /// signing it with the key the commits are signed with; --no-sign
        /// leaves it unsigned
        #[arg(long)]
        retag: bool,
    },
}

#[derive(Subcommand)]
enum CandidateCmd {
    /// Register a candidate: a tree answering one version of a change's
    /// brief, with who produced it and where it came from.
    ///
    /// Records `candidate-registered` as a repository event and pins the tree
    /// at `refs/arc/candidate/<id>`. Registering opens no change and creates
    /// no patchset. Prints `candidate: <id>`. Two registrations of one tree
    /// are two candidates that share storage and nothing else.
    ///
    /// Refused, naming the rule and writing nothing: `duplicate-candidate`
    /// for an id already registered; `no-producers` with no --producer;
    /// `unknown-tree` for a tree or commit the object store does not hold;
    /// `unknown-brief` for a reference that resolves to no recorded brief;
    /// `unknown-parent` or `unknown-adopted` for an id not registered;
    /// `parent-other-contract` for a parent answering another change or
    /// brief version; `adoption-drops-producer`, naming them, when the
    /// producers omit anyone along the adopted registration's parent chain;
    /// `unknown-episode` for a claim not recorded on the brief's change.
    ///
    /// --evidence-file also records `candidate-evidence-received` right after
    /// the registration and prints `received evidence: <event> (external)`:
    /// an `arc-received-evidence/1` document of what an external execution
    /// reports, written once. It carries the private run handle, the packet
    /// or brief reference, the source, tested and report heads (each a full
    /// commit and tree), provenance entries, receipt references, commands with
    /// reported results, the environment, the head the results apply to, and
    /// `omissions`. A provenance entry is one role (producer, collector or
    /// reviewer) with the native producer and the model, each with its source
    /// coordinates, and the forge account, review sender, Git author and Git
    /// committer as fields of their own; none stands in for another, and two
    /// roles behind one account are two entries. A coordinate or identity is a
    /// value or is left out: a placeholder is refused anywhere in a provenance
    /// entry or the environment identity, and a session id as a model, effort
    /// or source coordinate. A receipt is a
    /// RetainedContentRef (provider, handle, sha256, byte_length, media_type,
    /// capture); it is a claim about bytes until custody holds them.
    /// `omissions` is required: provenance, receipts, commands and
    /// environment each appear in it exactly when empty.
    ///
    /// Received evidence is the sender's claim and never an evaluation: it
    /// records no `candidate-verified` or `verification-recorded` event, and
    /// `select` reads none of it as a gate result. Candidate producers,
    /// patchset contributors and --on-behalf-of keep their roles. --custody-dir
    /// copies each receipt's file from `DIR/sha256/<digest>` into custody once
    /// every one has the recorded length and sha256. Also refused, writing
    /// nothing: `malformed-evidence` for a document that breaks its schema or
    /// contradicts itself (one commit with two trees, a result against its exit
    /// code, an empty section not named in `omissions`); `evidence-tree-mismatch`
    /// for a held commit whose tree differs; `evidence-head-type` for a held
    /// raw tag, blob or tree used as a head. Absent heads remain external claims.
    /// Import applies the same checks before publication to each evidence event
    /// the bundle adds, and the refusal names that event. Evidence already held
    /// is not re-judged: a head that arrives later with another tree shows as
    /// `diagnostics` in `candidate show` and as `held-evidence-mismatch` advice
    /// in `arc doctor`, and blocks no import. Held original commits
    /// have retention refs across rewrites and garbage collection.
    /// A --custody-dir file that fails verification refuses before publication.
    /// With --id and --evidence-file, a retry can finish the original request
    /// only when the active registration's fields, declarant and immutable
    /// requested_evidence_sha256 match. The digest covers the typed evidence
    /// document serialized as JSON with sorted object keys. A registration
    /// without evidence, including an older record without this optional intent,
    /// establishes no retry request (`evidence-not-requested`). Old records and
    /// their evidence remain readable and importable. Held evidence must match
    /// exactly; each fact is recorded at most once. An evidence publication
    /// failure names the durable registration event.
    Register {
        /// The content: a tree, or a commit, which is recorded as its tree
        #[arg(long)]
        tree: String,
        /// The contract answered, `<change>[@<brief-event>]`; the latest
        /// brief version when no event is named. Recorded with a `sha256:`
        /// digest of the brief body
        #[arg(long)]
        brief: String,
        /// Who produced the content, repeated for each; at least one
        #[arg(long = "producer")]
        producers: Vec<String>,
        /// A registration this one continues, such as the candidate a repair
        /// repairs; it must answer the same brief version. Repeatable
        #[arg(long = "parent")]
        parents: Vec<String>,
        /// A registration whose content this one carries into its own
        /// contract; the producers must include every producer along its
        /// parent chain. Repeatable
        #[arg(long = "adopts")]
        adopts: Vec<String>,
        /// A claim id recorded on the brief's change that the work ran
        /// under. Repeatable
        #[arg(long = "episode")]
        episodes: Vec<String>,
        /// The candidate id; generated from the change's slug when omitted
        #[arg(long)]
        id: Option<String>,
        /// An `arc-received-evidence/1` document: what an external execution
        /// reports of the candidate, recorded as the sender's claim beside the
        /// registration
        #[arg(long = "evidence-file", value_name = "FILE")]
        evidence_file: Option<String>,
        /// Adapter-materialized receipt files for --evidence-file, at
        /// `DIR/sha256/<digest>`, verified before anything is recorded and
        /// copied into custody
        #[arg(long = "custody-dir", value_name = "DIR", requires = "evidence_file")]
        custody_dir: Option<String>,
    },
    /// Show one candidate: tree, contract, producers, parents, adoptions, episodes,
    /// judgements, retirement, whether its pin holds the tree, evaluations, selections
    /// naming it (promoted, superseded, or not promoted), promotion refs no
    /// `candidate-promoted` event records, and every registration sharing its tree.
    ///
    /// Evidence received from an external execution is `received_evidence` with `origin:
    /// external`: each head as reported beside `resolved_commit`, the commit's resolution
    /// through admitted rewrites (itself, its successor, or null when dropped);
    /// `tested_tree_is_registered_tree`; provenance by role; each receipt with its custody
    /// availability (available, unavailable or corrupt); commands, environment,
    /// applicability and omissions; and `diagnostics`, the heads whose commit is held here
    /// with another tree or as another kind of object (code, role, commit, detail). It is
    /// null without evidence, and none of it is an evaluation. `--json` emits
    /// `arc-candidate/1` Records no events; ledger reads do not require a parseable append
    /// policy.
    Show {
        /// Candidate id
        id: String,
        /// Emit `arc-candidate/1` instead of text
        #[arg(long)]
        json: bool,
    },
    /// List registrations as `show` renders them, received evidence included and labelled
    /// external, grouping every tree more than one registration names under `shared_trees`.
    ///
    /// `--json` emits `arc-candidate/1` Records no events; ledger reads do not require a
    /// parseable append policy.
    List {
        /// Only candidates answering this change's brief
        #[arg(long)]
        brief: Option<String>,
        /// Emit `arc-candidate/1` instead of text
        #[arg(long)]
        json: bool,
    },
    /// Record a judgement of a candidate by its declarant: rejected, or superseded by
    /// another registration.
    ///
    /// A judgement changes no registration and selects nothing; `unknown-candidate` refuses
    /// an id not registered
    #[command(group(clap::ArgGroup::new("judgement").required(true).args(["rejected", "superseded_by"])))]
    Judge {
        /// Candidate id
        id: String,
        /// A considered alternative not taken
        #[arg(long)]
        rejected: bool,
        /// The registration that answers in this one's place
        #[arg(long = "superseded-by")]
        superseded_by: Option<String>,
        /// Why
        #[arg(long, required = true)]
        reason: String,
    },
    /// Delete `refs/arc/candidate/<id>` and record `candidate-retired`, only when no root
    /// reaches the candidate.
    ///
    /// Roots are selections and promotions, and a root reaches what its candidate's parents
    /// and adoptions carry; when one does, exit 1 naming it, writing nothing. The
    /// registration stands. Retiring a retired candidate says so and exits 0. arc never
    /// retires a candidate on its own Reusing its evaluation supplies no pin root: an
    /// otherwise-unrooted supplier may retire while its registration, evaluation and basis
    /// remain evidence. Its evaluation can still answer later selections under the reuse
    /// policy; the chosen registration pins the evaluated tree.
    Retire {
        /// Candidate id
        id: String,
    },
    /// Evaluate a candidate: run the required gates of its brief's change,
    /// as that change's target declares them, against the candidate's tree.
    ///
    /// The tree is checked out in a scratch worktree, removed afterwards,
    /// and each gate's environment probe runs there first. Each gate records
    /// `candidate-verified` as a repository event keyed by the tree, with
    /// the gate, its command, timeout, and environment probe as declared
    /// when it ran, the environment identity the probe yielded, and the
    /// result; `evaluation: <event>` names it for `select --evaluation`.
    /// A hostname that cannot be read is recorded as `unknown`. These are the
    /// only evaluations: evidence received from an external execution is
    /// recorded by `register --evidence-file` and is no evaluation.
    /// Diagnostic capture follows verify: private combined stdout and stderr,
    /// 16 MiB per file and 16 completed files, with digests, sizes and explicit
    /// truncation or capture errors in the event. Exports carry metadata only.
    /// A gate command that exits 75 records `not-admitted`, as a change gate
    /// does: nothing ran, so it is no passing evaluation and is reported as
    /// unrun rather than failed. Exits 0 when every gate run passes and the
    /// budget judge of `arc guide gates` accepts its command time (including
    /// under the busy-host rule or an active ledger budget suspension), and 1
    /// otherwise: an over-budget or unmeasured pass is recorded as a pass, its
    /// line names the refusal, and selection and promotion judge it under the
    /// budgets and suspensions in force when they run. Refused:
    /// `unknown-candidate`; `unknown-gate` for a --gate the change is not
    /// required to pass; `target-unreadable` when the target cannot be read
    Verify {
        /// Candidate id
        id: String,
        /// Run only this required gate
        #[arg(long)]
        gate: Option<String>,
    },
    /// Validate a named selection and, when every ground holds, record it
    /// and promote the chosen candidate into its brief's change.
    ///
    /// arc never chooses: the proposal names the registration, the
    /// destination, the target head decided against, and the evaluations
    /// relied on. Every failing ground is reported, one line each led by its
    /// code, exit 1 and nothing written: `reuse-policy-undeclared` without
    /// `[candidates] evaluation_reuse`; `unknown-candidate`, and
    /// `candidate-retired` for a registration whose pin was released;
    /// `destination-other-contract` when the registration answers another
    /// change's brief; `destination-closed`;
    /// `target-moved` when --target is not the target head now;
    /// `environment-unobserved` for a gate whose probe yields no identity at
    /// the shipped tree. Each required gate needs a named, passing evaluation
    /// at the shipped tree (the chosen registration's), under the declaration
    /// in force and in the environment observed now, from the chosen
    /// registration or, under `matching-coordinates`, from any registration
    /// whose tree, declaration, and environment match; otherwise, per named
    /// evaluation, `unrecorded`, `other-registration` (under `never`),
    /// `other-tree`, `other-declaration`, `environment-unrecorded`,
    /// `environment-other`, or `failed`, and `no-evaluation` for a gate none
    /// is named for. A retired supplier's evaluation may still be reused:
    /// reuse roots neither the supplier nor its ancestry, and the chosen
    /// registration's pin holds the evaluated tree. Registration, evaluation
    /// and basis records survive supplier retirement. A retired chosen
    /// registration remains refused. Received evidence satisfies no ground: whatever an
    /// external execution reports of any tree, a required gate needs an
    /// evaluation at the shipped tree. Each `--must-read` of the registration's brief version
    /// needs a tool read (`arc context read`) on the registration or one
    /// along its parent chain, by an episode one of them cites, at the
    /// required version (an artifact's body digest; a file's blob, inferred
    /// or by the digest of its bytes over the range read), covering the
    /// required extent; otherwise `partial`, `unknown-coverage`,
    /// `only-declared`, `only-supplied` (the contract's own plan or opening
    /// artifact), or `not-read`. Reads through an adoption do not count.
    ///
    /// A permitted selection records `candidate-selected` with its basis:
    /// the chosen registration, destination head, target, the evaluation
    /// and read meeting each requirement, the reuse policy, the
    /// contributors (the producers along the parent chain), the selector,
    /// and the rationale. A selection replacing an unpromoted one for the
    /// same destination names it as superseded. The promotion then runs as
    /// `arc candidate promote` describes; its refusal leaves the selection
    /// standing without one
    Select {
        /// The registration chosen
        #[arg(long)]
        chosen: String,
        /// The destination change: the change whose brief it answers
        #[arg(long)]
        into: String,
        /// The destination's target head the choice was made against
        #[arg(long)]
        target: String,
        /// A `candidate-verified` event relied on for a required gate
        /// (repeatable)
        #[arg(long = "evaluation")]
        evaluations: Vec<String>,
        /// Why this candidate: text, or `@<file>`
        #[arg(long)]
        rationale: String,
    },
    /// Promote a recorded selection, or finish one an interrupted run left.
    ///
    /// The promotion holds the destination's transition lock and the
    /// repository-events lock. It re-reads the destination head and target
    /// and refuses `basis-moved` when either differs from the selection's
    /// basis, recording nothing: a basis is never reused, so select again.
    /// It refuses a checkout of the destination branch with tracked
    /// modifications, or one holding untracked or ignored paths the update
    /// would write. It commits the shipped tree onto the destination head
    /// with the selector as committer, keeps it at
    /// `refs/arc/candidate-promotion/<candidate>/<selection>`, moves the
    /// branch from the head it read (a concurrent move stops the promotion
    /// there), updates the checkout, records a patchset with the selection's
    /// contributors and a candidate link, then `candidate-promoted`.
    ///
    /// Given a promotion ref with no `candidate-promoted` event, it records
    /// the patchset and the promotion when the branch already points at the
    /// ref's commit, and otherwise deletes the ref and says so. A promoted
    /// selection is a no-op that says so; a superseded one is refused
    Promote {
        /// The `candidate-selected` event
        selection: String,
    },
}

#[derive(Subcommand)]
enum ContextCmd {
    /// Record a read record: a tool's record that a call succeeded and
    /// returned bytes for a path and range, within one episode of work on a
    /// subject.
    ///
    /// The read's version is the `sha256:` of the bytes the tool returned.
    /// Coverage is the range the tool recorded: `--lines`, `--whole`, or,
    /// with neither, `unknown`, which never counts as whole. A failed call is
    /// never a read. With `--at`, the returned bytes are compared with the
    /// path's blob at that revision over the same range (lines with their
    /// terminators; the whole blob for `whole` or `unknown`): when they are
    /// equal, the blob is recorded as an inferred locator labelled
    /// `content-matches-revision`; when they differ, as under uncommitted
    /// edits or a tool that decorates what it returns, or when the revision
    /// holds no such path, no blob is recorded and the read stands on its
    /// digest alone. A path directly inside a journal directory or its cold
    /// archive is also recorded as that journal artifact, with the artifact
    /// body's digest at recording, which is compared with the read's and
    /// never assumed equal: by file name in this project's journal, and as
    /// the qualified `<journal-dir>::<file>` in another project's.
    ///
    /// `--from-tapes <file>` reads a tool record document instead:
    /// `tapes-events/14` (`tapes events <session> --json`) or
    /// `tapes-session/19` (the `.json` of a `tapes export` bundle, which
    /// carries the same events). Legacy `tapes-events/9` and `tapes-session/14`
    /// documents are also accepted. Every tool call with a `read` member becomes
    /// a read record: its `event_id` is the record id, `read.path` the path,
    /// `read.lines` a line range or `read.whole` whole coverage (neither is
    /// `unknown`), and `read.sha256` the digest. A call with no stable event
    /// id, no path, or no digest, one that failed (`read.succeeded` false, or
    /// its own or its paired result's `status` `error` or `failed`), and a
    /// record id already recorded on the subject are each skipped with one
    /// printed line naming the event and the reason. arc reads only the file
    /// it is handed; it opens no harness store and runs no program.
    /// `read.sha256` is the digest of the text the tool returned, recorded as
    /// tapes reports it and never normalized: a tool that returns decorated
    /// text, such as Claude Code's line-numbered `Read`, has a digest that
    /// equals no file's bytes, so `content-matches-revision` does not fire
    /// for it.
    ///
    /// A change subject's reads are events on that change; a candidate's are
    /// repository events, so every bundle carries them. Refused, writing
    /// nothing: `unknown-subject`; `unknown-episode` for a claim not recorded
    /// on the subject's change (a candidate's brief change);
    /// `duplicate-record` for a record id already recorded on the subject;
    /// `malformed-digest`; `unknown-revision` for an `--at` naming no
    /// commit.
    #[command(group(clap::ArgGroup::new("source").required(true).args(["record", "from_tapes"])))]
    Read {
        /// The change or candidate id the read belongs to
        #[arg(long)]
        subject: String,
        /// The claim id the read happened under
        #[arg(long)]
        episode: String,
        /// The tool record's stable identifier
        #[arg(long, requires = "path", requires = "digest")]
        record: Option<String>,
        /// The path the tool recorded
        #[arg(long, conflicts_with = "from_tapes")]
        path: Option<String>,
        /// `sha256:` over the bytes the tool returned
        #[arg(long, conflicts_with = "from_tapes")]
        digest: Option<String>,
        /// The line range the tool recorded, `<from>-<to>`, one-based and
        /// inclusive
        #[arg(long, value_parser = parse_line_range, conflicts_with_all = ["whole", "from_tapes"])]
        lines: Option<(u64, u64)>,
        /// The tool recorded the whole file
        #[arg(long, conflicts_with = "from_tapes")]
        whole: bool,
        /// Compare the returned bytes with the path's blob at this revision
        #[arg(long)]
        at: Option<String>,
        /// A `tapes-events/14` or `tapes-session/19` document to take the
        /// reads from
        #[arg(long = "from-tapes", value_name = "FILE")]
        from_tapes: Option<std::path::PathBuf>,
    },
    /// Record a declaration: the declarant's claim that a subject cites,
    /// relies on, or considers a path (optionally at a revision) or a
    /// journal artifact.
    ///
    /// --disclosure-file verifies outgoing/readback byte identity against custody;
    /// accessible Git/forge support and withheld private assertions stay labelled.
    /// Git support names a held commit by its full lowercase object ID: an
    /// abbreviation, uppercase spelling, held tag or blob, or absent object is
    /// refused, and each commit is pinned under `refs/arc/retained/` before the
    /// declaration is recorded.
    /// It records locally and never renders or publishes externally.
    /// A declaration is attributed to its declarant, never checked against
    /// what was read, and never becomes a read. `--citation` points it at a
    /// read record on the same subject; one that resolves to no recorded
    /// read is refused as `unknown-citation`, writing nothing.
    #[command(group(clap::ArgGroup::new("relation").required(true).args(["cites", "relies_on", "considers"])))]
    #[command(group(clap::ArgGroup::new("target").required(true).args(["path", "artifact"])))]
    Declare {
        /// The change or candidate id the declaration is about
        #[arg(long)]
        subject: String,
        /// The subject cites the target
        #[arg(long)]
        cites: bool,
        /// The subject relies on the target
        #[arg(long = "relies-on")]
        relies_on: bool,
        /// The subject considered the target
        #[arg(long)]
        considers: bool,
        /// A path
        #[arg(long)]
        path: Option<String>,
        /// The revision the path is meant at
        #[arg(long, requires = "path")]
        at: Option<String>,
        /// A journal artifact: a file name in this project's journal, or
        /// `<journal-dir>::<file>` in another project's
        #[arg(long)]
        artifact: Option<String>,
        /// A tool record id recorded as a read on the same subject
        #[arg(long)]
        citation: Option<String>,
        /// arc-disclosure/1 selection, omissions, act provenance and exact outgoing/readback bytes. Records locally; never publishes. Author, reviewer, editor, discloser and role participants refuse a placeholder or a session id; absence is null
        #[arg(long)]
        disclosure_file: Option<PathBuf>,
        /// Materialized sha256 files for disclosure outgoing bytes; hashes are checked before append
        #[arg(long, requires = "disclosure_file")]
        custody_dir: Option<PathBuf>,
        /// Explicit manual-preparation origin: CHANGE:OBSERVATION:GENERATION
        #[arg(long)]
        forge_origin: Option<String>,
    },
    /// Record what the provider reported for the retention of a read
    /// record's recording (`tapes capture <session> --json` is that report).
    ///
    /// A capture report is a claim about retention, attributed to its
    /// declarant; the latest report for a record stands. `arc explain`
    /// reads a read whose recording has no standing `pinned` report as `at
    /// risk`. The report joins the ledger of the one subject holding the
    /// record; `--subject` names it when several do. Refused, writing
    /// nothing: `unknown-record` for a record not recorded as a read;
    /// `ambiguous-record` when several subjects hold it and none is named.
    #[command(group(clap::ArgGroup::new("state").required(true).args(["pinned", "unpinned"])))]
    Capture {
        /// The tool record id of a recorded read
        #[arg(long)]
        record: String,
        /// The subject holding the read, when more than one does
        #[arg(long)]
        subject: Option<String>,
        /// The provider reported the recording pinned
        #[arg(long)]
        pinned: bool,
        /// The provider reported the recording not pinned
        #[arg(long)]
        unpinned: bool,
    },
}

fn parse_line_range(raw: &str) -> Result<(u64, u64), String> {
    let (from, to) = raw
        .split_once('-')
        .ok_or_else(|| format!("{raw:?} is not <from>-<to>"))?;
    let from: u64 = from
        .parse()
        .map_err(|_| format!("{from:?} is not a line number"))?;
    let to: u64 = to
        .parse()
        .map_err(|_| format!("{to:?} is not a line number"))?;
    if from == 0 || to < from {
        return Err(format!("{raw:?} is not a one-based, ascending range"));
    }
    Ok((from, to))
}

#[derive(Subcommand)]
enum PassCmd {
    /// Declare the exact change and patchset members of a review pass
    Open {
        /// Exact change and patchset reference, repeated for every member
        #[arg(long = "member", required = true)]
        member: Vec<String>,
        /// Optional note about the declared pass
        #[arg(long)]
        note: Option<String>,
    },
    /// Declare that a review pass ended successfully
    Complete {
        /// Pass ID printed by arc pass open
        pass_id: String,
        /// Optional note about the completed pass
        #[arg(long)]
        note: Option<String>,
    },
    /// Declare that a review pass ended without completion
    Abandon {
        /// Pass ID printed by arc pass open
        pass_id: String,
        /// Why the pass was abandoned
        #[arg(long, required = true)]
        reason: String,
    },
    /// List every recorded review pass, newest first
    ///
    /// Records no events; ledger reads do not require a parseable append policy.
    List {
        /// Emit the machine-readable JSON view instead of text
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum CheckpointCmd {
    /// Record a checkpoint: the revision and tree, the branch when there is
    /// one, every open change with its current patchset and head, every
    /// live, unconsumed journal todo of this project, and the name of every
    /// todo the journal has filed, open or consumed.
    ///
    /// Names are unique in this repository; a second record under a name
    /// refuses and names the first. The event grants and requires no
    /// authority. Recording pins nothing; a rewrite arc performs or records
    /// holds the revision and recorded change heads it replaces, with or
    /// without --tag (`arc guide ending`).
    Record {
        /// The checkpoint's name: letters, digits, `.`, `_` and `-`
        name: String,
        /// The revision being tested; defaults to this checkout's HEAD
        #[arg(long)]
        rev: Option<String>,
        /// Also write the annotated tag `checkpoint/<name>` on the revision
        /// with `git tag -a`, signed when Git's configuration signs tags. An
        /// existing tag refuses before anything is recorded and is never
        /// adopted. One no checkpoint records is what an interruption between
        /// the tag and its event leaves: delete it with `git tag -d` and
        /// record again. When the event
        /// append fails, the tag is deleted again only if the event is known
        /// absent; an event published but not confirmed durable, or one whose
        /// publication cannot be told, keeps its tag and the error says which
        #[arg(long)]
        tag: bool,
        /// A note kept with the checkpoint and in the tag message
        #[arg(long)]
        note: Option<String>,
        /// Bind a milestone (by filename or topic), snapshotting all its tracks
        /// and binding the recorded checkpoint back onto the milestone if open
        #[arg(long)]
        milestone: Option<String>,
        /// Bind a progress series (`<series>` or `<project>::<series>`); repeatable
        #[arg(long = "series")]
        series: Vec<String>,
    },
    /// Show a checkpoint against the current state.
    ///
    /// Changes open at the checkpoint: integrated (at which commit, and
    /// whether that commit is inside the checkpoint revision), closed
    /// otherwise, or still open with the head then and now. Landed since:
    /// every integrated change whose integrated commit the checkpoint
    /// revision does not reach and its target branch does, by Git ancestry,
    /// whether or not it was open at the checkpoint. Ancestry Git cannot
    /// answer, for a commit this repository does not hold, is reported as
    /// unknown with its reason and never classified: a missing checkpoint
    /// revision leaves landed since unknown, and a missing integrated
    /// commit lists its change as landing unknown. Todos open at the
    /// checkpoint: consumed since (outcome and time), or still open. Filed
    /// since: todos the checkpoint did not record as filed, which are not
    /// part of it. A checkpoint recorded without that list compares filing
    /// times instead, marked approximate (`filed_since_exact: false`), and
    /// can count a todo filed in its own second. `--json` emits `arc-checkpoint/1`. Records no events.
    Show {
        /// Checkpoint name
        name: String,
        /// Emit `arc-checkpoint/1` JSON instead of text
        #[arg(long)]
        json: bool,
    },
    /// List every checkpoint: name, revision, tag, when, and how many
    /// changes and todos were open at it. `--json` emits
    /// `arc-checkpoint-list/1`. Records no events.
    List {
        /// Emit `arc-checkpoint-list/1` JSON instead of text
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum RunCmd {
    /// Record that a caller dispatched a run through a resolved route.
    ///
    /// Exactly one subject is named among --change, --fork, --range, and --journal: rounds
    /// are numbered within it, so a run against nothing belongs to no sequence. Prints the
    /// round and `event: <id>`, the id `run bind` and `run end` take. A follow-up or resume
    /// is its own dispatch with its own binding. Use exact --change and
    /// --brief-event IDs for correction tracking. See arc guide rules-runs.
    Dispatch {
        /// Resolved route used for dispatch
        #[arg(long)]
        route: String,
        /// Worktree path given to the run
        #[arg(long)]
        worktree: String,
        /// Change the run is against
        #[arg(long, id = "change_flag")]
        change: Option<String>,
        /// Fork slug the run is against, for work outside the lifecycle
        #[arg(long)]
        fork: Option<String>,
        /// Commit range the run is against, as <base>..<head>, for work with
        /// no ledger change
        #[arg(long)]
        range: Option<String>,
        /// Journal artifact the run is against: a filename in this project's
        /// journal or <journal-dir>::<file> in another's, resolved as `begin
        /// --from-journal` resolves it. Records the reference as given and
        /// the digest of the body read now; after a kind transition the
        /// `supersedes` chain leads from either name to the other
        #[arg(long, value_name = "FILE")]
        journal: Option<String>,
        /// Brief event given to the run, when one exists
        #[arg(long = "brief-event")]
        brief_event_id: Option<String>,
        /// Advisory arc-work-intent/1 JSON for this round only. See arc coordinate --help
        #[arg(long, value_name = "JSON")]
        intent: Option<String>,
        /// Free-text dispatch note
        #[arg(long)]
        note: Option<String>,
    },
    /// Record a lead's evidence of delivery, acknowledgement, or an ending's
    /// result brief. Requires a current local operator correction, the exact
    /// dispatch and its unambiguous binding. An acknowledgement proves no
    /// action. Only result takes --ending-event. Sends nothing.
    Correction(operator_corrections::Args),
    /// Record which backend session executed a dispatched run.
    ///
    /// Written any time after the dispatch, its ending included; prints `event: <id>`. A
    /// dispatch has one binding: the same values again record nothing and print the binding
    /// already held, and different values refuse. An empty value, a placeholder (unknown,
    /// none, n/a, ...), whitespace, a harness carrying ':' and a session id given as the
    /// harness refuse. Imported distinct tuples remain a binding conflict; rebinding a
    /// conflicted dispatch refuses even when the supplied tuple matches one observation.
    /// Binding values carry no '/', '\\' or '~' (except canonical
    /// `t3-thread://v2/<env>/<child>` links held in `handle`); refusals never
    /// echo values. A held binding with a locator refuses reads and retries
    /// with a fixed diagnostic; the ledger fact is preserved. With --t3 the
    /// executor harness, native session, and canonical child link handle are
    /// resolved read-only from the local T3 projection (`T3CODE_HOME` or
    /// `~/.t3`), writing an ordinary `RunBound` event without creating a
    /// dispatch or auto-binding. With --parent-session the executor is a
    /// native child of that session, a Claude subagent or a Codex
    /// `thread_spawn` thread, and the pinned tapes reader must find exactly
    /// one recording naming both, or the binding refuses with a fixed reason.
    Bind {
        /// RunDispatched event ID being bound
        dispatch_event_id: String,
        /// Harness that ran the executor session, e.g. claude, codex, pi
        #[arg(
            long = "executor-harness",
            value_name = "H",
            required_unless_present = "t3",
            conflicts_with = "t3"
        )]
        executor_harness: Option<String>,
        /// The executor's native session id in that harness
        #[arg(
            long = "executor-session",
            value_name = "ID",
            required_unless_present = "t3",
            conflicts_with = "t3"
        )]
        executor_session: Option<String>,
        /// Resolve executor harness, native session, and canonical handle from
        /// a local T3 child thread link (`t3-thread://v2/<env>/<child>` or
        /// `t3:<child>`)
        #[arg(long = "t3", value_name = "LINK", conflicts_with = "handle")]
        t3: Option<String>,
        /// The delegate's handle for the run
        #[arg(long)]
        handle: Option<String>,
        /// Session in the same harness whose history the executor began as a copy of
        #[arg(long, value_name = "SESSION")]
        forked_from: Option<String>,
        /// The session that spawned the executor as its native child, with
        /// --executor-session naming the child: a Claude subagent by the agent
        /// id the Agent tool's result names (its recording is
        /// `<parent>::<agent>`), a Codex child by its own thread id, whose
        /// recording names this session as `parent_thread_id`
        #[arg(long = "parent-session", value_name = "SESSION")]
        parent_session: Option<String>,
        /// The role the executor served in; absent reads as implementer
        #[arg(long = "executor-role", value_enum, value_name = "ROLE")]
        executor_role: Option<ExecutorRoleArg>,
    },
    /// Record the terminal outcome of a dispatched run, with what the round
    /// reviewed, raised, and deliberately left
    End {
        /// RunDispatched event ID being closed
        dispatch_event_id: String,
        /// Terminal outcome supplied by the caller
        #[arg(long, value_enum)]
        outcome: RunOutcome,
        /// Revision the round reviewed
        #[arg(long = "reviewed-head")]
        reviewed_head: Option<String>,
        /// Findings raised for repair: a JSON array of objects with a
        /// `summary` and an optional `severity`, from a file or '-' for stdin
        #[arg(long = "raised-json")]
        raised_json: Option<String>,
        /// Findings deferred: the same array, each object additionally
        /// carrying a required `why` and an optional `id` (one is minted when
        /// absent)
        #[arg(long = "deferred-json")]
        deferred_json: Option<String>,
        /// Deferral this round takes up, by ID; repeat for each. The deferral
        /// must be open on the same subject
        #[arg(long)]
        collects: Vec<String>,
        /// Free-text ending note
        #[arg(long)]
        note: Option<String>,
    },
    /// List every dispatched run grouped by subject, with rounds numbered, each run's
    /// backend binding (`unbound` until one is recorded), and deferrals still open.
    ///
    /// A journal subject carries its digest and, when its journal resolves,
    /// `journal_lineage`: its names across kind transitions, oldest first; text names the
    /// newest as `(now <file>)`. JSON is an `arc-run-list/1` object carrying `schema` and a
    /// `runs` array. Rows carry `binding` as null or {event_id, executor_harness,
    /// executor_session, handle, forked_from, parent_session, role, bound_at}, with
    /// `conflicts` listing other distinct tuples when imports disagree. Equal tuples are
    /// harmless duplicate observations. operator_corrections names the relevant
    /// briefs, delivery and result status. correction_gap identifies an absent or
    /// unreadable change. A conflict names every distinct tuple, including
    /// fork origins. A held locator refuses the view without echoing it Records no events;
    /// ledger reads do not require a parseable append policy.
    List {
        /// Emit an `arc-run-list/1` JSON object with `schema` and `runs`
        #[arg(long)]
        json: bool,
    },
    /// Report what the executor sessions bound to a change's or a journal
    /// artifact's runs consumed, retain the facts the report rests on, and
    /// export the evidence its sessions are divided by
    Cost {
        #[command(subcommand)]
        cmd: Option<CostCmd>,
    },
}

// Parsed once per process, so the size of its largest variant costs nothing.
#[allow(clippy::large_enum_variant)]
#[derive(Subcommand)]
enum CostCmd {
    /// Report the work cost of a change, or of a journal artifact with its `supersedes`
    /// lineage and the changes begun from any name in it.
    ///
    /// Journal membership uses resolved journal and artifact identity: bare, qualified and
    /// equivalent directory spellings select the same work. References retain their
    /// original spelling as provenance. References outside a readable artifact's lineage
    /// need no resolution. Unavailable membership qualifies selection and withholds only
    /// dependent work totals; readable session figures remain available. Unreadable ledger
    /// records and published imports are coverage gaps beside readable peers. A query
    /// refuses only when neither target metadata nor any relevant dispatch or session can
    /// be read
    ///
    /// Each executor session bound to a selected run, and each participant, is
    /// measured through the pinned tapes reader over its whole recording, or,
    /// when the source is unavailable, from the facts `cost retain` kept, and
    /// the report says which. A fresh read that disagrees with facts retained at the same
    /// frontier shows the conflict. A session whose read failed and
    /// that no retained facts measure is unmeasured with `usage read failed`,
    /// or with `usage read failed transiently; a later read may succeed` where
    /// tapes found its store busy or unavailable through every attempt it
    /// makes. Direct totals count each undivided
    /// session whose work the item holds, and the item's share of each divided
    /// session with a span on it; inclusive totals for a change add the
    /// journal artifact it was begun from; the union counts each session once
    /// over the selection, a divided one by the selected items' shares. A run's figure is the segments that run alone covers. Every
    /// total names its quantity kind: the dollar figure a harness wrote is a
    /// harness-calculated estimate with an unknown pricing basis, a list-price
    /// estimate prices the disjoint categories by a `tapes-price-table/1` or
    /// `/2` table (`--prices`, else `TAPES_PRICES`, else
    /// `$XDG_CONFIG_HOME/tapes/prices.toml`) and the row of the model that
    /// served them, an event on a branch besides the active one by the model
    /// it names, a model's efforts priced together, a part no model is named
    /// for under uncertain attribution by no row, a figure one model served
    /// whole where its read leaves attribution uncertain with the
    /// unattributed-request reason, and a figure added up from segments by
    /// each segment's models,
    /// each share by its own recorded cache-write TTLs and reasons, never
    /// retained and absent with a reason when no table, model or row prices
    /// it. A `/2` row's long-context, time-of-day and
    /// validity terms are priced request by request from a fresh read, under
    /// the billing its recording establishes; retained facts hold no
    /// requests, so a term they could pay leaves a known subtotal. A price
    /// in doubt is a known subtotal at the least it can cost, with the most
    /// under `bound`, or `known_bound` where other reasons qualify it, in
    /// every total holding it. Token counts are resource quantities by
    /// tapes' categories. A harness's native counters add only within that harness:
    /// a raw input sum across harnesses is refused and other native sums are
    /// withheld. Tapes' disjoint categories (uncached input, cache read,
    /// cache write by TTL, output, reasoning as a subset of output, and their
    /// total) add across harnesses with each harness's convention, within one
    /// accounting basis. An unbound or conflicting dispatch withholds its
    /// work totals, and a missing amount leaves a total absent beside the
    /// known subtotal, never zero. Measurement, assignment, and identity
    /// coverage are reported apart.
    /// Every quantity names its accounting basis. Incompatible harness or
    /// basis domains withhold the combined quantity and expose partitions.
    /// Completeness is per category and is tapes' typed answer for the
    /// figure measured, never a count of its prose notes. A counter or
    /// disjoint category tapes qualifies is a known subtotal, with one fixed
    /// reason per tapes reason: a missing counter or price, a written zero
    /// price, a stopped request, an unreadable record, a read window or
    /// counter reset, an unestablished scope, an unattributed request, a
    /// category the counters do not determine, or a record carrying usage
    /// that no reading counted. Records that carry no usage, such as a
    /// harness's attachment notes, qualify nothing. A disjoint category carries
    /// the reasons tapes gives it, and the total those of its four
    /// categories. Only the reader's `--latest` selection warnings remain
    /// prose, counted as such. A recording that keeps several conversation paths, such as a rewound Pi
    /// session, counts each consumption event once across every retained
    /// branch and reports the events, their per-counter coverage and their
    /// identity. A Claude session's recorded total is reconciled per counter
    /// with the requests its family identifies against the measured recording's
    /// frontier and SHA-256 digest: the residual is the signed
    /// difference, never clamped, with tapes' status and reasons, a
    /// recorded total below its requests qualifies that counter, and a missing
    /// or mismatched parent frontier or digest leaves only the residual
    /// unavailable. A recorded
    /// zero price beside nonzero or unknown usage is unpriced, never a
    /// measured zero. Token arithmetic preserves integers and refuses overflow.
    /// A native child a binding names is an executor row measured from its
    /// own recording by its own requests, with `parent`, roles from
    /// `--executor-role`, and its agent from its recording's served model,
    /// else its routes. A Claude session whose recording names native
    /// children with consumption of their own is measured by its own
    /// requests, because its recorded total covers them; held only in the
    /// recorded-total basis it is unmeasured (`recorded total covers its
    /// native children`), never counted beside them. A spawn a binding
    /// identified groups no overlap unless a Claude parent's family
    /// reconciliation is not `conserved`: a request both recordings hold
    /// then withholds a total holding the parent and its bound child between
    /// the larger and their sum. A bound child whose recording is gone is
    /// unmeasured (`child recording missing`). Each parent row carries
    /// `family`: its bound child rows, every child its recording names with
    /// its recording present or missing, `bound` when any dispatch binds it,
    /// and an unbound child's figure, the
    /// `unassigned` figure outside every total, absent beside its known
    /// subtotal when a child in it has no figure, and for Claude the
    /// `reconciliation`: whether its own requests and each child's add up to
    /// the family's identified union (`conserved`, `not-conserved` with
    /// `differs`, `unestablished`), with the residual, the recorded total
    /// less that union, the parent's and in no total.
    /// A recording that starts before its session's first dispatch has
    /// pre-dispatch consumption: assignment is incomplete and work totals
    /// are withheld. An unknown opening boundary likewise withholds them;
    /// session measurements remain available. A session the ledger gives one
    /// span is measured whole. Spans come only from the session's own ledger
    /// records, never from proximity: an executor's span is each bound run,
    /// from its dispatch to its recorded `run end`, open to the read frontier
    /// while it has none; a participant's span on a work item runs from its
    /// first to its last ledger event there, both inclusive; a review start
    /// (`arc review --start`) or a claim its own session records opens it;
    /// an event recorded on its behalf carries the invoker's instant and opens
    /// none. A session with
    /// several spans is cut at every span boundary into disjoint segments, read
    /// in one pass, so no request counts twice. A segment one item alone covers
    /// is that item's share; a segment several items cover, one none covers,
    /// and a request with no recorded time are unattributed, with the reasons
    /// `overlap`, `before first item`, `between items`, `after last item` and
    /// `request time unrecorded`. The shares and the unattributed part add up
    /// to the whole in the segments' accounting basis, per counter;
    /// `conservation` is `conserved` only when every counter compares, names a
    /// counter that does not add up under `differs` (`not-conserved`) and one
    /// either side leaves unknown under `uncompared` (`unestablished`). A
    /// Codex session's segments are in the summed-requests basis. A recorded
    /// total no span divides stays whole in its own basis on the session row,
    /// and the unattributed part names `recorded total not splittable`. A
    /// session that cannot be divided (`span reading unsupported`,
    /// `unmeasured`, `ledger records are unreadable`, `retained spans do not
    /// match the ledger`, `recorded on its behalf`) stays outside every share; when it also acted on
    /// work a figure does not hold, its share there is unknown and the figure
    /// is withheld, naming it. A divided session joins every figure by its
    /// items' shares, even one holding all of its work, so its unattributed
    /// part is never charged to a selection. A divided session's consumption
    /// before its first span is unattributed and withholds no share. `--allocate even` divides each segment several items cover evenly
    /// among them, and `--allocate following` gives what remains between two
    /// items to the next, labelled `allocated` beside the conserving figure;
    /// allocation is never the default. A participant's segments no item
    /// covers are estimated by its working stretches at `--idle` (default
    /// 45m): requests up to its own event serve that event's item, those
    /// after a stretch's last event serve the same item, and a stretch with
    /// no event of it stays unattributed. Estimates never apply to an
    /// executor; each is labelled `estimated` with basis `working-stretch`
    /// and its idle gap under `sessions[].split.estimate`, and figures carry
    /// the figure with estimates beside the measured one under
    /// `work[].estimated` and `union.estimated`.
    /// Lineage relatives are plain session ids, read from the whole
    /// recording. Unresolved locators and lineage notes make identity
    /// unknown; reasons are fixed categories.
    /// Recorded lineage and binding fork origins group potentially
    /// overlapping sessions transitively; exact unions of
    /// those groups are withheld beside bounds from the largest member to
    /// their sum. An origin outside the figure adds no consumption.
    ///
    /// A participant is a session no dispatch binds whose ledger events act
    /// on the selected work; a session a dispatch binds is an executor and
    /// never a participant. One rule gives every session its roles: its
    /// bindings' and its events' kinds'. A snapshot or a verdict is a
    /// reviewer's, an integration, a debt or a closure an integrator's, a
    /// dispatch an orchestrator's; a bound session's snapshot is its bound
    /// work and names none, while its own verdicts give it the reviewer role
    /// beside its binding's. An event recorded `--on-behalf-of` a
    /// `harness:<id>` subject naming a session is the subject's event too,
    /// giving it the kind's role while the invoker keeps its own; a subject
    /// `harness:<id>:<model>[#effort] (<label>)` names the session `<id>` and
    /// declares its model. The subject names a session when its harness's
    /// tapes reader locates the id (an OpenCode `ses_…`, a Pi id as its
    /// recording names it, a Claude or Codex UUID), when that store cannot
    /// answer, when the ledger retains facts for it, or when the id is shaped
    /// as its harness shapes a session id (a UUID, a Claude cloud session's
    /// `cse_…`, an OpenCode `ses_…`) though nothing on this machine locates it, which leaves a participant
    /// without a figure (`not located on this machine`); a person, a label, a
    /// `harness:model` or any other id nothing locates names none. It is divided by its span on each work item; one with
    /// several members, one of which only events recorded on its behalf name,
    /// is not divided (`recorded on its behalf`). Its membership is every
    /// change in this ledger with an event of any kind naming it, as its
    /// session or its subject, the rule `--footprint` selects by. Undivided, it counts whole where the item
    /// holds every member; divided, its share joins each item's total and a
    /// union takes the selected items' shares. It is listed in `participants`
    /// with its whole figure, roles, span count (its members), `counted` and
    /// `share`. A recording cannot show whether its session is still
    /// running, so the view asks `agent-status` once (`ARC_AGENT_STATUS`
    /// names another program), bounded to two seconds. A session it lists, in
    /// any state, is live: its figure is as of its read frontier and is
    /// incomplete. A claude, codex or pi session absent from a snapshot its
    /// registry owner answered has ended: a fresh read of it is complete. Any
    /// other answer is unknown and incomplete with a fixed reason: no
    /// program, a failure, no answer in time, unreadable output, a snapshot
    /// with no registry owner, or a harness agent-status does not report on.
    /// Facts retained after the session ended stay complete unless it is
    /// listed again; facts retained while it was live or unknown stay
    /// incomplete, since it may have gone on past their frontier. Each
    /// participant row shows its answer under `liveness`. An executor whose
    /// every bound dispatch has a recorded `run end` has ended; one with a
    /// dispatch that has none is running and incomplete as of its frontier,
    /// naming the dispatch; an agent-status listing makes it live either
    /// way, and when unreadable ledger records could hold the missing end,
    /// only a listing qualifies it. Its facts retained before its last run
    /// ended stay incomplete. Executor rows show `liveness` with their run
    /// ends. A session may also act in other
    /// repositories' ledgers, which this ledger cannot see, and an unreadable
    /// ledger record leaves the membership incomplete, so the participant is
    /// never counted as the work's alone. Acting events without a usable
    /// harness and session are counted as `unattributed_events` and make
    /// assignment incomplete. A participant that is not measured, such as
    /// one the store cannot resolve or a subject not located on this
    /// machine, is a session row without a figure:
    /// every total it would join is absent or withheld beside its known
    /// subtotal, never complete, and it is named outside assignment coverage
    /// with its event count and reason, making assignment incomplete. A bound
    /// executor whose read fails with nothing retained likewise leaves its
    /// totals without an amount. Another session with events on the selected
    /// work but no acting kind is named outside assignment coverage with its
    /// event count, never zero.
    /// Transitions and `begin --from-journal` add no consumption. Nonportable binding metadata qualifies the affected
    /// assignment with a fixed diagnostic. `--json` emits `arc-cost/1`
    /// Records no events; ledger reads do not require a parseable append policy.
    ///
    /// Several targets and the range selectors select their union, and the
    /// union counts each session once: `--tag` every change carrying the tags,
    /// `--footprint` every change and journal item one session was bound to
    /// or dispatched and every change with an event naming it, itself or as
    /// the subject (its membership), beside its whole figure, `--since`/`--until`
    /// every change with a ledger event or run in the window (the window
    /// selects work items; a session is divided by its spans, never by the
    /// window's edges), and `--all`
    /// every change. A range that selects nothing refuses.
    ///
    /// Text output is a table with one row per session: agent
    /// (`harness:model#effort`, from the bound dispatches' routes, else the
    /// session's own event models and the models subjects declare for it,
    /// else the model its recording says served
    /// it, effort unnamed when it served several; the harness alone when none
    /// establishes one; a coordinate that carries the row's harness as a
    /// prefix names it once; one whose prefix names another harness
    /// establishes none and is shown beside the agent, `claude (route
    /// codex:gpt-6.1-sol#high)`), roles (impl, review,
    /// orch, integ), the shortest unique session id prefix of at least eight
    /// characters, runs, spans, the disjoint token total, the money columns,
    /// and a status (`complete`, `subtotal`, `split ×N`, `shared ×N`, `live`,
    /// `unmeasured` or `withheld`); a list price in doubt shows as
    /// `least–most`. With a price table the money columns are
    /// the list-price estimate, then the harness-written estimate; without one
    /// the harness-written estimate alone, and a footer line says how to
    /// install a table. The `total` row is the union figure with its status,
    /// with a row per accounting partition when it spans several, the
    /// `total with estimates` row when a participant's estimate touches it,
    /// and with `--allocate` the allocated total beside it; `unattributed shared`
    /// holds everything of each session outside it, its unattributed part and
    /// its shares of unselected items (`unselected item`), with a line naming
    /// each session's reasons; one line counts the qualifications `--detail` explains; a
    /// `children` line per parent of native children names its bound rows,
    /// the children bound to unselected work, and the unassigned figure
    /// outside the total, and a `family` line its
    /// reconciliation and each residual counter that does not reconcile.
    /// `--detail` prints the per-category report instead. `--by` groups counted
    /// rows with one subtotal per group, never adding incompatible accounting
    /// domains. `--json` adds the table's rows, total, allocated total,
    /// unattributed figure, qualification count, groups, families and price
    /// table under `table`, each session's segments, shares, run figures and unattributed
    /// parts under `sessions[].split`, allocated figures under
    /// `work[].allocated`, the price table under `prices`, and the footprint
    /// under `footprint`.
    ///
    /// With `--commit <rev>` the target is a commit. Git resolves the
    /// revision, and the commit maps to the change that records it: a
    /// patchset head or the integrated commit decides first, and otherwise a
    /// commit inside a change's current patchset range belongs to that
    /// change; a change closed by a landing holds its landed range, and the
    /// commits a replay landed it from carry the role `replayed`. The view
    /// embeds the change's `arc-cost/1` document unchanged
    /// and adds the commit, its position ("2 of 3 commits") and its sibling
    /// commits, and states that the change's figures are shared by those
    /// commits and that none is per commit. Each role trailer on the commit
    /// lists the sessions recorded for that role. `Implemented-by` lists the
    /// sessions bound as implementer to the change's runs whose route model,
    /// effort and a prefix naming the executor's harness dropped, equals the
    /// trailer's model. `Reviewed-by` lists the
    /// sessions bound as reviewer on the same terms and the sessions, bound
    /// or not, whose events give them the reviewer role, and `Planned-by` and
    /// `Orchestrated-by` those whose events give them the orchestrator role,
    /// whose own model equals the trailer's: the models its own events, or a
    /// subject recorded on its behalf, declared in the role, else the one
    /// model its recording says served it (`model_source`), never the
    /// invoker's model on an event recorded on its behalf. A session in the
    /// role of the trailer's harness with no such model is listed unmatched
    /// (`unestablished`). A matching session's figure is
    /// its whole figure, shared exactly as the change view shares it, with
    /// the change's share beside it when the view divides the session, and
    /// its `status` is the word the change's table gives its row, beside its
    /// `measurement` status. A
    /// trailer no recorded session answers and no session is unmatched for
    /// reads `no session recorded`, never zero. A
    /// commit no change records answers `no change records this commit`,
    /// shows no figure, and succeeds. The lookup follows the aggregate read
    /// rule: each change whose state cannot be read is named with its error
    /// on stderr and the command succeeds. A lookup that skipped one never
    /// answers that no-match: it answers `no readable change records this
    /// commit` naming them, with `lookup.status` `unresolved`; a match found
    /// beside one is shown with `lookup.status` `may-not-be-unique` and a line
    /// saying so; `lookup.unreadable` lists them, and a lookup that read every
    /// change carries no `lookup`. A commit that several changes record
    /// is refused, naming them. With `--commit`, `--json` emits
    /// `arc-cost-commit/1`, which wraps the embedded `arc-cost/1`.
    Show {
        /// Change IDs or unique prefixes, and journal artifacts: a filename in
        /// this project's journal or <journal-dir>::<file>. Several targets
        /// and range selectors select their union
        #[arg(
            required_unless_present_any = ["commit", "tag", "footprint", "since", "until", "all"],
            conflicts_with = "commit"
        )]
        targets: Vec<String>,
        /// Every change carrying this tag, as `begin --tag` and `arc metadata --tag`
        /// record it; repeat to require several
        #[arg(long, conflicts_with = "commit")]
        tag: Vec<String>,
        /// Every change and journal item the session `harness:id` was bound
        /// to or dispatched, and every change with an event of any kind naming
        /// it, itself or as the `--on-behalf-of` subject, with that session's
        /// whole figure beside them. A
        /// native child is `claude:<parent>::<agent>`, selecting the work its
        /// bindings name; a child key no binding records is refused
        #[arg(long, value_name = "HARNESS:ID", conflicts_with = "commit")]
        footprint: Option<String>,
        /// Every change with a ledger event at or after this journal stamp
        /// (20260101T000000Z) or RFC 3339 timestamp. The window selects work
        /// items; a session is divided by its spans, never by its edges
        #[arg(long, conflicts_with = "commit")]
        since: Option<String>,
        /// Every change with a ledger event at or before this instant, as
        /// `--since` reads one
        #[arg(long, conflicts_with = "commit")]
        until: Option<String>,
        /// Every change in this ledger
        #[arg(long, conflicts_with = "commit")]
        all: bool,
        /// Group table rows, with one subtotal per group: agent, role,
        /// model, harness, change or session. Repeat or separate with commas
        /// to group by several. `change` subtotals each selected change: a
        /// divided session joins each by its share of it, and a session
        /// several selected changes hold undivided forms one group naming
        /// them. A model is grouped under the id its recording gives,
        /// namespace and case kept
        #[arg(long, value_delimiter = ',', conflicts_with = "commit",
            value_parser = clap::builder::PossibleValuesParser::new(commands::COST_GROUPINGS))]
        by: Vec<String>,
        /// Allocate what no single item holds beside the conserving figures:
        /// `even` divides requests in overlapping spans evenly among the
        /// overlapping work items; `following` gives what remains between
        /// items, after a participant's estimated parts, to the next item.
        /// Each allocated figure is labelled `allocated` beside the
        /// conserving one, which leaves those requests unattributed
        #[arg(long, value_name = "METHOD", conflicts_with = "commit",
            value_parser = clap::builder::PossibleValuesParser::new(["even", "following"]))]
        allocate: Option<String>,
        /// The idle gap that ends a participant's working stretch, such as
        /// `45m`, `15m` or `2h`; a participant's requests no item's span holds
        /// are estimated stretch by stretch. Retained facts estimated at
        /// another gap estimate nothing
        #[arg(long, value_name = "DURATION", conflicts_with = "commit",
            value_parser = parse_idle)]
        idle: Option<u64>,
        /// A `tapes-price-table/1` or `/2` file to price every figure with;
        /// else the file `TAPES_PRICES` names, else
        /// `$XDG_CONFIG_HOME/tapes/prices.toml`
        #[arg(long, value_name = "FILE")]
        prices: Option<std::path::PathBuf>,
        /// Print every figure by category with its reasons and coverage, in
        /// place of the table
        #[arg(long)]
        detail: bool,
        /// A commit, resolved with Git and then to the change that records it,
        /// in place of a target; a change whose state cannot be read keeps
        /// the answer from reading as a no-match or an unqualified match
        #[arg(long, value_name = "REV")]
        commit: Option<String>,
        /// Emit the machine-readable JSON view instead of text
        #[arg(long)]
        json: bool,
    },
    /// Write the evidence `cost show` divides its sessions by to standard
    /// output, as a `tapes-attribution-evidence/1` file tapes reads, or into
    /// a directory of such files
    ///
    /// The selection is `cost show`'s: change ids and journal artifacts,
    /// `--tag`, `--footprint`, `--since`/`--until` and `--all`, read the same
    /// way. Export `--all` for exact figures: a participant's division rests
    /// on every piece of work it took part in, not only the selected one.
    /// The first line is the header, whose producer is `arc/<version>`. A
    /// session `cost show` gives a figure writes the evidence that decides
    /// it, every record at tier `bound`. An executor the ledger gives one run
    /// writes one `binding` with no span, which tapes reads as the whole
    /// session; one with several runs writes a `binding` per run, its span
    /// from the dispatch to the recorded `run end`, or to `written_at` while
    /// the run has none, with the run's role. A participant divided by its
    /// own events writes one `event` per event, with the role its kind gives
    /// it; one acting on a single piece of work writes a `binding` with no
    /// span, with its role when it has one. A participant the ledger does not
    /// divide, because an item only an event recorded on its behalf names, or
    /// a ledger record that could not be read, writes nothing and is counted.
    /// A session `cost show` names without a figure writes nothing and is
    /// counted. Each record's work is the change id or journal artifact as
    /// `cost show` names it, as `label`; `commits` holds the commits the
    /// change made itself (full object names), and is left out for a change
    /// that has none and for a journal artifact; `repository` is the
    /// repository's `origin` remote URL without its user information, query or
    /// fragment, and is left out when there is none or it names a place on this
    /// machine. A change's commits are those `cost note` finds for it less the
    /// current-patchset commits of every change below it in a stack, and always
    /// include its own integration commit. A change is below another when it is
    /// open or integrated and its current patchset head, different from the
    /// other's, lies in the other's patchset range; a change closed without
    /// integration is below nothing, and changes with one head exclude nothing
    /// from each other. For a change closed by a landing, its current-patchset
    /// commits, head and range here are those of its landed range. Where a
    /// dispatch records both the session that dispatched it and the executor
    /// it bound, one `lineage` record per
    /// distinct pair is written, at the earliest such dispatch: tier `bound`,
    /// `at` the dispatch, `label` the binding's handle, and `subject` the
    /// change or journal artifact. A native child is linked by its recording
    /// and writes none. The `lineage` records come first, by time, parent and
    /// child, then each session's bindings and events, by session, time and
    /// work. Two exports of an unchanged ledger differ only in `written_at`,
    /// which also ends each span of a run still open. Evidence tapes would stop
    /// reading before its end is refused and nothing is written: standard
    /// output carries one file, of at most 10,000 records after the header,
    /// and a longer export is refused naming `--output-dir`. `--output-dir
    /// DIR` writes `evidence-0001.jsonl`, `evidence-0002.jsonl`, ... into DIR,
    /// which must be absent or an empty directory and is checked before the
    /// ledger is read, and leaves standard output empty. Name order is write
    /// order; each file is the header, with one `written_at` for every file,
    /// followed by at most 10,000 records, which keep the export's order and
    /// are never split. Evidence that would need more than the 1,000 files
    /// tapes reads from a directory, or that holds a line longer than 256 KiB,
    /// which no file holds whole, is refused either way. The files are written
    /// beside DIR and moved into place together, so a failure leaves DIR as it
    /// was. Standard error summarizes the sessions written, the records by
    /// kind, the commits that still appear under several labels, the sessions
    /// without a figure, the sessions the ledger does not divide, the runs
    /// still open, and with `--output-dir` the files written. Every session is
    /// measured as `cost show` measures it, so the read takes as long. Reads
    /// the ledger and the recordings and records no event; read the file with
    /// `tapes usage SESSION --evidence FILE`, and a directory with `tapes
    /// usage SESSION --evidence DIR`
    Evidence {
        /// Change IDs or unique prefixes, and journal artifacts, as `cost
        /// show` takes them. Several targets and range selectors select
        /// their union
        #[arg(required_unless_present_any = ["tag", "footprint", "since", "until", "all"])]
        targets: Vec<String>,
        /// Every change carrying this tag, as `begin --tag` and `arc metadata --tag`
        /// record it; repeat to require several
        #[arg(long)]
        tag: Vec<String>,
        /// Every change and journal item the session `harness:id` was bound
        /// to or dispatched, and every change with an event of any kind naming
        /// it, itself or as the `--on-behalf-of` subject. A native child is
        /// `claude:<parent>::<agent>`
        #[arg(long, value_name = "HARNESS:ID")]
        footprint: Option<String>,
        /// Every change with a ledger event at or after this journal stamp
        /// (20260101T000000Z) or RFC 3339 timestamp
        #[arg(long)]
        since: Option<String>,
        /// Every change with a ledger event at or before this instant, as
        /// `--since` reads one
        #[arg(long)]
        until: Option<String>,
        /// Every change in this ledger
        #[arg(long)]
        all: bool,
        /// Write the evidence into this new or empty directory as
        /// `evidence-0001.jsonl`, `evidence-0002.jsonl`, ..., each a whole
        /// file of at most 10,000 records, in place of standard output
        #[arg(long, value_name = "DIR")]
        output_dir: Option<std::path::PathBuf>,
    },
    /// Retain the normalized facts a fresh read of each bound or participating session
    /// gives: the reader and calculation versions, the source frontier, digest and opening
    /// boundary, the counters by tapes' categories with their basis, coverage and
    /// category-specific gaps (each a fixed reason, one of them that records carrying usage
    /// were not read), the disjoint categories with their own gaps, the consumption events
    /// with their coverage, the Claude residual, and any harness-written dollar figure with
    /// its pricing coverage, plus lineage relations, read failures as fixed categories, the
    /// one model the recording says served the session when it names one, whether the
    /// recording leaves its attribution uncertain, each model's disjoint categories, its
    /// efforts added together and its cache writes by TTL, where the figure is priced share
    /// by share, the segments a session with several spans was read in (bounds, covering
    /// work items and runs, request count and facts, with the remainder and the whole in
    /// the segments' basis), and the liveness `agent-status` answered for the session then
    /// (`live`, `ended` or `unknown`, as `cost show` reads it).
    ///
    /// Relatives are plain session ids; no recording locator or raw error text is retained.
    /// Binding fork origins remain in the run records. Unavailable journal membership,
    /// unreadable ledger peers and nonportable bindings are coverage gaps; readable session
    /// identities still permit independent retention. A query refuses only when no target
    /// metadata or relevant dispatch or session is readable. The source bytes stay in the
    /// harness store. A list-price estimate is never retained. Facts identical to ones
    /// already retained for a session record nothing and print the held event; a session
    /// whose source does not answer is reported and skipped. A fresh read whose segments
    /// match retained ones at the same frontier and disagrees with them shows the conflict
    Retain {
        /// Change ID or unique prefix, or a journal artifact, as `cost show`
        /// takes it
        target: String,
    },
    /// Write the commit view of `cost show --commit` as a Git note on each
    /// commit of a change, under `refs/notes/arc-cost`, replacing the note
    /// each holds
    ///
    /// The target is a change, or a commit, which stands for the change that
    /// records it. A note is a cache of one read, never a source: the ledger
    /// and its retained facts stay the truth. It opens with the time it was
    /// read and the reader revision, and it keeps every figure with its
    /// quantity kind, accounting basis, status and reasons. A dollar figure
    /// is a harness-calculated estimate on the basis shown beside it, never
    /// a charge. It says the figures are shared by the change's commits, and
    /// it carries no commit subject or change title. Its text must pass the
    /// check retained cost facts pass for transport: a line with a path
    /// separator or a control character is refused, so no path, session link
    /// or raw error text reaches a note. Rerunning replaces each note with a
    /// newer read. `--all` refreshes every commit that already holds an
    /// arc-cost note, wherever a newer read changes its text beyond its
    /// opening time, and leaves the others as they are; a noted commit no
    /// change records keeps its note. A commit is located as `cost show
    /// --commit` locates it: a target no readable change records is refused
    /// naming the unreadable changes, a noted one is left as it is with them
    /// named, and a note from a match found beside an unreadable change says
    /// the match may not be unique. The notes ref is local: arc never
    /// configures it for push, never adds it to a refspec and never pushes
    /// it. Records no ledger events
    Note {
        /// Change ID or unique prefix, or a commit that a change records
        #[arg(required_unless_present = "all")]
        target: Option<String>,
        /// Refresh every commit that already holds an arc-cost note
        #[arg(long)]
        all: bool,
    },
}

#[derive(Subcommand)]
enum LedgerCmd {
    /// Report whether a change ledger exists here without creating any files
    ///
    /// Distinguishes `no-repository`, `absent`, `empty`, `present`, and
    /// `unreadable` (with `cause`) in text or `arc-ledger-status/1` JSON.
    /// Reuses the same discovery path as ledger reads (including Git worktrees,
    /// `gitdir`, `ARC_DATA_DIR`, `ARC_DATA_ROOT`, and `--sandbox`) without
    /// creating `.git/arc`, lock files, or Git refs.
    /// Exits 0 for `no-repository`, `absent`, `empty`, and `present`; exits 1
    /// for `unreadable` while still printing the report on stdout.
    Status {
        /// Emit the machine-readable arc-ledger-status/1 JSON view
        #[arg(long)]
        json: bool,
    },
}

fn role_refusal(
    role: ExecutionRole,
    command: &Cmd,
    batch: &[commands::review::Resolution],
) -> Option<(&'static str, &'static str)> {
    // Brief reads are open to every role, while writes are lead-only; the
    // handler must inspect --body-file, so Brief cannot live in this deny-list.
    if role != ExecutionRole::Lead {
        if matches!(
            command,
            Cmd::Run {
                cmd: Some(RunCmd::Correction(_))
            }
        ) {
            return Some(("run correction", "lead"));
        }
        if matches!(command, Cmd::GuardDecision(_)) {
            return Some(("guard-decision", "lead"));
        }
        if matches!(
            command,
            Cmd::Rounds {
                cmd: Some(RoundsCmd::Guard(_))
            }
        ) {
            return Some(("rounds guard", "lead"));
        }
        if matches!(command, Cmd::ReviewRounds { .. }) {
            return Some(("review-rounds", "lead"));
        }
        if matches!(
            command,
            Cmd::Rounds {
                cmd: Some(RoundsCmd::Limit { .. })
            }
        ) {
            return Some(("rounds limit", "lead"));
        }
        if matches!(
            command,
            Cmd::Begin {
                review_rounds: Some(_),
                ..
            }
        ) {
            return Some(("begin --review-rounds", "lead"));
        }
        if matches!(
            command,
            Cmd::Begin {
                final_round_max_lines: Some(_),
                ..
            }
        ) {
            return Some(("begin --final-round-max-lines", "lead"));
        }
    }
    match role {
        ExecutionRole::Lead => None,
        ExecutionRole::Reviewer => match command {
            Cmd::Resolve { status, .. }
                if *status == Some(DispositionStatus::Deferred)
                    || batch
                        .iter()
                        .any(|item| item.status == DispositionStatus::Deferred) =>
            {
                Some(("resolve --status deferred", "lead"))
            }
            Cmd::Accept(_)
            | Cmd::Replica {
                cmd: Some(ReplicaCmd::Accept(_)),
            } => Some(("accept", "lead")),
            Cmd::Integrate { .. } => Some(("integrate", "lead")),
            Cmd::Land { .. } => Some(("land", "lead")),
            Cmd::Replica {
                cmd: Some(ReplicaCmd::Provisional { .. }),
            } => Some(("replica provisional resolve", "lead")),
            Cmd::Debt { .. } => Some(("debt", "lead")),
            Cmd::Close { .. } => Some(("close", "lead")),
            Cmd::Gates {
                cmd: Some(GatesCmd::Suspend { .. }),
                ..
            } => Some(("gates suspend", "lead")),
            _ => None,
        },
        ExecutionRole::Implementer => match command {
            Cmd::Review {
                verdict: Some(_), ..
            } => Some(("review", "reviewer or lead")),
            Cmd::Review { start: true, .. } => Some(("review start", "reviewer or lead")),
            Cmd::Review {
                receipt: Some(_), ..
            } => Some(("review --receipt", "reviewer or lead")),
            Cmd::External { .. } => Some(("external verdict", "reviewer or lead")),
            Cmd::Rounds {
                cmd:
                    Some(RoundsCmd::External {
                        cmd: Some(ExternalCmd::Verdict { .. }),
                    }),
            } => Some(("rounds external verdict", "reviewer or lead")),
            Cmd::Resolve { .. } => Some(("resolve", "reviewer or lead")),
            Cmd::Hold { release: false, .. } => Some(("hold", "reviewer or lead")),
            Cmd::Hold { release: true, .. } => Some(("hold --release", "reviewer or lead")),
            Cmd::ReleaseHold { .. } => Some(("release-hold", "reviewer or lead")),
            Cmd::Audit { .. } => Some(("audit", "reviewer or lead")),
            Cmd::Debt { .. } => Some(("debt", "lead")),
            Cmd::Close { .. } => Some(("close", "lead")),
            Cmd::Accept(_)
            | Cmd::Replica {
                cmd: Some(ReplicaCmd::Accept(_)),
            } => Some(("accept", "lead")),
            Cmd::Integrate { .. } => Some(("integrate", "lead")),
            Cmd::Land { .. } => Some(("land", "lead")),
            Cmd::Replica {
                cmd: Some(ReplicaCmd::Provisional { .. }),
            } => Some(("replica provisional resolve", "lead")),
            Cmd::Gates {
                cmd: Some(GatesCmd::Suspend { .. }),
                ..
            } => Some(("gates suspend", "lead")),
            _ => None,
        },
    }
}

fn nested_subcommand_path(typed: Option<&str>) -> Option<&'static str> {
    match typed {
        Some("dir") => Some("journal dir"),
        Some("note") => Some("journal note"),
        Some("append") => Some("journal append"),
        Some("memories") => Some("journal memories"),
        Some("open") => Some("journal open"),
        Some("consume") => Some("journal consume"),
        Some("reopen") => Some("journal reopen"),
        Some("archive") => Some("journal archive"),
        Some("stamp") => Some("journal stamp"),
        Some("lane") => Some("journal lane"),
        Some("discussion") => Some("journal discussion"),
        // Every kind is a verb under `arc journal`, so typing the kind at the
        // top level is the likeliest miss a cold session makes. The set is
        // closed, which makes this a lookup rather than a guess. Names that
        // are already top-level commands — `review`, `log`, `list`, `show` —
        // are deliberately absent: they resolve, and redirecting them would
        // be wrong.
        Some("feature-request") => Some("journal feature-request"),
        Some("todo") => Some("journal todo"),
        Some("handoff") => Some("journal handoff"),
        Some("plan") => Some("journal plan"),
        Some("conclusion") => Some("journal conclusion"),
        Some("decision") => Some("journal decision"),
        Some("memory") => Some("journal memory"),
        Some("later") => Some("journal later"),
        Some("question") => Some("journal question"),
        Some("questions") => Some("journal questions"),
        Some("answer") => Some("journal answer"),
        Some("suggest") => Some("journal suggest"),
        Some("position") => Some("journal position"),
        Some("evidence") => Some("journal evidence"),
        Some("pin") => Some("journal pin"),
        Some("unpin") => Some("journal unpin"),
        Some("pins") => Some("journal pins"),
        Some("render") => Some("journal render"),
        Some("published") => Some("journal published"),
        Some("latest") => Some("journal latest"),
        Some("source") => Some("journal source"),
        Some("source-attach") => Some("journal source-attach"),
        Some("install") => Some("hooks install"),
        Some("uninstall") => Some("hooks uninstall"),
        _ => None,
    }
}

fn command_path(matches: &clap::ArgMatches) -> String {
    let mut names = Vec::new();
    let mut current = matches;
    while let Some((name, child)) = current.subcommand() {
        names.push(name);
        current = child;
    }
    names.join(" ")
}

const SHORT_HELP_FOOTER: &str = "Identity/session options (--actor, --harness, --session, ...) and JSON selectors (--get, --fields): pass --help or see `arc guide identity-options`.";

/// The command tree. `--version` prints the release and, on a second line,
/// the build; `-V` prints the release alone.
fn cli_command() -> clap::Command {
    let command = Cli::command();
    // The track-add leaf owns `--role`. Reuse the global execution-role
    // argument under a distinct flag there, preserving its id and environment.
    let execution_role = command
        .get_arguments()
        .find(|arg| arg.get_id() == "role")
        .expect("global execution role")
        .clone()
        .long("execution-role")
        .hide_short_help(false);
    let command = command.mut_subcommand("milestone", |milestone| {
        milestone.mut_subcommand("track", |track| {
            track.mut_subcommand("add", |add| add.arg(execution_role))
        })
    });
    instruction_help(command).long_version(format!(
        "{}\nbuild: {}",
        env!("CARGO_PKG_VERSION"),
        context::build_revision().label()
    ))
}

/// Summaries belong to listings; long help retains the complete contract.
fn instruction_help(mut command: clap::Command) -> clap::Command {
    if let Some(about) = command.get_about().cloned() {
        if command.get_long_about().is_none() {
            command = command.long_about(about.clone());
        }
        let text = about.to_string();
        let summary = text
            .split(". ")
            .next()
            .unwrap_or(&text)
            .trim_end_matches('.');
        command = command.about(summary.to_string());
    }
    let existing_after = command.get_after_help().cloned();
    if command.get_after_long_help().is_none() {
        command = command.after_long_help(existing_after.clone().unwrap_or_default());
    }
    let short_after = match existing_after {
        Some(existing) if !existing.to_string().is_empty() => {
            format!("{existing}\n\n{SHORT_HELP_FOOTER}")
        }
        _ => SHORT_HELP_FOOTER.to_string(),
    };
    command = command.after_help(short_after);
    command = command.mut_args(|arg| arg.hide_env_values(true));
    command = command.mut_subcommands(instruction_help);
    command
}

/// A positive whole number of seconds, minutes or hours, `90s`, `45m` or
/// `2h`, in milliseconds.
fn parse_idle(value: &str) -> std::result::Result<u64, String> {
    let refuse = || format!("{value:?} is not a duration such as 90s, 45m or 2h");
    let unit = value.chars().next_back().ok_or_else(refuse)?;
    let number: u64 = value[..value.len() - unit.len_utf8()]
        .parse()
        .ok()
        .filter(|number| *number > 0)
        .ok_or_else(refuse)?;
    let seconds = match unit {
        's' => Some(number),
        'm' => number.checked_mul(60),
        'h' => number.checked_mul(3600),
        _ => None,
    }
    .and_then(|seconds| seconds.checked_mul(1000))
    .ok_or_else(refuse)?;
    Ok(seconds)
}

struct ParsedCli {
    cli: Cli,
    reads_only: bool,
    json_requested: bool,
}

fn any_subcommand_flag(matches: &ArgMatches, name: &str) -> bool {
    let here = matches
        .try_get_one::<bool>(name)
        .ok()
        .flatten()
        .copied()
        .unwrap_or(false);
    here || matches
        .subcommand()
        .is_some_and(|(_, child)| any_subcommand_flag(child, name))
}

/// Identity flags such as `--actor` and `--harness` are global and read the
/// environment, so every command records who is acting without being told. A
/// command that also filters on one of those names gets a single argument for
/// both meanings, because clap allows one argument per name. Filters are
/// explicit: a read narrows only on a value the caller typed, never on the
/// ambient identity.
///
/// Whether the command is read-only is answered here, from the complete
/// subcommand path, so the table the guide prints is the one dispatch obeys.
fn parse_cli() -> Result<ParsedCli, clap::Error> {
    let matches = match cli_command().try_get_matches() {
        Ok(matches) => matches,
        Err(error) => {
            if error.kind() == clap::error::ErrorKind::MissingRequiredArgument {
                let partial = cli_command().ignore_errors(true).try_get_matches()?;
                refuse_change_role_values(&partial)?;
            }
            return Err(error);
        }
    };
    refuse_change_role_values(&matches)?;
    let path = command_path(&matches);
    perf::command(&path);
    let json_requested = any_subcommand_flag(&matches, "json");
    let concurrent_measurement = matches
        .subcommand_matches("gates")
        .and_then(|gates| gates.subcommand_matches("measure"))
        .is_some_and(|measure| measure.get_flag("concurrent"));
    let forge_observe_example = matches
        .subcommand_matches("forge")
        .and_then(|forge| forge.subcommand_matches("observe"))
        .is_some_and(|observe| observe.get_flag("example"));
    let feedback_list = matches
        .subcommand_matches("feedback")
        .is_some_and(|feedback| feedback.get_flag("list"));
    let progress_add_dry_run = matches
        .subcommand_matches("progress")
        .and_then(|progress| progress.subcommand_matches("add"))
        .is_some_and(|add| add.get_flag("dry_run"));
    let verify_dry_run = matches
        .subcommand_matches("verify")
        .is_some_and(|verify| verify.get_flag("dry_run"));
    let roles_show = matches
        .subcommand_matches("roles")
        .is_some_and(|roles| roles.get_flag("show"));
    let journal_discussion_read = matches
        .subcommand_matches("journal")
        .and_then(|journal| journal.subcommand_matches("discussion"))
        .and_then(|discussion| discussion.get_one::<String>("topic"))
        .is_some_and(|topic| topic.ends_with(".md"));
    let message_list = matches
        .subcommand_matches("message")
        .is_some_and(|message| message.get_flag("list"));
    let reads_only = (commands::READ_ONLY_COMMANDS.contains(&path.as_str())
        && !concurrent_measurement)
        || forge_observe_example
        || feedback_list
        || progress_add_dry_run
        || verify_dry_run
        || roles_show
        || journal_discussion_read
        || message_list;
    if reads_only && commands::SHARED_READ_COMMANDS.contains(&path.as_str()) {
        store::share_reads();
    }
    let mut cli = Cli::from_arg_matches(&matches)?;
    // A host entering a new context can inherit all three declarations
    // from the previous caller. Only a complete set of flags is a fresh
    // comparison input for exact subject inspection or a prior view.
    if let Some((subcommand, subject_only, comparison)) = match &cli.cmd {
        Some(Cmd::Resume {
            subject_only,
            comparison,
            ..
        }) => Some(("resume", *subject_only, comparison)),
        Some(Cmd::Catchup {
            subject_only,
            comparison,
            ..
        }) => Some(("catchup", *subject_only, comparison)),
        _ => None,
    } {
        if subject_only || comparison.requested() {
            let sub = matches.subcommand_matches(subcommand);
            if !typed_on_command_line(sub, "harness")
                || !typed_on_command_line(sub, "session")
                || cli
                    .actor
                    .as_deref()
                    .is_none_or(|actor| actor.trim().is_empty())
            {
                cli.harness = None;
                cli.session = None;
            }
        }
    }
    if let Some(Cmd::Query { actor, harness, .. }) = cli.cmd.as_mut() {
        let query = matches.subcommand_matches("query");
        for (id, filter) in [("actor", actor), ("harness", harness)] {
            if !typed_on_command_line(query, id) {
                *filter = None;
            }
        }
    }
    if let Some(Cmd::List { actor, harness, .. }) = cli.cmd.as_mut() {
        let list = matches.subcommand_matches("list");
        for (id, filter) in [("actor", actor), ("harness", harness)] {
            if !typed_on_command_line(list, id) {
                *filter = None;
            }
        }
    }
    if let Some(Cmd::Catchup {
        startup,
        journal,
        session,
        thread,
        target_harness,
        ..
    }) = cli.cmd.as_mut()
    {
        if !*startup && journal.as_deref().is_some_and(|file| !file.is_empty()) {
            return Err(clap::Error::raw(
                clap::error::ErrorKind::ArgumentConflict,
                "--journal <FILE> requires --startup",
            ));
        }
        if *startup && journal.as_deref().is_some_and(str::is_empty) {
            return Err(clap::Error::raw(
                clap::error::ErrorKind::ValueValidation,
                "--journal requires a <FILE> value with --startup",
            ));
        }
        let catchup = matches.subcommand_matches("catchup");
        if !typed_on_command_line(catchup, "thread") {
            *thread = None;
        }
        if !typed_on_command_line(catchup, "session") {
            *session = None;
        } else {
            if typed_on_command_line(catchup, "harness") {
                *target_harness = cli.harness.clone();
                cli.harness = std::env::var("ARC_HARNESS")
                    .ok()
                    .filter(|value| !value.trim().is_empty());
            }
            cli.session = std::env::var("ARC_SESSION")
                .ok()
                .filter(|value| !value.trim().is_empty());
        }
    }
    if let Some(Cmd::Rescue {
        change,
        session,
        target_harness,
        ..
    }) = cli.cmd.as_mut()
    {
        let rescue = matches.subcommand_matches("rescue");
        let explicit_change = change.is_some() || cli.change.is_some();
        if !typed_on_command_line(rescue, "session") || explicit_change {
            *session = None;
        } else {
            // `--session` targets the rescued session rather than overriding the
            // rescuing caller's acting identity from the environment.
            if typed_on_command_line(rescue, "harness") {
                *target_harness = cli.harness.clone();
                cli.harness = std::env::var("ARC_HARNESS")
                    .ok()
                    .filter(|value| !value.trim().is_empty());
            }
            cli.session = std::env::var("ARC_SESSION")
                .ok()
                .filter(|value| !value.trim().is_empty());
        }
    }
    if let Some(Cmd::Journal {
        cmd: Some(journal::JournalCmd::Filed { session, .. }),
        ..
    }) = cli.cmd.as_mut()
    {
        let filed = matches
            .subcommand_matches("journal")
            .and_then(|journal| journal.subcommand_matches("filed"));
        if !typed_on_command_line(filed, "session") {
            *session = None;
        }
    }
    if let Some(Cmd::Journal {
        cmd: Some(journal::JournalCmd::List { session, .. }),
        ..
    }) = cli.cmd.as_mut()
    {
        let list = matches
            .subcommand_matches("journal")
            .and_then(|journal| journal.subcommand_matches("list"));
        if !typed_on_command_line(list, "session") {
            *session = None;
        }
    }
    if let Some(Cmd::Journal {
        cmd: Some(journal::JournalCmd::Reopen { session, .. }),
        ..
    }) = cli.cmd.as_mut()
    {
        let (actor_session, filter_session) =
            split_reopen_sessions(&cli_command(), std::env::args().skip(1));
        *session = filter_session;
        cli.session = actor_session.or_else(|| {
            std::env::var("ARC_SESSION")
                .ok()
                .filter(|value| !value.trim().is_empty())
        });
    }
    Ok(ParsedCli {
        cli,
        reads_only,
        json_requested,
    })
}

/// Separate an explicit acting `--session` (typed before `reopen`) from
/// `journal reopen`'s filter `--session` (typed after `reopen`), walking the
/// command grammar so option values (such as `--actor reopen`) are never
/// mistaken for subcommands.
fn split_reopen_sessions<I, S>(command: &clap::Command, args: I) -> (Option<String>, Option<String>)
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let journal_cmd = command.find_subcommand("journal");
    let reopen_cmd = journal_cmd.and_then(|cmd| cmd.find_subcommand("reopen"));
    let option_takes_value = |stage: u8, long: &str| -> bool {
        let cmds = [
            Some(command),
            (stage >= 1).then_some(journal_cmd).flatten(),
            (stage >= 2).then_some(reopen_cmd).flatten(),
        ];
        cmds.into_iter().flatten().any(|cmd| {
            cmd.get_arguments()
                .any(|arg| arg.get_long() == Some(long) && arg.get_action().takes_values())
        })
    };
    let short_takes_value = |stage: u8, short: char| -> bool {
        let cmds = [
            Some(command),
            (stage >= 1).then_some(journal_cmd).flatten(),
            (stage >= 2).then_some(reopen_cmd).flatten(),
        ];
        cmds.into_iter().flatten().any(|cmd| {
            cmd.get_arguments()
                .any(|arg| arg.get_short() == Some(short) && arg.get_action().takes_values())
        })
    };

    let mut stage: u8 = 0;
    let mut actor_session: Option<String> = None;
    let mut filter_session: Option<String> = None;
    let mut iter = args.into_iter();
    while let Some(raw) = iter.next() {
        let arg = raw.as_ref();
        if arg == "--" {
            break;
        }
        if let Some(rest) = arg.strip_prefix("--") {
            let (name, attached) = match rest.split_once('=') {
                Some((name, value)) => (name, Some(value.to_string())),
                None => (rest, None),
            };
            if name == "session" {
                let value = attached.or_else(|| iter.next().map(|v| v.as_ref().to_string()));
                if stage >= 2 {
                    filter_session = value;
                } else {
                    actor_session = value;
                }
            } else if attached.is_none() && option_takes_value(stage, name) {
                let _ = iter.next();
            }
            continue;
        }
        if arg.starts_with('-') && arg.len() > 1 {
            let mut chars = arg[1..].chars();
            while let Some(ch) = chars.next() {
                if short_takes_value(stage, ch) {
                    if chars.as_str().is_empty() {
                        let _ = iter.next();
                    }
                    break;
                }
            }
            continue;
        }
        match stage {
            0 if arg == "journal" => stage = 1,
            1 if arg == "reopen" => stage = 2,
            _ => {}
        }
    }
    (actor_session, filter_session)
}

/// Name the attached form when the unknown argument was meant as the value of
/// the long option typed before it.
///
/// A value that starts with `-` reads as the next option, so `--evidence
/// "--at ..."` leaves `--at ...` unknown, and clap's tips (a similarly spelled
/// option, or `-- --at ...`) pass it as something else. Attached with `=`, it
/// is the option's value.
fn hyphenated_value_tip(args: &[String], invalid: &str, root: &clap::Command) -> Option<String> {
    let position = args.iter().position(|arg| arg == invalid)?;
    let (option, before) = args[..position].split_last()?;
    let long = option
        .strip_prefix("--")
        .filter(|name| !name.is_empty() && !name.contains('='))?;
    let mut command = root.clone();
    command.build();
    for arg in before {
        if let Some(subcommand) = command.find_subcommand(arg).cloned() {
            command = subcommand;
        }
    }
    let takes_value = command
        .get_arguments()
        .any(|arg| arg.get_long() == Some(long) && arg.get_action().takes_values());
    if !takes_value {
        return None;
    }
    Some(format!(
        "'{option}' takes a value; to pass one that starts with '-', attach it: '{option}={invalid}'"
    ))
}

/// Walk `args` against a built clap command tree to locate the invoked
/// subcommand path, honoring flags that consume the next argument.
fn resolve_invoked_subcommand<'a>(
    root: &'a clap::Command,
    args: &[String],
) -> (Vec<&'a str>, &'a clap::Command) {
    let mut path = vec!["arc"];
    let mut current = root;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--" {
            break;
        }
        if let Some(rest) = arg.strip_prefix("--") {
            let (name, attached) = match rest.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (rest, None),
            };
            let found = current
                .get_arguments()
                .find(|opt| opt.get_long() == Some(name));
            match found {
                Some(opt) => {
                    if attached.is_none() && opt.get_action().takes_values() {
                        let _ = iter.next();
                    }
                    continue;
                }
                None => break,
            }
        }
        if arg.starts_with('-') && arg.len() > 1 {
            let mut known = true;
            let mut chars = arg[1..].chars();
            while let Some(ch) = chars.next() {
                match current
                    .get_arguments()
                    .find(|opt| opt.get_short() == Some(ch))
                {
                    Some(opt) => {
                        if opt.get_action().takes_values() {
                            if chars.as_str().is_empty() {
                                let _ = iter.next();
                            }
                            break;
                        }
                    }
                    None => {
                        known = false;
                        break;
                    }
                }
            }
            if known {
                continue;
            }
            break;
        }
        if let Some(child) = current
            .get_subcommands()
            .find(|sub| sub.get_name() == arg || sub.get_all_aliases().any(|alias| alias == arg))
        {
            path.push(child.get_name());
            current = child;
        } else if !current.has_subcommands() {
            continue;
        } else {
            break;
        }
    }
    (path, current)
}

fn suggest_nearest<'a>(needle: &str, candidates: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    let needle = needle.trim();
    if needle.len() < 2 {
        return None;
    }
    let max_dist = if needle.len() >= 7 { 3 } else { 2 };
    let mut best: Option<(usize, &str)> = None;
    for candidate in candidates {
        if candidate.is_empty() || candidate == needle {
            continue;
        }
        let dist = strsim::damerau_levenshtein(needle, candidate);
        if dist == 0 || dist > max_dist {
            continue;
        }
        if best.is_none_or(|(best_dist, best_name)| {
            dist < best_dist || (dist == best_dist && candidate < best_name)
        }) {
            best = Some((dist, candidate));
        }
    }
    best.map(|(_, name)| name)
}

fn is_misleading_dash_tip(line: &str) -> bool {
    line.contains("to pass '") && line.contains("as a value, use '-- ")
}

fn canonical_usage_line(command: &clap::Command) -> String {
    let usage = command.clone().render_usage().to_string();
    usage.trim_end().to_string()
}

fn help_hint_for_path(path: &[&str]) -> String {
    format!("Run `{} --help` or `arc guide`.", path.join(" "))
}

/// Format clap usage errors without misleading `-- --flag` tips, adding a
/// nearest-match suggestion on the invoked subcommand, canonical usage, and an
/// exact help pointer.
fn format_usage_error(
    error: &clap::Error,
    args: &[String],
    root: &clap::Command,
) -> Option<String> {
    use clap::error::{ContextKind, ContextValue, ErrorKind};
    let mut built = root.clone();
    built.build();
    let kind = error.kind();
    let (path, subcmd) = resolve_invoked_subcommand(&built, args);
    match kind {
        ErrorKind::InvalidSubcommand => {
            let typed_top = args.first().map(String::as_str);
            if path.len() == 1 {
                if let Some(redirect) = nested_subcommand_path(typed_top) {
                    let mut target = &built;
                    for segment in redirect.split_whitespace() {
                        if let Some(child) = target.find_subcommand(segment) {
                            target = child;
                        }
                    }
                    let usage = canonical_usage_line(target);
                    return Some(format!(
                        "error: unrecognized subcommand '{}'\n\n  tip: it lives under another command: 'arc {redirect}'\n\n{usage}\n\nRun `arc {redirect} --help` or `arc guide`.\n",
                        typed_top.unwrap_or("")
                    ));
                }
            }
            let invalid = match error.get(ContextKind::InvalidSubcommand) {
                Some(ContextValue::String(name)) => name.as_str(),
                _ => return None,
            };
            let candidates = subcmd
                .get_subcommands()
                .filter(|sub| !sub.is_hide_set() && sub.get_name() != "help")
                .flat_map(|sub| std::iter::once(sub.get_name()).chain(sub.get_visible_aliases()));
            let mut out = format!("error: unrecognized subcommand '{invalid}'\n");
            if let Some(suggestion) = suggest_nearest(invalid, candidates) {
                out.push_str(&format!(
                    "\n  tip: a similar subcommand exists: '{suggestion}'\n"
                ));
            }
            out.push_str(&format!(
                "\n{}\n\n{}\n",
                canonical_usage_line(subcmd),
                help_hint_for_path(&path)
            ));
            Some(out)
        }
        ErrorKind::UnknownArgument => {
            let invalid = match error.get(ContextKind::InvalidArg) {
                Some(ContextValue::String(name)) => name.as_str(),
                _ => return None,
            };
            let mut out = format!("error: unexpected argument '{invalid}' found\n");
            if invalid.starts_with('-') {
                if let Some(tip) = hyphenated_value_tip(args, invalid, &built) {
                    out.push_str(&format!("\n  tip: {tip}\n"));
                } else if let Some(raw_long) = invalid.strip_prefix("--") {
                    let flag_name = raw_long.split('=').next().unwrap_or(raw_long);
                    let candidates = subcmd
                        .get_arguments()
                        .filter(|arg| !arg.is_hide_set())
                        .filter_map(|arg| arg.get_long())
                        .chain(
                            subcmd
                                .get_arguments()
                                .filter(|arg| !arg.is_hide_set())
                                .filter_map(|arg| arg.get_visible_aliases())
                                .flatten(),
                        );
                    if let Some(suggestion) = suggest_nearest(flag_name, candidates) {
                        out.push_str(&format!(
                            "\n  tip: a similar argument exists: '--{suggestion}'\n"
                        ));
                    }
                }
            }
            out.push_str(&format!(
                "\n{}\n\n{}\n",
                canonical_usage_line(subcmd),
                help_hint_for_path(&path)
            ));
            Some(out)
        }
        ErrorKind::MissingRequiredArgument => {
            let rendered = error.render().to_string();
            let mut header_lines = Vec::new();
            for line in rendered.lines() {
                if line.starts_with("Usage:") || line.starts_with("For more information") {
                    break;
                }
                if is_misleading_dash_tip(line) {
                    continue;
                }
                header_lines.push(line);
            }
            while header_lines
                .last()
                .is_some_and(|line| line.trim().is_empty())
            {
                header_lines.pop();
            }
            let mut out = header_lines.join("\n");
            out.push_str(&format!(
                "\n\n{}\n\n{}\n",
                canonical_usage_line(subcmd),
                help_hint_for_path(&path)
            ));
            Some(out)
        }
        _ => {
            let rendered = error.render().to_string();
            if rendered.lines().any(is_misleading_dash_tip) {
                let filtered: Vec<&str> = rendered
                    .lines()
                    .filter(|line| !is_misleading_dash_tip(line))
                    .collect();
                Some(format!("{}\n", filtered.join("\n")))
            } else {
                None
            }
        }
    }
}

fn bare_group_name(cmd: &Cmd) -> Option<&'static str> {
    match cmd {
        Cmd::Replica { cmd: None } => Some("replica"),
        Cmd::Replica {
            cmd: Some(ReplicaCmd::Bundle { cmd: None }),
        } => Some("replica bundle"),
        Cmd::Receipt { cmd: None } => Some("receipt"),
        Cmd::External { cmd: None } => Some("external"),
        Cmd::Slots { command: None } => Some("slots"),
        Cmd::Fork { command: None } => Some("fork"),
        Cmd::History { cmd: None } => Some("history"),
        Cmd::Rewrite { cmd: None } => Some("rewrite"),
        Cmd::Candidate { cmd: None } => Some("candidate"),
        Cmd::Context { cmd: None } => Some("context"),
        Cmd::Pass { cmd: None } => Some("pass"),
        Cmd::Checkpoint { cmd: None } => Some("checkpoint"),
        Cmd::Run { cmd: None } => Some("run"),
        Cmd::Run {
            cmd: Some(RunCmd::Cost { cmd: None }),
        } => Some("run cost"),
        Cmd::Cost { cmd: None } => Some("cost"),
        Cmd::ReviewLadder { cmd: None } => Some("review-ladder"),
        Cmd::Rounds { cmd: None } => Some("rounds"),
        Cmd::Rounds {
            cmd: Some(RoundsCmd::Ladder { cmd: None }),
        } => Some("rounds ladder"),
        Cmd::Rounds {
            cmd: Some(RoundsCmd::External { cmd: None }),
        } => Some("rounds external"),
        Cmd::Rounds {
            cmd: Some(RoundsCmd::Pass { cmd: None }),
        } => Some("rounds pass"),
        Cmd::Policy { cmd: None } => Some("policy"),
        Cmd::Forge { cmd: None } => Some("forge"),
        Cmd::Sandbox { cmd: None } => Some("sandbox"),
        Cmd::Ledger { cmd: None } => Some("ledger"),
        Cmd::Hooks { cmd: None } => Some("hooks"),
        Cmd::Instructions { cmd: None } => Some("instructions"),
        Cmd::Workspace { cmd: None } => Some("workspace"),
        Cmd::Journal { cmd: None, .. } => Some("journal"),
        _ => None,
    }
}

fn render_group_map(group: &str) -> String {
    if group == "journal" {
        return [
            "arc journal: cross-harness project and operator journals over plain Markdown",
            "  Scope: pass --global for the operator journal from any directory.",
            "",
            "  Setup        dir, bind, doctor, stamp, scaffolds",
            "  Write        note, feature-request, todo, handoff, link-handoff, plan,",
            "               conclusion, decision, incident, memory, later, review, feedback, log, spool",
            "  Read         catchup, open, list, inventory, show, latest, memories, filed, events, render",
            "  Questions    discussion, question, questions, answer, suggest, position, delivered",
            "  Evidence     source, source-attach, evidence, verified, published, checkpoint, reconcile",
            "  Pins         pin, unpin, pins",
            "  Lifecycle    consume, reopen, park, unpark, transition, promote,",
            "               archive, unarchive, relocate, redact",
            "  Amendments   correct, retract, reattribute, rebind, export, import",
            "  Spaces       lane, workbench",
            "",
            "Run `arc journal <command> -h` for usage.",
        ]
        .join("\n");
    }
    let mut root = cli_command();
    root.build();
    let mut subcmd = &root;
    for segment in group.split_whitespace() {
        let Some(next) = subcmd.find_subcommand(segment) else {
            return format!("Run `arc {group} -h` for usage.");
        };
        subcmd = next;
    }
    let heading = subcmd
        .get_about()
        .map(|about| format!("arc {group}: {about}"))
        .unwrap_or_else(|| format!("arc {group}"));
    let children: Vec<_> = subcmd
        .get_subcommands()
        .filter(|child| !child.is_hide_set() && child.get_name() != "help")
        .collect();
    let width = children
        .iter()
        .map(|child| child.get_name().len())
        .max()
        .unwrap_or(0)
        .max(8);
    let mut lines = vec![heading, String::new()];
    for child in children {
        let name = child.get_name();
        let desc = child
            .get_about()
            .map(|about| about.to_string())
            .unwrap_or_default();
        let max_desc = 96usize.saturating_sub(width + 4);
        let desc = truncate_at_word(&desc, max_desc);
        if desc.is_empty() {
            lines.push(format!("  {name}"));
        } else {
            lines.push(format!("  {name:<width$}  {desc}"));
        }
    }
    lines.push(String::new());
    lines.push(format!("Run `arc {group} <command> -h` for usage."));
    lines.join("\n")
}

fn truncate_at_word(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars || max_chars <= 3 {
        return text.to_string();
    }
    let slice: String = text.chars().take(max_chars - 3).collect();
    let trimmed = match slice.rfind(' ') {
        Some(idx) if idx > max_chars / 3 => &slice[..idx],
        _ => slice.as_str(),
    };
    format!(
        "{}...",
        trimmed
            .trim_end_matches(|ch: char| ch.is_whitespace() || ch == ',' || ch == ';' || ch == ':')
    )
}

fn is_allow_ndjson(cmd: &Option<Cmd>) -> bool {
    matches!(
        cmd,
        Some(Cmd::Events {
            follow: false,
            event_id: None,
            ..
        }) | Some(Cmd::Journal {
            cmd: Some(journal::JournalCmd::Events { .. }),
            ..
        })
    )
}

fn is_json_by_default(cmd: &Option<Cmd>) -> bool {
    matches!(
        cmd,
        Some(Cmd::Status { line: false, .. })
            | Some(Cmd::Resume { .. })
            | Some(Cmd::Config {
                check_writable: false,
                ..
            })
            | Some(Cmd::Receipt {
                cmd: Some(ReceiptCmd::Template { .. }),
            })
            | Some(Cmd::Forge {
                cmd: Some(ForgeCmd::Observe { example: true, .. }),
            })
            | Some(Cmd::Events { follow: false, .. })
            | Some(Cmd::Journal {
                cmd: Some(journal::JournalCmd::Events { .. }),
                ..
            })
    )
}

fn selector_refusal(
    cmd: &Option<Cmd>,
    get_path: Option<&str>,
    field_list: Option<&str>,
    reads_only: bool,
    json_requested: bool,
) -> Option<String> {
    let flag = match (get_path, field_list) {
        (Some(_), _) => "--get",
        (_, Some(_)) => "--fields",
        (None, None) => return None,
    };
    let streaming = matches!(
        cmd,
        Some(Cmd::Watch { .. })
            | Some(Cmd::Workspace {
                cmd: Some(WorkspaceCmd::Watch { .. }),
            })
            | Some(Cmd::Events { follow: true, .. })
    );
    if streaming {
        return Some(format!("{flag} does not support streaming output"));
    }
    if cmd.as_ref().and_then(bare_group_name).is_some() {
        return Some(format!("{flag} requires JSON output (pass --json)"));
    }
    if matches!(cmd, Some(Cmd::Status { line: true, .. })) {
        return Some(format!("{flag} requires JSON output (not --line)"));
    }
    if !reads_only && !is_json_by_default(cmd) && !json_requested {
        return Some(format!("{flag} requires JSON output (pass --json)"));
    }
    None
}

fn capture_stdout<T>(f: impl FnOnce() -> T) -> Result<(T, Vec<u8>)> {
    use std::io::{Read, Write};
    use std::os::unix::io::FromRawFd;

    struct StdoutGuard {
        saved_fd: libc::c_int,
    }
    impl Drop for StdoutGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = libc::dup2(self.saved_fd, libc::STDOUT_FILENO);
                let _ = libc::close(self.saved_fd);
            }
        }
    }

    let _ = std::io::stdout().flush();
    // Set O_CLOEXEC on both the saved stdout copy and the pipe ends so child
    // processes spawned during a command never inherit the caller's real stdout
    // or the capture pipe's read end (which would otherwise hang command
    // substitution if a detached grandchild outlives the child).
    let saved_fd = unsafe { libc::fcntl(libc::STDOUT_FILENO, libc::F_DUPFD_CLOEXEC, 0) };
    if saved_fd < 0 {
        anyhow::bail!("cannot duplicate stdout for JSON selection");
    }
    let mut fds = [0 as libc::c_int; 2];
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        unsafe {
            let _ = libc::close(saved_fd);
        }
        anyhow::bail!("cannot open pipe for JSON selection");
    }
    if unsafe { libc::dup2(fds[1], libc::STDOUT_FILENO) } < 0 {
        unsafe {
            let _ = libc::close(fds[0]);
            let _ = libc::close(fds[1]);
            let _ = libc::close(saved_fd);
        }
        anyhow::bail!("cannot redirect stdout for JSON selection");
    }
    unsafe {
        let _ = libc::close(fds[1]);
    }
    let mut reader = unsafe { std::fs::File::from_raw_fd(fds[0]) };
    let handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = reader.read_to_end(&mut buf);
        buf
    });
    let outcome = {
        let _guard = StdoutGuard { saved_fd };
        let value = f();
        let _ = std::io::stdout().flush();
        value
    };
    let captured = handle.join().unwrap_or_default();
    Ok((outcome, captured))
}

/// A contribution flag must not consume a repository change reference as
/// its identity value, including when that leaves a required positional empty.
fn refuse_change_role_values(matches: &ArgMatches) -> Result<(), clap::Error> {
    let Some((command, options)) = matches.subcommand() else {
        return Ok(());
    };
    if !matches!(command, "begin" | "roles" | "brief") {
        return Ok(());
    }
    let names: &[&str] = if command == "brief" {
        &["planned_by"]
    } else {
        &["planned_by", "orchestrated_by"]
    };
    let values: Vec<_> = names
        .iter()
        .flat_map(|name| {
            options
                .get_many::<String>(name)
                .into_iter()
                .flatten()
                .map(move |value| (*name, value))
        })
        .filter(|(_, value)| ids::validate_id_component(value.trim()).is_ok())
        .collect();
    if values.is_empty() {
        return Ok(());
    }
    if let Some(prefix) = matches
        .get_one::<String>("sandbox")
        .filter(|p| !p.is_empty())
    {
        std::env::set_var(config::SANDBOX_VAR, prefix);
    }
    let store = std::env::current_dir()
        .ok()
        .and_then(|cwd| store::Store::resolve_root(&cwd).ok())
        .and_then(|root| store::Store::open_at(&root).ok().flatten());
    let Some(store) = store else {
        return Ok(());
    };
    for (name, value) in values {
        if store.resolve_change(value.trim()).is_ok() {
            let flag = name.replace('_', "-");
            return Err(clap::Error::raw(
                clap::error::ErrorKind::ValueValidation,
                format!(
                    "--{flag} value {value:?} names a change of this repository; \
                     put the change first, or write --{flag}=<value> with a contribution coordinate"
                ),
            ));
        }
    }
    Ok(())
}

fn typed_on_command_line(matches: Option<&ArgMatches>, id: &str) -> bool {
    matches.and_then(|matches| matches.value_source(id)) == Some(ValueSource::CommandLine)
}

fn main() {
    // Rust ignores SIGPIPE by default, so a downstream reader closing the
    // pipe (`arc list --format compact | head`) surfaces as a panic on the
    // next write instead of a clean exit. arc is a pipeline citizen and must
    // die silently like git or cat, so restore the default SIGPIPE
    // disposition before any output can be produced.
    const SIGPIPE: i32 = 13;
    const SIG_DFL: usize = 0;
    extern "C" {
        fn signal(signum: i32, handler: usize) -> usize;
    }
    unsafe {
        signal(SIGPIPE, SIG_DFL);
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new(slots::HOLDER)) {
        slots::holder_main();
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new(exclusive::WAITER)) {
        exclusive::waiter_main();
    }
    gate_work::begin_invocation();
    perf::start();
    let invocation = (|| -> Result<()> {
        let cwd = gitio::invocation_directory(&std::env::current_dir()?)?;
        std::env::set_current_dir(cwd)?;
        Ok(())
    })();
    if let Err(error) = invocation {
        eprintln!("error: {error:#}");
        perf::emit(perf::Outcome::Error, Some(1));
        std::process::exit(1);
    }

    let parsed = match parse_cli() {
        Ok(parsed) => parsed,
        Err(error) => {
            let args: Vec<String> = std::env::args_os()
                .skip(1)
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect();
            match format_usage_error(&error, &args, &cli_command()) {
                Some(message) => {
                    eprint!("{message}");
                }
                None => {
                    error.print().ok();
                }
            }
            let code = error.exit_code();
            perf::emit(
                if code == 0 {
                    perf::Outcome::Exited
                } else {
                    perf::Outcome::Usage
                },
                Some(code),
            );
            std::process::exit(code);
        }
    };
    let ParsedCli {
        cli,
        reads_only,
        json_requested,
    } = parsed;
    let get_selector = cli.get.clone();
    let fields_selector = cli.fields.clone();
    if let Some(reason) = selector_refusal(
        &cli.cmd,
        get_selector.as_deref(),
        fields_selector.as_deref(),
        reads_only,
        json_requested,
    ) {
        eprintln!("error: {reason}");
        perf::emit(perf::Outcome::Usage, Some(2));
        std::process::exit(2);
    }
    let allow_ndjson = is_allow_ndjson(&cli.cmd);
    let result = if get_selector.is_some() || fields_selector.is_some() {
        match capture_stdout(|| run(cli, reads_only)) {
            Ok((outcome, captured)) => outcome.and_then(|code| {
                match project::select_bytes(
                    &captured,
                    get_selector.as_deref(),
                    fields_selector.as_deref(),
                    allow_ndjson,
                    code,
                )? {
                    project::SelectedBytes::Lines(lines) => {
                        for line in lines {
                            println!("{line}");
                        }
                        Ok(code)
                    }
                    project::SelectedBytes::EmptyNonZero => Ok(code),
                    project::SelectedBytes::NotJson(reason) => {
                        eprintln!("error: {reason}");
                        Ok(if code != 0 { code } else { 2 })
                    }
                }
            }),
            Err(error) => Err(error),
        }
    } else {
        run(cli, reads_only)
    };
    gitio::close_object_readers();
    store::write_read_counts();
    // A command may have reported an interrupted child as one failure among
    // others and gone on; the signal still ends arc.
    let result = result.and_then(|code| interruption::check().map(|()| code).map_err(Into::into));
    match result {
        Ok(code) => {
            perf::emit(perf::Outcome::Exited, Some(code));
            std::process::exit(code)
        }
        Err(e) => {
            eprintln!("error: {e:#}");
            if let Some(interrupted) = e.downcast_ref::<interruption::Interrupted>() {
                perf::emit(perf::Outcome::Interrupted, Some(interrupted.exit_code()));
                interrupted.end_process();
            }
            let refused = e.downcast_ref::<import_authorization::Refusal>().is_some();
            if refused {
                eprintln!("Read: arc guide replicas");
            }
            let code = if refused { 18 } else { 1 };
            perf::emit(perf::Outcome::Error, Some(code));
            std::process::exit(code);
        }
    }
}

/// Resolve the shared workspace scope flags into the one selection the scoped
/// workspace projections read, so `--under` and `--here` mean the same thing
/// in `inbox` and `backlog`.
fn workspace_scope(under: Option<PathBuf>, here: bool) -> Result<commands::WorkspaceScope> {
    match (under, here) {
        (Some(path), false) => Ok(commands::WorkspaceScope::Under(path)),
        (None, true) => Ok(commands::WorkspaceScope::Under(std::env::current_dir()?)),
        (None, false) => Ok(commands::WorkspaceScope::Global),
        (Some(_), true) => unreachable!("clap rejects conflicting scopes"),
    }
}

fn run(cli: Cli, reads_only: bool) -> Result<i32> {
    // Export the prefix before anything resolves a path, so the flag and the
    // variable are one input and every command arc runs inherits the sandbox.
    if let Some(prefix) = cli.sandbox.as_deref().filter(|value| !value.is_empty()) {
        std::env::set_var(config::SANDBOX_VAR, prefix);
    }
    let role = ExecutionRole::parse(cli.role.as_deref())?;
    // No subcommand is not an error: it is the request to be oriented.
    let Some(cmd) = cli.cmd else {
        guide::print();
        return Ok(0);
    };
    // An implementer cannot resolve even one finding. Refuse before opening input.
    let batch = match &cmd {
        Cmd::Resolve {
            batch_json: Some(source),
            ..
        } if role != ExecutionRole::Implementer => commands::review::read_resolutions(source)?,
        _ => Vec::new(),
    };
    if let Some((command, required)) = role_refusal(role, &cmd, &batch) {
        if let Cmd::Accept(args)
        | Cmd::Replica {
            cmd: Some(ReplicaCmd::Accept(args)),
        } = &cmd
        {
            return commands::accept_role_refusal(
                &args.publisher,
                &args.received_sha256,
                args.json,
                role.as_str(),
            );
        }
        eprintln!(
            "role refusal: {} may not {command} (requires {required})",
            role.as_str()
        );
        eprintln!("Read: arc guide identity");
        return Ok(9);
    }

    if let Cmd::Guide { topic, all, search } = &cmd {
        guide::show(topic.as_deref(), *all, search.as_deref(), cli_command())?;
        return Ok(0);
    }
    if let Some(group) = bare_group_name(&cmd) {
        println!("{}", render_group_map(group));
        return Ok(0);
    }
    let json_selected = cli.get.is_some() || cli.fields.is_some();
    let cwd = std::env::current_dir()?;
    // The environment is read here rather than through clap's `env`, so that
    // the flag and the variable stay distinguishable even when they carry the
    // same value.
    let from_env = std::env::var("ARC_ACTOR")
        .ok()
        .filter(|value| !value.trim().is_empty());
    let git_user = || {
        gitio::git(&cwd, &["config", "user.name"])
            .ok()
            .map(|name| name.trim().to_string())
            .filter(|name| !name.is_empty())
    };
    let needs_git_actor_fallback = !matches!(
        &cmd,
        Cmd::List { .. }
            | Cmd::DebtList(_)
            | Cmd::Inbox { .. }
            | Cmd::Catchup { .. }
            | Cmd::Ledger { .. }
            | Cmd::Events { .. }
    );
    let (mut actor, mut actor_source) =
        match (cli.actor.filter(|value| !value.trim().is_empty()), from_env) {
            (Some(declared), _) => (declared, ActorSource::Flag),
            (None, Some(declared)) => (declared, ActorSource::Env),
            (None, None) if needs_git_actor_fallback => match git_user() {
                Some(name) => (name, ActorSource::GitFallback),
                None => (String::new(), ActorSource::Absent),
            },
            (None, None) => (String::new(), ActorSource::Absent),
        };
    let mut harness = cli.harness;
    let mut session = cli.session;
    // An empty --model is the same as absent.
    let from_env = std::env::var("ARC_MODEL")
        .ok()
        .filter(|value| !value.trim().is_empty());
    let (model, model_source) = match (cli.model.filter(|value| !value.trim().is_empty()), from_env)
    {
        (Some(model), _) => (Some(model), Some(model::ModelSource::Flag)),
        (None, Some(model)) => (Some(model), Some(model::ModelSource::Env)),
        _ => (None, None),
    };
    let invoker_attribution = std::sync::Arc::new(std::sync::OnceLock::new());
    let subagent_diagnostic = std::sync::Arc::new(std::sync::OnceLock::new());
    // `arc env` detects for itself. Startup uses only supplied identity so
    // an automatic read never opens recordings or prints detection errors.
    // Other commands report configuration failures and leave detection off.
    let detect = (harness.is_none() || session.is_none())
        && !matches!(
            cmd,
            Cmd::Env
                | Cmd::Resume { startup: true, .. }
                | Cmd::Catchup { startup: true, .. }
                | Cmd::Ledger { .. }
        )
        && match config::load() {
            Ok(config) => config.identity_detect,
            Err(error) => {
                eprintln!(
                    "warning: identity detection is off: cannot load the arc configuration: {error:#}"
                );
                false
            }
        };
    if detect {
        // A process carrying several harnesses' session variables and no
        // ancestry that names the owner records no identity at all: picking
        // one by list position is how work gets attributed to a thread that
        // was only supervising.
        if let context::Detection::Resolved(detected) = context::detect_identity() {
            if harness
                .as_deref()
                .is_none_or(|explicit| explicit == detected.harness)
            {
                harness.get_or_insert(detected.harness.clone());
                // A harness recognized without its cooperation carries no
                // session id; recording the harness alone is the honest half
                // of the detection, not a partial failure.
                if let Some(detected_session) = &detected.session {
                    if session.is_none() {
                        session = Some(detected_session.id.clone());
                    }
                    // Detection's store answer, verdict included, is this
                    // recorder's attribution when it is about the session
                    // the invocation records. A declared session that differs
                    // gets its own store answer at the first write.
                    if session.as_deref() == Some(detected_session.id.as_str()) {
                        let _ = subagent_diagnostic.set(detected.subagent_diagnostic.clone());
                        let _ = invoker_attribution.set(context::model_attribution(
                            model.as_deref(),
                            model_source,
                            Some(*detected),
                        ));
                    }
                }
            }
        }
    }
    // The session a command runs in names the acting agent better than the
    // checkout's Git identity does, which is kept as the operator instead.
    let mut operator = None;
    if matches!(actor_source, ActorSource::GitFallback | ActorSource::Absent) {
        let known = |value: &Option<String>| value.clone().filter(|value| !value.trim().is_empty());
        if let (Some(harness), Some(session)) = (known(&harness), known(&session)) {
            actor = format!("{harness}:{session}");
            actor_source = ActorSource::Derived;
            operator = git_user();
        }
    }
    let ctx = Ctx {
        cwd,
        reads_only,
        actor,
        actor_source,
        operator,
        fallback_announced: std::sync::atomic::AtomicBool::new(false),
        harness,
        session,
        session_link: cli.session_link.filter(|value| !value.trim().is_empty()),
        model,
        model_source,
        invoker_attribution,
        subagent_diagnostic,
        subagent_warning_announced: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        model_attribution: Default::default(),
        model_unavailable_announced: Default::default(),
        // An empty --on-behalf-of is the same as absent: today's behavior.
        on_behalf_of: cli.on_behalf_of.filter(|value| !value.trim().is_empty()),
        for_partner_repo: false,
        ignored_cross_repo_lands_with: std::collections::BTreeSet::new(),
    };

    // Neighbouring commands take the change as a flag, so `--change` works
    // wherever the positional is optional rather than being guessed at against
    // clap's nearest-option suggestion.
    let flag_change = cli.change;
    // The change a command was pointed at, however it was spelled. Two
    // spellings naming different changes is a mistake, not a precedence
    // question — but a slug, an ID, and a unique prefix of one change are one
    // reference, so they are compared after resolution.
    let select = |positional: Option<String>| -> Result<Option<String>> {
        let (Some(positional), Some(flag)) = (&positional, &flag_change) else {
            return Ok(positional.or_else(|| flag_change.clone()));
        };
        let store = ctx.store()?;
        let (left, right) = (
            store.resolve_change(positional)?,
            store.resolve_change(flag)?,
        );
        if left != right {
            bail!("change given twice and they disagree: {positional:?} as an argument, {flag:?} as --change");
        }
        Ok(Some(left))
    };
    let infer = |change: Option<&str>| -> Result<String> {
        let selected = select(change.map(str::to_string))?;
        let store = ctx.store()?;
        context::resolve_change_or_infer(&store, &ctx.cwd, selected.as_deref())
    };
    // Which store a subject positional addresses. Only an explicit name can
    // be an artifact: an omitted subject is inferred from the branch, and a
    // branch names a change.
    let artifact = |ctx: &Ctx, subject: Option<&str>| -> Result<Option<String>> {
        subject
            .map(|subject| journal::artifact_subject(&ctx.cwd, subject))
            .transpose()
            .map(Option::flatten)
    };
    // A hook records no identity and never fails a commit, so it is the one
    // writer the placeholder refusal leaves alone.
    if !reads_only && !matches!(cmd, Cmd::HookRun { .. }) {
        ctx.ensure_fresh_identity()?;
    }

    match cmd {
        Cmd::Begin {
            planned_by,
            orchestrated_by,
            slug,
            title,
            profile,
            target,
            base,
            branch,
            worktree,
            no_worktree,
            slot,
            adopt,
            blocked_by,
            tag,
            from_journal,
            plan,
            items,
            from_fork,
            dangerous,
            iterating,
            review_rounds,
            final_round_max_lines,
        } => {
            commands::begin(
                &ctx,
                &slug,
                title,
                &profile,
                target,
                base,
                branch,
                worktree,
                no_worktree,
                slot,
                adopt,
                blocked_by,
                tag,
                from_journal,
                plan,
                items,
                from_fork,
                dangerous,
                iterating,
                review_rounds,
                final_round_max_lines,
                cli.role.as_deref(),
                planned_by,
                orchestrated_by,
            )?;
            Ok(0)
        }
        Cmd::Roles {
            change,
            planned_by,
            orchestrated_by,
            withdraw,
            after_integration,
            commit,
            range,
            withdraw_correction,
            reason,
            show,
            json,
        } => {
            commands::roles::record(
                &ctx,
                commands::roles::RolesArgs {
                    change,
                    planned_by,
                    orchestrated_by,
                    withdraw,
                    after_integration,
                    commit,
                    range,
                    withdraw_correction,
                    reason,
                    show,
                    json,
                },
            )?;
            Ok(0)
        }
        Cmd::Trailers {
            change,
            commit,
            json,
        } => {
            commands::roles::print(&ctx, &change, commit.as_deref(), json)?;
            Ok(0)
        }
        Cmd::List {
            open,
            status,
            target,
            tag,
            verdict,
            actor,
            harness,
            commit,
            forge,
            debt,
            importance,
            min_importance,
            kind,
            production_session,
            author,
            since,
            packet,
            provisional,
            json,
            format,
        } => {
            let want_json = json || matches!(format, ListFormat::Json);
            let has_debt_only = !kind.is_empty()
                || !production_session.is_empty()
                || !author.is_empty()
                || since.is_some()
                || packet;
            let has_query_filters = status.is_some()
                || target.is_some()
                || !tag.is_empty()
                || verdict.is_some()
                || actor.is_some()
                || harness.is_some()
                || forge.is_some()
                || provisional;
            if let Some(commit) = commit {
                if open
                    || debt
                    || has_debt_only
                    || has_query_filters
                    || !importance.is_empty()
                    || min_importance.is_some()
                {
                    bail!("--commit cannot be combined with other list filters");
                }
                commands::query_commit(&ctx, &commit, want_json)?;
            } else if debt && !has_query_filters && !open {
                use clap::{Args as _, FromArgMatches as _};
                let mut argv = vec!["debt-list".to_string()];
                for rank in &importance {
                    argv.push("--importance".to_string());
                    argv.push(rank.as_str().to_string());
                }
                if let Some(rank) = min_importance {
                    argv.push("--min-importance".to_string());
                    argv.push(rank.as_str().to_string());
                }
                for item in &kind {
                    argv.push("--kind".to_string());
                    argv.push(item.as_str().to_string());
                }
                for id in &production_session {
                    argv.push("--production-session".to_string());
                    argv.push(id.clone());
                }
                for model in &author {
                    argv.push("--author".to_string());
                    argv.push(model.clone());
                }
                if let Some(ts) = since {
                    argv.push("--since".to_string());
                    argv.push(ts.to_rfc3339());
                }
                if want_json {
                    argv.push("--json".to_string());
                }
                if packet {
                    argv.push("--packet".to_string());
                }
                let debt_cmd =
                    commands::debt_list::Args::augment_args(clap::Command::new("debt-list"));
                let debt_matches = debt_cmd.try_get_matches_from(argv)?;
                let debt_args = commands::debt_list::Args::from_arg_matches(&debt_matches)?;
                commands::debt_list::run(&ctx, debt_args)?;
            } else if has_query_filters || debt {
                if has_debt_only {
                    bail!(
                        "--kind, --production-session, --author, --since, and --packet apply to --debt list mode without other change-query filters"
                    );
                }
                if open && status.as_deref().is_some_and(|s| s != "open") {
                    bail!(
                        "--open conflicts with --status {}",
                        status.unwrap_or_default()
                    );
                }
                commands::query(
                    &ctx,
                    QueryArgs {
                        forge,
                        status: status.or_else(|| open.then(|| "open".to_string())),
                        target,
                        tags: tag,
                        verdict,
                        actor,
                        harness,
                        debt,
                        debt_importance: importance,
                        debt_min_importance: min_importance,
                        provisional,
                        json: want_json,
                    },
                )?;
            } else {
                commands::list(&ctx, open, json, format)?;
            }
            Ok(0)
        }
        Cmd::Query {
            status,
            target,
            tag,
            verdict,
            actor,
            harness,
            commit,
            forge,
            debt,
            importance,
            min_importance,
            provisional,
            json,
        } => {
            if let Some(commit) = commit {
                commands::query_commit(&ctx, &commit, json)?;
            } else {
                commands::query(
                    &ctx,
                    QueryArgs {
                        forge,
                        status,
                        target,
                        tags: tag,
                        verdict,
                        actor,
                        harness,
                        debt,
                        debt_importance: importance,
                        debt_min_importance: min_importance,
                        provisional,
                        json,
                    },
                )?;
            }
            Ok(0)
        }
        Cmd::Show {
            change,
            tag,
            json,
            at,
        } => {
            let change = if tag.is_empty() {
                Some(infer(change.as_deref())?)
            } else {
                // With --tag the command refuses a change; the flag has to
                // reach it to be refused.
                select(change)?
            };
            commands::show_selection(&ctx, role, change.as_deref(), tag, json, at.as_deref())?;
            Ok(0)
        }
        Cmd::Explain { change, at, json } => {
            let change = infer(change.as_deref())?;
            explain::explain(&ctx, &change, at.as_deref(), json)?;
            Ok(0)
        }
        Cmd::Log {
            change,
            reverse,
            oneline,
        } => {
            if oneline {
                eprintln!(
                    "tip: arc log already prints one line per ledger fact; \
                     for commits, use git log --oneline"
                );
            }
            let change = infer(change.as_deref())?;
            commands::log(&ctx, &change, reverse)?;
            Ok(0)
        }
        Cmd::Gates {
            cmd,
            since,
            gate,
            json,
        } => {
            if cmd.is_some() && (since.is_some() || gate.is_some()) {
                anyhow::bail!(
                    "--since and --gate apply to `arc gates` report, not its subcommands"
                );
            }
            match cmd {
                None => commands::gate_report(&ctx, json, since.as_deref(), gate.as_deref()),
                Some(GatesCmd::Admission {
                    action:
                        Some(AdmissionCmd::Cancel {
                            name,
                            request_id,
                            token,
                            project,
                            reason,
                            wait,
                            json: local,
                        }),
                    ..
                }) => commands::gate_admission_cancel(
                    &ctx,
                    &name,
                    &request_id,
                    &token,
                    project.as_deref(),
                    reason.as_deref(),
                    wait,
                    json || local,
                ),
                Some(GatesCmd::Admission {
                    action: None,
                    name,
                    json: local,
                }) => commands::gate_admission(name.as_deref(), json || local),
                Some(GatesCmd::Pair {
                    change,
                    gate,
                    preview: _,
                    execute,
                    checks,
                    check,
                    after,
                    seconds,
                    json: local,
                }) => commands::gate_pair(
                    &ctx,
                    commands::PairSelection {
                        change,
                        gate,
                        checks,
                        check,
                        after,
                        seconds,
                    },
                    execute.as_deref(),
                    json || local,
                ),
                Some(GatesCmd::Compare {
                    base,
                    head,
                    base_checks,
                    head_checks,
                    json: local,
                }) => commands::compare_gates(
                    &ctx,
                    &base,
                    &head,
                    [base_checks.as_deref(), head_checks.as_deref()],
                    json || local,
                ),
                Some(GatesCmd::Paths { json: paths_json }) => {
                    commands::gate_paths(&ctx, json || paths_json)
                }
                Some(GatesCmd::Raise {
                    gate,
                    total,
                    reason,
                }) => {
                    anyhow::ensure!(!json, "gates raise does not accept --json");
                    let reference = infer(None)?;
                    commands::raise_budget(&ctx, &reference, gate, total, &reason)
                }
                Some(GatesCmd::Suspend {
                    duration,
                    until,
                    reason,
                    gates,
                }) => {
                    anyhow::ensure!(!json, "gates suspend does not accept --json");
                    commands::suspend_budgets(
                        &ctx,
                        duration.as_deref(),
                        until.as_deref(),
                        &reason,
                        gates,
                    )
                }
                Some(GatesCmd::Resume) => {
                    anyhow::ensure!(!json, "gates resume does not accept --json");
                    commands::resume_budgets(&ctx)
                }
                Some(GatesCmd::Init { runs, publication }) => {
                    anyhow::ensure!(!json, "gates init does not accept --json");
                    commands::init_budgets(&ctx, runs, publication)
                }
                Some(GatesCmd::Over { change, gate }) => {
                    anyhow::ensure!(!json, "gates over does not accept --json");
                    commands::over_budgets(&ctx, change.as_deref(), gate.as_deref())
                }
                Some(GatesCmd::Measure {
                    runs,
                    gate,
                    concurrent,
                }) => {
                    anyhow::ensure!(!json, "gates measure does not accept --json");
                    commands::measure_gates(&ctx, runs, gate.as_deref(), concurrent)
                }
            }
        }
        Cmd::Stats {
            change,
            tag,
            all,
            by_model,
            reviews,
            since,
            until,
            provenance,
            round_trip,
            json,
        } => {
            // clap rejects the pair on the subcommand, but a global `--change`
            // placed before it never reaches that check.
            if all && (change.is_some() || tag.is_some()) {
                bail!("--all reports every change; it cannot be combined with --change or --tag");
            }
            let selection = match (change, tag) {
                (Some(change), None) => commands::StatsSelection::Change(change),
                (None, Some(tag)) => commands::StatsSelection::Tag(tag),
                (None, None) => commands::StatsSelection::All,
                // clap rejects the pair on the subcommand, but a global
                // `--change` placed before it never reaches that check.
                (Some(_), Some(_)) => bail!("--change and --tag are mutually exclusive"),
            };
            let view = match (by_model, reviews, provenance, round_trip) {
                (true, _, _, _) => commands::StatsView::ByModel { since, until },
                (_, true, _, _) => commands::StatsView::Reviews { since, until },
                (_, _, true, _) => commands::StatsView::Provenance,
                (_, _, _, true) => commands::StatsView::RoundTrip { since, until },
                _ => commands::StatsView::Changes { since, until },
            };
            commands::stats(&ctx, selection, json, view)?;
            Ok(0)
        }
        Cmd::Diff {
            change,
            patchset,
            stat,
            findings,
            between,
            since_approved,
            integrated,
            base,
            paths,
        } => {
            let change = infer(change.as_deref())?;
            commands::diff(
                &ctx,
                &change,
                commands::DiffArgs {
                    patchset,
                    stat,
                    findings,
                    between,
                    since_approved,
                    integrated,
                    base,
                    paths,
                },
            )?;
            Ok(0)
        }
        Cmd::Findings {
            change,
            format,
            json,
            audit,
        } => {
            let change = infer(change.as_deref())?;
            let format = if json {
                commands::FindingsFormat::Json
            } else {
                format
            };
            commands::findings(&ctx, &change, format, audit)?;
            Ok(0)
        }
        Cmd::Brief {
            planned_by,
            change,
            body,
            body_file,
            title,
            base,
            version,
            scaffold,
            plan_ref,
            plan,
            plan_slice,
            probes_json,
            probe,
            withdraw_probe,
            probe_budget,
            probe_timeout,
            probe_for,
            probe_overlay,
            caused_by,
            cause_note,
            must_read,
            json,
        } => {
            let change = infer(change.as_deref())?;
            commands::brief(
                &ctx,
                role,
                &change,
                body,
                body_file,
                title,
                base,
                version,
                scaffold,
                plan_ref,
                plan,
                plan_slice,
                probes_json,
                probe,
                withdraw_probe,
                probe_budget,
                probe_timeout,
                probe_for,
                probe_overlay,
                caused_by,
                cause_note,
                must_read,
                json,
                planned_by,
            )
        }
        Cmd::Changelog {
            change,
            category,
            body_file,
            none: _,
            reason,
            json,
            provenance,
            since,
            write,
            keep_unrecorded,
        } => commands::changelog(
            &ctx,
            role,
            select(change)?.as_deref(),
            category,
            body_file,
            reason,
            json,
            provenance,
            since,
            write,
            keep_unrecorded,
        ),
        Cmd::Message {
            change,
            list,
            message_type,
            summary,
            detail,
            json,
            severity,
            since,
            delivery_file,
        } => {
            if list {
                let list_json = match json.as_deref() {
                    None => false,
                    Some("") => true,
                    Some(_) => bail!("--json takes no value with --list"),
                };
                commands::messages(
                    &ctx,
                    change.as_deref(),
                    message_type,
                    severity,
                    since,
                    list_json || json_selected,
                )?;
                return Ok(0);
            }
            let change = change.context("missing change")?;
            let metadata = match json {
                None => None,
                Some(raw) if raw.is_empty() => {
                    bail!("--json requires a JSON object when recording a message")
                }
                Some(raw) => Some(raw),
            };
            commands::message(
                &ctx,
                &change,
                message_type.context("missing --type")?,
                summary.context("missing --summary")?,
                detail,
                metadata,
                severity.unwrap_or(MessageSeverity::Info),
                delivery_file,
            )?;
            Ok(0)
        }
        Cmd::Messages {
            change,
            message_type,
            severity,
            since,
            json,
        } => {
            commands::messages(&ctx, change.as_deref(), message_type, severity, since, json)?;
            Ok(0)
        }
        Cmd::Inbox { assigned_to, json } => {
            commands::inbox(&ctx, assigned_to, json)?;
            Ok(0)
        }
        Cmd::Chain { tag, json, review } => {
            commands::chain(&ctx, tag, json, review)?;
            Ok(0)
        }
        Cmd::Take { tag, ttl, json } => commands::take(&ctx, tag, ttl, json),
        Cmd::Metadata {
            change,
            blocked_by,
            remove_blocked_by,
            lands_with,
            remove_lands_with,
            reason,
            tag,
            remove_tag,
            assign,
            priority,
            json,
        } => {
            if !lands_with.is_empty() || !remove_lands_with.is_empty() || reason.is_some() {
                if json
                    || !blocked_by.is_empty()
                    || !remove_blocked_by.is_empty()
                    || !tag.is_empty()
                    || !remove_tag.is_empty()
                    || assign.is_some()
                    || priority.is_some()
                {
                    anyhow::bail!(
                        "--lands-with and --remove-lands-with record a repository relation and \
                         combine with no other metadata flag"
                    );
                }
                commands::land::lands_with(&ctx, &change, lands_with, remove_lands_with, reason)?;
                return Ok(0);
            }
            let has_mutation = !blocked_by.is_empty()
                || !remove_blocked_by.is_empty()
                || !tag.is_empty()
                || !remove_tag.is_empty()
                || assign.is_some()
                || priority.is_some();
            if json && has_mutation {
                anyhow::bail!("--json cannot be combined with metadata mutation flags");
            }
            if has_mutation {
                commands::metadata(
                    &ctx,
                    &change,
                    blocked_by,
                    remove_blocked_by,
                    tag,
                    remove_tag,
                    assign,
                    priority,
                )?;
            } else {
                commands::read_metadata(&ctx, &change, json)?;
            }
            Ok(0)
        }
        Cmd::Iterating { change, off } => {
            commands::iterating(&ctx, &change, off)?;
            Ok(0)
        }
        Cmd::GuardDecision(args) => {
            commands::guard_decision(&ctx, args)?;
            Ok(0)
        }
        Cmd::ReviewRounds {
            change,
            rounds,
            reason,
        } => {
            commands::set_review_rounds(&ctx, &change, rounds, reason)?;
            Ok(0)
        }
        Cmd::Status {
            change,
            json: _,
            line,
            at,
        } => {
            if line {
                context::prompt(&ctx, select(change)?.as_deref())?;
            } else {
                let change = infer(change.as_deref())?;
                commands::status_cmd(&ctx, &change, None, None, at.as_deref())?;
            }
            Ok(0)
        }
        Cmd::BlockerStatus { change } => {
            let change = infer(change.as_deref())?;
            commands::blocker_status_cmd(&ctx, &change)?;
            Ok(0)
        }
        Cmd::IsBlocked { change, json } => {
            match infer(change.as_deref())
                .and_then(|change| commands::is_blocked(&ctx, &change, json))
            {
                Ok(code) => Ok(code),
                Err(error) => {
                    eprintln!("error: {error:#}");
                    Ok(2)
                }
            }
        }
        Cmd::Events {
            follow,
            event_id,
            change,
            tag,
            repository,
            event_type,
            since,
            exec_command,
        } => {
            commands::events(
                &ctx,
                commands::EventsArgs {
                    follow,
                    event_id: event_id.as_deref(),
                    change: change.as_deref(),
                    tags: &tag,
                    repository_scope: repository,
                    event_type: event_type.as_deref(),
                    since,
                    exec_command: exec_command.as_deref(),
                },
            )?;
            Ok(0)
        }
        Cmd::Watch {
            change,
            tag,
            any,
            all,
            until,
            wave,
            timeout,
            exec_command,
            json,
        } => {
            let quorum = match (any, all) {
                (true, false) => Some(commands::WatchQuorum::Any),
                (false, true) => Some(commands::WatchQuorum::All),
                _ => None,
            };
            commands::watch(
                &ctx,
                select(change)?.as_deref(),
                commands::WatchArgs {
                    tags: &tag,
                    quorum,
                    until: &until,
                    wave: wave.as_deref(),
                    timeout_secs: timeout,
                    exec_command: exec_command.as_deref(),
                    json,
                },
            )
        }
        Cmd::Export(args) => dispatch_export(&ctx, args),
        Cmd::Accept(args) => dispatch_accept(&ctx, args),
        Cmd::Import(args) => dispatch_import(&ctx, args),
        Cmd::Replica { cmd } => match cmd.expect("bare group returned earlier") {
            ReplicaCmd::Provisional {
                cmd:
                    ReplicaProvisionalCmd::Resolve {
                        change,
                        integration,
                        provisional,
                        because,
                    },
            } => commands::resolve_provisional(&ctx, &change, &integration, &provisional, &because),
            ReplicaCmd::Id { json } => {
                commands::replica_id(&ctx, json)?;
                Ok(0)
            }
            ReplicaCmd::Init { name } => {
                commands::replica_init(&ctx, &name)?;
                Ok(0)
            }
            ReplicaCmd::Pair {
                name,
                repository_id,
            } => {
                commands::replica_pair(&ctx, &name, &repository_id)?;
                Ok(0)
            }
            ReplicaCmd::Export { output } => {
                commands::replica_export(&ctx, &output)?;
                Ok(0)
            }
            ReplicaCmd::Import {
                input,
                dry_run,
                publisher,
                received_sha256,
            } => commands::replica_import(
                &ctx,
                &input,
                dry_run,
                publisher.as_deref(),
                received_sha256.as_deref(),
            )
            .map(|result| result.exit_code),
            ReplicaCmd::Bundle { cmd } => match cmd.expect("bare group returned earlier") {
                ReplicaBundleCmd::Export(args) => dispatch_export(&ctx, args),
                ReplicaBundleCmd::Import(args) => dispatch_import(&ctx, args),
            },
            ReplicaCmd::Accept(args) => dispatch_accept(&ctx, args),
            ReplicaCmd::Status { json } => {
                commands::replica_status(&ctx, json)?;
                Ok(0)
            }
            ReplicaCmd::Authority { cmd } => match cmd {
                ReplicaAuthorityCmd::Offer { to } => {
                    commands::replica_offer(&ctx, &to)?;
                    Ok(0)
                }
                ReplicaAuthorityCmd::Reclaim { because } => {
                    commands::replica_reclaim(&ctx, &because)?;
                    Ok(0)
                }
                ReplicaAuthorityCmd::ConfirmReturn => {
                    commands::replica_confirm_return(&ctx)?;
                    Ok(0)
                }
            },
        },
        Cmd::Check {
            provisional,
            into,
            change,
            tag,
            explain,
            json,
            shape,
        } => {
            let change = if tag.is_empty() {
                Some(infer(change.as_deref())?)
            } else {
                // With --tag the command refuses a change; the flag has to
                // reach it to be refused.
                select(change)?
            };
            if provisional {
                commands::check_provisional(
                    &ctx,
                    change.as_deref().context("provide one change")?,
                    into,
                    explain,
                    json,
                    shape,
                )
            } else {
                commands::check_selection(&ctx, change.as_deref(), tag, explain, json, shape)
            }
        }
        Cmd::Claim {
            change,
            ttl,
            stage_budget,
            takeover,
            because,
            take,
            release,
            outcome,
        } => {
            if release {
                return match artifact(&ctx, change.as_deref())? {
                    Some(file) => journal::release_artifact_claim(
                        &ctx,
                        &file,
                        outcome.as_deref().unwrap_or("paused"),
                    ),
                    None => {
                        if outcome.is_some() {
                            bail!(
                                "--outcome applies to a journal artifact; a change claim is \
                                 released without one because the change records its own lifecycle"
                            );
                        }
                        let change = infer(change.as_deref())?;
                        commands::release_claim(&ctx, &change)
                    }
                };
            }
            if take {
                return match artifact(&ctx, change.as_deref())? {
                    Some(file) => journal::rescue_artifact(&ctx, &file, false, true),
                    None => {
                        let change = infer(change.as_deref())?;
                        commands::rescue(
                            &ctx,
                            Some(&change),
                            None,
                            None,
                            None,
                            false,
                            true,
                            false,
                            0,
                        )
                    }
                };
            }
            if because.is_some() && !takeover {
                bail!(
                    "--because records why a takeover cut a lease short; it applies \
                     only with --takeover"
                );
            }
            match artifact(&ctx, change.as_deref())? {
                Some(file) => {
                    if !stage_budget.is_empty() {
                        bail!(
                            "--stage-budget applies to a change; an artifact's lease is the \
                             whole of what expires"
                        );
                    }
                    journal::claim_artifact(
                        &ctx,
                        &file,
                        ttl.as_deref(),
                        takeover,
                        because.as_deref(),
                    )
                }
                None => {
                    let change = infer(change.as_deref())?;
                    commands::claim(&ctx, &change, ttl, stage_budget, takeover, because)
                }
            }
        }
        Cmd::ReleaseClaim { change, outcome } => match artifact(&ctx, change.as_deref())? {
            Some(file) => {
                journal::release_artifact_claim(&ctx, &file, outcome.as_deref().unwrap_or("paused"))
            }
            None => {
                if outcome.is_some() {
                    bail!(
                        "--outcome applies to a journal artifact; a change claim is released \
                         without one because the change records its own lifecycle"
                    );
                }
                let change = infer(change.as_deref())?;
                commands::release_claim(&ctx, &change)
            }
        },
        Cmd::Stage {
            change,
            stage,
            claim,
            note,
            note_file,
            blocker,
        } => {
            let note = match (note, note_file) {
                (None, None) => None,
                (note, note_file) => Some(commands::read_body(note, note_file)?),
            };
            match artifact(&ctx, change.as_deref())? {
                Some(file) => {
                    journal::stage_artifact(&ctx, &file, stage.into(), note, blocker, claim)
                }
                None => {
                    let change = infer(change.as_deref())?;
                    commands::stage(&ctx, &change, stage, note, blocker, claim)
                }
            }
        }
        Cmd::Squash {
            change,
            message,
            attribution,
        } => {
            let change = infer(change.as_deref())?;
            commands::squash(
                &ctx,
                &change,
                &message,
                attribution.contributors,
                attribution.solo,
            )?;
            Ok(0)
        }
        Cmd::Snapshot {
            change,
            base,
            brief_version,
            verify,
            gate,
            all,
            rerun,
            attribution: AttributionOpts { contributors, solo },
            amend,
            squash,
            message,
            links,
        } => {
            let change = infer(change.as_deref())?;
            if let Some(patchset) = amend {
                commands::review::amend_attribution(&ctx, &change, patchset, contributors, solo)?;
                Ok(0)
            } else {
                commands::snapshot_with_verify(
                    &ctx,
                    &change,
                    base,
                    brief_version,
                    verify,
                    gate,
                    all,
                    rerun,
                    contributors,
                    solo,
                    links.journal_ref,
                    links.thread,
                    squash,
                    message,
                )
            }
        }
        Cmd::Keep {
            kind,
            change,
            body,
            evidence,
            cites,
        } => {
            let change = infer(change.as_deref())?;
            let text = commands::read_body(body.body, body.body_file)?;
            commands::keep(&ctx, &change, kind.into(), text, evidence, cites)?;
            Ok(0)
        }
        Cmd::Comment {
            change,
            body,
            patchset,
            anchor,
        } => {
            let change = infer(change.as_deref())?;
            let text = commands::read_body(body.body, body.body_file)?;
            commands::comment(&ctx, &change, text, patchset, &anchor.to_args())?;
            Ok(0)
        }
        Cmd::Finding {
            change,
            summary,
            body,
            blocking,
            tags,
            severity,
            patchset,
            anchor,
            forge_source,
        } => {
            let change = infer(change.as_deref())?;
            let text = match (&body.body, &body.body_file) {
                (None, None) => None,
                _ => Some(commands::read_body(body.body, body.body_file)?),
            };
            commands::finding(
                &ctx,
                &change,
                summary,
                text,
                blocking,
                tags,
                severity,
                patchset,
                &anchor.to_args(),
                &forge_source,
            )?;
            Ok(0)
        }
        Cmd::Reply {
            change,
            event_id,
            body,
        } => {
            let change = infer(change.as_deref())?;
            let text = commands::read_body(body.body, body.body_file)?;
            commands::reply(&ctx, &change, event_id, text)?;
            Ok(0)
        }
        Cmd::Resolve {
            mut change,
            finding,
            batch_json,
            status,
            to,
            override_data_safety,
            commit,
            evidence,
            evidence_event,
        } => {
            let items = if batch_json.is_some() {
                batch
            } else {
                // With one positional, the change is inferred.
                let finding = finding.or_else(|| change.take()).expect("required by clap");
                vec![commands::review::Resolution {
                    finding,
                    status: status.expect("required by clap"),
                    to,
                    override_data_safety,
                    commit,
                    evidence,
                    evidence_event,
                }]
            };
            commands::resolve(&ctx, &infer(change.as_deref())?, items)?;
            Ok(0)
        }
        Cmd::Review {
            change,
            verdict,
            start,
            relation,
            json,
            body,
            snapshot,
            attribution,
            patchset,
            cause,
            forge_source,
            findings_json,
            provisional,
            receipt,
        } => {
            if let Some(receipt) = receipt {
                return commands::ingest_receipt(
                    &ctx,
                    commands::ReceiptItemKind::Verdict,
                    &receipt,
                    json,
                );
            }
            let change = infer(change.as_deref())?;
            if start {
                commands::review_start(&ctx, &change, patchset)?;
            } else if let Some(verdict) = verdict {
                let body = match (&body.body, &body.body_file) {
                    (None, None) => None,
                    _ => Some(commands::read_body(body.body, body.body_file)?),
                };
                commands::review(
                    &ctx,
                    &change,
                    commands::ReviewArgs {
                        forge_source,
                        verdict,
                        relation,
                        body,
                        patchset,
                        causes: cause,
                        findings_json,
                        snapshot_first: snapshot,
                        contributors: attribution.contributors,
                        solo: attribution.solo,
                        provisional,
                        findings: Vec::new(),
                    },
                )?;
            } else {
                if body.body.is_some()
                    || body.body_file.is_some()
                    || snapshot
                    || patchset.is_some()
                    || !cause.is_empty()
                    || !forge_source.is_empty()
                    || findings_json.is_some()
                {
                    anyhow::bail!("--verdict is required for the review write path");
                }
                commands::read_review(&ctx, &change, json)?;
            }
            Ok(0)
        }
        Cmd::Receipt {
            cmd: Some(ReceiptCmd::Template { verdict, audit }),
        } => {
            if verdict.is_empty() {
                commands::receipt_template(&ctx, commands::ReceiptItemKind::Audit, &audit)?;
            } else {
                commands::receipt_template(&ctx, commands::ReceiptItemKind::Verdict, &verdict)?;
            }
            Ok(0)
        }
        Cmd::Receipt { cmd: None } => unreachable!("bare group returned earlier"),
        Cmd::External { cmd } => match cmd.expect("bare group returned earlier") {
            ExternalCmd::Verdict {
                change,
                verdict,
                decided_by,
                reference,
                revision,
                findings_json,
            } => {
                commands::record_external_verdict(
                    &ctx,
                    &change,
                    commands::ExternalVerdictArgs {
                        verdict,
                        decided_by,
                        reference,
                        revision,
                        findings_json,
                    },
                )?;
                Ok(0)
            }
        },
        Cmd::Publication {
            target,
            revision,
            profile,
            skip_green,
        } => commands::publication(
            &ctx,
            &target,
            &profile,
            skip_green,
            revision.as_deref(),
            flag_change.as_deref(),
        ),
        Cmd::Verify {
            change,
            all,
            parallel,
            rerun,
            skip_green: _,
            event,
            gate,
            command,
            probe,
            brief_version,
            probe_phase,
            attest,
            after_integration,
            result,
            tested_revision,
            execution_host,
            runner,
            environment,
            note,
            waive_dirty,
            falsified_by,
            predicted,
            against,
            dry_run,
            json,
            bypass,
        } => {
            if bypass.is_some() {
                bail!("{}", gates::BYPASS_RETIRED);
            }
            let change = infer(change.as_deref())?;
            commands::verify(
                &ctx,
                &change,
                commands::VerifyArgs {
                    all,
                    parallel,
                    rerun,
                    event,
                    gate,
                    command,
                    probe,
                    brief_version,
                    probe_phase,
                    attest,
                    after_integration,
                    result,
                    tested_revision,
                    execution_host,
                    runner,
                    environment,
                    note,
                    waive_dirty,
                    falsified_by,
                    predicted,
                    against,
                    dry_run,
                    json,
                    bypass,
                    landing: None,
                },
            )
        }
        Cmd::Done {
            change,
            attribution,
            links,
        } => {
            let change = infer(change.as_deref())?;
            commands::done(
                &ctx,
                &change,
                attribution.contributors,
                attribution.solo,
                links.journal_ref,
                links.thread,
            )
        }
        Cmd::Rebase {
            change,
            parent,
            continue_rebase,
            abort,
            verify,
            attribution,
        } => {
            let change = infer(change.as_deref())?;
            commands::rebase(
                &ctx,
                &change,
                commands::RebaseOptions {
                    parent,
                    continue_rebase,
                    abort,
                    verify,
                    contributors: attribution.contributors,
                    solo: attribution.solo,
                },
            )
        }
        Cmd::Env => Ok(context::print_env()),
        Cmd::Guide { .. } => unreachable!("guide reads precede identity resolution"),
        Cmd::Completions { shell } => {
            let mut command = cli_command();
            clap_complete::generate(shell, &mut command, "arc", &mut std::io::stdout());
            Ok(0)
        }
        Cmd::Mangen { out_dir } => {
            std::fs::create_dir_all(&out_dir)
                .with_context(|| format!("cannot create {}", out_dir.display()))?;
            let mut buffer = Vec::new();
            clap_mangen::Man::new(cli_command()).render(&mut buffer)?;
            let path = out_dir.join("arc.1");
            std::fs::write(&path, buffer)
                .with_context(|| format!("cannot write {}", path.display()))?;
            println!("{}", path.display());
            Ok(0)
        }
        Cmd::Resume {
            startup: true,
            comparison,
            subject_only,
            journal,
            item,
            change,
            json,
            ..
        } => {
            // A global flag before the subcommand can bypass clap's local
            // conflict checks. Reject it before inspecting either subject.
            if flag_change.is_some() && (journal.is_some() || item.is_some()) {
                anyhow::bail!("--change conflicts with --journal and --item");
            }
            context::startup::print(
                &ctx,
                role,
                (change.as_deref(), flag_change.as_deref()),
                journal
                    .as_deref()
                    .map(context::startup::Anchor::Artifact)
                    .or_else(|| item.as_deref().map(context::startup::Anchor::Item)),
                subject_only,
                json,
                comparison,
            );
            Ok(0)
        }
        Cmd::Resume {
            startup: false,
            change,
            json,
            ..
        } => {
            context::resume(
                &ctx,
                select(change)?.as_deref(),
                json || json_selected,
                None,
                None,
            )?;
            Ok(0)
        }
        Cmd::Rescue {
            change,
            session,
            json,
            transcript,
            tail,
            take,
            target_harness,
        } => {
            let explicit = select(change)?;
            if session.is_some() && explicit.is_none() {
                commands::rescue(
                    &ctx,
                    None,
                    session.as_deref(),
                    target_harness.as_deref(),
                    None,
                    json,
                    take,
                    transcript,
                    tail,
                )
            } else {
                dispatch_rescue_subject(
                    &ctx, explicit, take, transcript, tail, json, &artifact, &infer,
                )
            }
        }
        Cmd::Prompt { change } => {
            context::prompt(&ctx, select(change)?.as_deref())?;
            Ok(0)
        }
        Cmd::Slots { command } => {
            match command.expect("bare group returned earlier") {
                SlotsCmd::Status { json } => commands::slots::status(&ctx, json)?,
                SlotsCmd::Release { slot, token } => commands::slots::release(&ctx, &slot, &token)?,
                SlotsCmd::Recover { slot, token } => commands::slots::recover(&ctx, &slot, &token)?,
                SlotsCmd::Warm { target, limit } => {
                    commands::slots::warm(&ctx, target.as_deref(), limit)?
                }
            }
            Ok(0)
        }
        Cmd::Fork { command } => match command.expect("bare group returned earlier") {
            ForkCmd::Begin { slug, from } => fork::begin(&ctx, &slug, from.as_deref()),
            ForkCmd::Adopt {
                slug,
                branch,
                intent,
            } => fork::adopt(&ctx, &slug, branch.as_deref(), intent.as_deref()),
            ForkCmd::Retire {
                slug,
                outcome,
                keep_worktree,
                force,
            } => fork::retire(&ctx, &slug, &outcome, keep_worktree, force),
            ForkCmd::List { json } => fork::list(&ctx, json),
            ForkCmd::Thread { slug } => fork::thread(&ctx, &slug),
        },
        Cmd::Hold {
            change,
            hold_positional,
            release,
            hold,
            reason,
            reason_file,
        } => {
            if release {
                let hold_id = hold
                    .or(hold_positional)
                    .context("--release requires a hold event ID (positional or --hold <ID>)")?;
                let reason = match (reason, reason_file) {
                    (None, None) => None,
                    (reason, reason_file) => Some(commands::read_body(reason, reason_file)?),
                };
                commands::release_hold(&ctx, &change, &hold_id, reason)?;
            } else {
                let reason = commands::read_body(reason, reason_file)?;
                commands::hold(&ctx, &change, reason)?;
            }
            Ok(0)
        }
        Cmd::ReleaseHold {
            change,
            hold,
            reason,
        } => {
            commands::release_hold(&ctx, &change, &hold, reason)?;
            Ok(0)
        }
        Cmd::Land {
            changes,
            target,
            debt,
            dry_run,
            preview,
            diagnose,
            max_comparisons,
            evidence,
            json,
            recover,
            abandon,
            reason,
            max_attempts,
            no_trailers,
        } => commands::land::land(
            &ctx,
            commands::land::LandArgs {
                changes,
                target,
                debt,
                dry_run,
                preview,
                diagnose,
                max_comparisons,
                evidence,
                json,
                recover,
                abandon,
                reason,
                max_attempts,
                no_trailers,
                cleanup: None,
                discard: None,
            },
        ),
        Cmd::Integrate {
            together,
            preview,
            diagnose,
            max_comparisons,
            evidence,
            recover,
            abandon,
            reason,
            max_attempts,
            provisional,
            for_replica,
            for_forge,
            change,
            tag,
            into,
            message,
            cleanup,
            discard,
            no_cleanup,
            dry_run,
            json,
            expect_basis,
            shape,
            debt,
            debt_importance,
            debt_kind,
            read,
            qualifiers,
            no_trailers,
        } => {
            let recovery_mode = recover.is_some() || abandon.is_some();
            if recovery_mode {
                if recover.is_some() && abandon.is_some() {
                    eprintln!("error: --recover cannot be combined with --abandon");
                    return Ok(2);
                }
                if abandon.is_some() && reason.as_deref().is_none_or(|r| r.trim().is_empty()) {
                    eprintln!("error: --abandon requires --reason");
                    return Ok(2);
                }
                if recover.is_some() && reason.is_some() {
                    eprintln!("error: --reason requires --abandon");
                    return Ok(2);
                }
                if !change.is_empty() || flag_change.is_some() {
                    eprintln!("error: --recover and --abandon take no change arguments");
                    return Ok(2);
                }
                let mut incompatible = Vec::new();
                if provisional {
                    incompatible.push("--provisional");
                }
                if for_replica.is_some() {
                    incompatible.push("--for-replica");
                }
                if for_forge.is_some() {
                    incompatible.push("--for-forge");
                }
                if shape.is_some() {
                    incompatible.push("--shape");
                }
                if message.is_some() {
                    incompatible.push("--message");
                }
                if expect_basis.is_some() {
                    incompatible.push("--expect-basis");
                }
                if !tag.is_empty() {
                    incompatible.push("--tag");
                }
                if debt.is_some() {
                    incompatible.push("--debt");
                }
                if debt_importance.is_some() {
                    incompatible.push("--importance");
                }
                if debt_kind.is_some() {
                    incompatible.push("--kind");
                }
                if read.is_some() {
                    incompatible.push("--read");
                }
                if !qualifiers.is_empty() {
                    incompatible.push("--qualifier");
                }
                if into.is_some() {
                    incompatible.push("--into");
                }
                if dry_run {
                    incompatible.push("--dry-run");
                }
                if preview {
                    incompatible.push("--preview");
                }
                if diagnose.is_some() {
                    incompatible.push("--diagnose");
                }
                if max_comparisons.is_some() {
                    incompatible.push("--max-comparisons");
                }
                if !evidence.is_empty() {
                    incompatible.push("--evidence");
                }
                if json {
                    incompatible.push("--json");
                }
                if max_attempts.is_some() {
                    incompatible.push("--max-attempts");
                }
                if cleanup {
                    incompatible.push("--cleanup");
                }
                if discard.is_some() {
                    incompatible.push("--discard");
                }
                if no_cleanup {
                    incompatible.push("--no-cleanup");
                }
                if no_trailers {
                    incompatible.push("--no-trailers");
                }
                if !incompatible.is_empty() {
                    eprintln!(
                        "error: {} cannot be used with --recover/--abandon",
                        incompatible.join(", ")
                    );
                    return Ok(2);
                }
                return commands::land::land(
                    &ctx,
                    commands::land::LandArgs {
                        changes: Vec::new(),
                        target: None,
                        debt: None,
                        dry_run: false,
                        preview: false,
                        diagnose: None,
                        max_comparisons: None,
                        evidence: Vec::new(),
                        json: false,
                        recover,
                        abandon,
                        reason,
                        max_attempts: 1,
                        no_trailers: false,
                        cleanup: None,
                        discard: None,
                    },
                );
            }
            if reason.is_some() {
                eprintln!("error: --reason requires --abandon");
                return Ok(2);
            }
            if together {
                let mut queue_only = Vec::new();
                if provisional {
                    queue_only.push("--provisional");
                }
                if for_replica.is_some() {
                    queue_only.push("--for-replica");
                }
                if for_forge.is_some() {
                    queue_only.push("--for-forge");
                }
                if shape.is_some() {
                    queue_only.push("--shape");
                }
                if message.is_some() {
                    queue_only.push("--message");
                }
                if expect_basis.is_some() {
                    queue_only.push("--expect-basis");
                }
                if !tag.is_empty() {
                    queue_only.push("--tag");
                }
                if debt_importance.is_some() {
                    queue_only.push("--importance");
                }
                if debt_kind.is_some() {
                    queue_only.push("--kind");
                }
                if read.is_some() {
                    queue_only.push("--read");
                }
                if !qualifiers.is_empty() {
                    queue_only.push("--qualifier");
                }
                if !queue_only.is_empty() {
                    eprintln!(
                        "error: {} cannot be used with --together",
                        queue_only.join(", ")
                    );
                    return Ok(2);
                }
                if dry_run && preview {
                    eprintln!("error: --dry-run cannot be combined with --preview");
                    return Ok(2);
                }
                if preview && max_attempts.is_some() {
                    eprintln!("error: --max-attempts cannot be used with --preview");
                    return Ok(2);
                }
                if diagnose.is_some() && (!preview || max_comparisons.is_none()) {
                    eprintln!("error: --diagnose requires --preview and --max-comparisons");
                    return Ok(2);
                }
                if max_comparisons.is_some() && diagnose.is_none() {
                    eprintln!("error: --max-comparisons requires --diagnose");
                    return Ok(2);
                }
                if !evidence.is_empty() && diagnose.is_none() {
                    eprintln!("error: --evidence requires --diagnose");
                    return Ok(2);
                }
                if json && !dry_run && !preview {
                    eprintln!("error: --json requires --dry-run or --preview with --together");
                    return Ok(2);
                }
                let changes = match change.as_slice() {
                    [] => match select(None)? {
                        Some(selected) => vec![selected],
                        None => {
                            eprintln!(
                                "error: --together requires named change arguments (bare worktree inference is only for queue mode)"
                            );
                            return Ok(2);
                        }
                    },
                    [one] => select(Some(one.clone()))?.into_iter().collect(),
                    many if flag_change.is_some() => {
                        eprintln!(
                            "error: {} changes were named as arguments and one more as --change; name them all the same way",
                            many.len()
                        );
                        return Ok(2);
                    }
                    many => many.to_vec(),
                };
                return commands::land::land(
                    &ctx,
                    commands::land::LandArgs {
                        changes,
                        target: into,
                        debt,
                        dry_run,
                        preview,
                        diagnose,
                        max_comparisons,
                        evidence,
                        json,
                        recover: None,
                        abandon: None,
                        reason: None,
                        max_attempts: max_attempts.unwrap_or(1),
                        no_trailers,
                        cleanup: if cleanup || discard.is_some() {
                            Some(true)
                        } else if no_cleanup {
                            Some(false)
                        } else {
                            None
                        },
                        discard,
                    },
                );
            }
            let mut together_only = Vec::new();
            if preview {
                together_only.push("--preview");
            }
            if diagnose.is_some() {
                together_only.push("--diagnose");
            }
            if max_comparisons.is_some() {
                together_only.push("--max-comparisons");
            }
            if !evidence.is_empty() {
                together_only.push("--evidence");
            }
            if max_attempts.is_some() {
                together_only.push("--max-attempts");
            }
            if !together_only.is_empty() {
                eprintln!("error: {} requires --together", together_only.join(", "));
                return Ok(2);
            }
            // A list names its own members; `--change` names one, and mixing
            // the two spellings leaves no reading of what the run was asked
            // to land.
            let changes = match change.as_slice() {
                [] => match select(None)? {
                    Some(selected) => vec![selected],
                    None if tag.is_empty() => {
                        let store = ctx.store()?;
                        context::infer_change(&store, &ctx.cwd)?
                            .into_iter()
                            .collect()
                    }
                    None => Vec::new(),
                },
                [one] => select(Some(one.clone()))?.into_iter().collect(),
                many if flag_change.is_some() => {
                    bail!(
                        "{} changes were named as arguments and one more as --change; \
                         name them all the same way",
                        many.len()
                    )
                }
                many => many.to_vec(),
            };
            commands::integrate(
                &ctx,
                &changes,
                commands::IntegrateArgs {
                    provisional,
                    for_replica,
                    for_forge,
                    tags: tag,
                    into,
                    message,
                    discard,
                    cleanup: if cleanup || discard.is_some() {
                        Some(true)
                    } else if no_cleanup {
                        Some(false)
                    } else {
                        None
                    },
                    dry_run,
                    json,
                    expect_basis,
                    shape,
                    debt: debt.map(|reason| commands::DebtDeclaration {
                        reason,
                        kind: debt_kind,
                        read: commands::IneligibleInputs { read, qualifiers },
                        importance: debt_importance,
                    }),
                    no_trailers,
                },
            )
        }
        Cmd::DebtList(args) => {
            commands::debt_list::run(&ctx, args)?;
            Ok(0)
        }
        Cmd::Debt {
            change,
            reason,
            importance,
            note,
            kind,
            read,
            qualifiers,
            extent,
            extent_paths,
            extent_exclude,
            extent_domain,
        } => {
            let inputs = commands::IneligibleInputs { read, qualifiers };
            let extent = crate::extent::ExtentInput::from_flags(
                extent.is_some(),
                extent_paths,
                extent_exclude,
                extent_domain,
            )?;
            commands::declare_debt(
                &ctx,
                &change,
                reason,
                kind,
                &inputs,
                extent.as_ref(),
                importance,
                note,
            )?;
            Ok(0)
        }
        Cmd::Audit {
            change,
            record_undischarged,
            verdict,
            body,
            body_file,
            findings_json,
            extent,
            extent_paths,
            extent_exclude,
            extent_domain,
            receipt,
            json,
        } => {
            if let Some(receipt) = receipt {
                return commands::ingest_receipt(
                    &ctx,
                    commands::ReceiptItemKind::Audit,
                    &receipt,
                    json,
                );
            }
            let (Some(change), Some(verdict)) = (change, verdict) else {
                anyhow::bail!("an audit names a change and --verdict");
            };
            ctx.ensure_audit_identity(record_undischarged)?;
            // An audit body is optional; read_body refuses an absent one.
            let body = match (&body, &body_file) {
                (None, None) => None,
                _ => Some(commands::read_body(body, body_file)?),
            };
            commands::audit(
                &ctx,
                &change,
                commands::AuditArgs {
                    verdict,
                    body,
                    findings_json,
                    findings: Vec::new(),
                    extent: crate::extent::ExtentInput::from_flags(
                        extent.is_some(),
                        extent_paths,
                        extent_exclude,
                        extent_domain,
                    )?,
                },
            )?;
            Ok(0)
        }
        Cmd::Close {
            change,
            assert_integrated,
            patchset,
            into,
            target_before,
            correspondence,
            derive_correspondence,
            abandoned,
            superseded,
            cleanup,
            external_reference,
        } => {
            commands::close(
                &ctx,
                &change,
                commands::CloseArgs {
                    assert_integrated,
                    patchset,
                    into,
                    target_before,
                    correspondence,
                    derive_correspondence,
                    abandoned,
                    superseded_by: superseded,
                    external_reference,
                    cleanup,
                },
            )?;
            Ok(0)
        }
        Cmd::Forge { cmd } => match cmd.expect("bare group returned earlier") {
            ForgeCmd::Show {
                change,
                provider,
                host,
                repo,
                pr,
                history,
                observation,
                body,
                json,
            } => {
                let identity = provider
                    .map(|provider| {
                        forge_view::Identity::parse(&format!(
                            "{}:{}/{}#{}",
                            provider,
                            host.unwrap(),
                            repo.unwrap(),
                            pr.unwrap()
                        ))
                    })
                    .transpose()?;
                forge_view::show(
                    &ctx,
                    change.as_deref(),
                    identity,
                    forge_view::Options {
                        history,
                        observation,
                        body,
                        ..Default::default()
                    },
                    json,
                )?;
                Ok(0)
            }
            ForgeCmd::Observe {
                change,
                file,
                custody_dir,
                example,
                json,
            } => {
                if example {
                    commands::forge_observe_example()?;
                } else {
                    let change = change.context("CHANGE is required without --example")?;
                    let file = file.context("--file is required without --example")?;
                    commands::forge_observe(&ctx, &change, &file, custody_dir.as_deref(), json)?;
                }
                Ok(0)
            }
            ForgeCmd::Ingest(cli) => {
                let ForgeIngestCli {
                    change,
                    file,
                    format,
                    provider,
                    host,
                    repo,
                    pr,
                    url,
                    base_repo,
                    base_ref,
                    head_repo,
                    head_ref,
                    head_sha,
                    base_sha,
                    comments_file,
                    reviews_file,
                    checks_file,
                    truncated,
                    read_id,
                    read_at,
                    adapter,
                    out_manifest,
                    out_custody_dir,
                    dry_run,
                    json,
                } = *cli;
                let read_at = read_at
                    .as_deref()
                    .map(|raw| {
                        chrono::DateTime::parse_from_rfc3339(raw)
                            .map(|dt| dt.with_timezone(&chrono::Utc))
                            .with_context(|| format!("invalid --read-at timestamp {raw:?}"))
                    })
                    .transpose()?;
                commands::forge_ingest(
                    &ctx,
                    &change,
                    commands::ForgeIngestArgs {
                        file,
                        format,
                        overrides: forge_ingest::IngestOverrides {
                            provider,
                            host,
                            repository: repo,
                            pr_number: pr,
                            url,
                            base_repo,
                            base_ref,
                            head_repo,
                            head_ref,
                            head_sha,
                            base_sha,
                            read_id,
                            read_at,
                            adapter,
                            truncated,
                        },
                        comments_file,
                        reviews_file,
                        checks_file,
                        out_manifest,
                        out_custody_dir,
                        dry_run,
                        json,
                    },
                )?;
                Ok(0)
            }
            ForgeCmd::Declare {
                change,
                host,
                base_repo,
                base_ref,
                head_repo,
                head_ref,
                policy,
            } => {
                commands::forge_declare(
                    &ctx, &change, host, base_repo, base_ref, head_repo, head_ref, policy,
                )?;
                Ok(0)
            }
            ForgeCmd::Link {
                observation,
                json,
                change,
                pr,
                url,
                base_repo,
                base_ref,
                head_repo,
                head_ref,
                head_sha,
            } => commands::forge_link(
                &ctx,
                &change,
                commands::ForgeLinkArgs {
                    observation,
                    json,
                    pr_number: pr,
                    url,
                    base_repo,
                    base_ref,
                    head_repo,
                    head_ref,
                    head_sha,
                },
            ),
            ForgeCmd::Checks {
                observation,
                json,
                link,
                change,
                pr_head,
                state,
                detail,
            } => {
                commands::forge_checks(
                    &ctx,
                    &change,
                    commands::ForgeChecksArgs {
                        pr_head,
                        state,
                        detail,
                        observation,
                        link,
                        json,
                    },
                )?;
                Ok(0)
            }
            ForgeCmd::PrState {
                observation,
                json,
                change,
                state,
                merge_sha,
                link,
            } => {
                commands::forge_pr_state(&ctx, &change, state, merge_sha, link, observation, json)?;
                Ok(0)
            }
        },
        Cmd::History { cmd } => match cmd.expect("bare group returned earlier") {
            HistoryCmd::Withdraw { event_id, reason } => {
                commands::withdraw_rewrite(&ctx, &event_id, reason)?;
                Ok(0)
            }
            HistoryCmd::Rewrite {
                map,
                reason,
                tool,
                cmd,
            } => match cmd {
                Some(rewrite) => dispatch_rewrite(&ctx, rewrite),
                None => {
                    let map = map.ok_or_else(|| anyhow::anyhow!("missing required --map"))?;
                    let reason =
                        reason.ok_or_else(|| anyhow::anyhow!("missing required --reason"))?;
                    commands::record_rewrite(&ctx, &map, reason, tool)?;
                    Ok(0)
                }
            },
            HistoryCmd::Resolve { revision } => commands::resolve_rewritten(&ctx, &revision),
        },
        Cmd::Rewrite { cmd } => dispatch_rewrite(&ctx, cmd.expect("bare group returned earlier")),
        Cmd::Candidate { cmd } => match cmd.expect("bare group returned earlier") {
            CandidateCmd::Register {
                tree,
                brief,
                producers,
                parents,
                adopts,
                episodes,
                id,
                evidence_file,
                custody_dir,
            } => commands::candidate::register(
                &ctx,
                commands::candidate::RegisterArgs {
                    tree,
                    brief,
                    producers,
                    parents,
                    adopts,
                    episodes,
                    id,
                    evidence_file,
                    custody_dir,
                },
            )
            .map(|_| 0),
            CandidateCmd::Show { id, json } => {
                commands::candidate::show(&ctx, &id, json).map(|_| 0)
            }
            CandidateCmd::List { brief, json } => {
                commands::candidate::list(&ctx, brief.as_deref(), json).map(|_| 0)
            }
            CandidateCmd::Judge {
                id,
                rejected: _,
                superseded_by,
                reason,
            } => commands::candidate::judge(&ctx, id, superseded_by, reason).map(|_| 0),
            CandidateCmd::Retire { id } => commands::candidate::retire(&ctx, id).map(|_| 0),
            CandidateCmd::Verify { id, gate } => {
                commands::selection::verify(&ctx, &id, gate.as_deref())
            }
            CandidateCmd::Select {
                chosen,
                into,
                target,
                evaluations,
                rationale,
            } => commands::selection::select(
                &ctx,
                commands::selection::SelectArgs {
                    chosen,
                    into,
                    target,
                    evaluations,
                    rationale,
                },
            ),
            CandidateCmd::Promote { selection } => commands::selection::promote(&ctx, &selection),
        },
        Cmd::Context { cmd } => match cmd.expect("bare group returned earlier") {
            ContextCmd::Read {
                subject,
                episode,
                record,
                path,
                digest,
                lines,
                whole,
                at,
                from_tapes,
            } => match (from_tapes, record, path, digest) {
                (Some(file), _, _, _) => commands::relations::read_from_tapes(
                    &ctx,
                    commands::relations::TapesArgs {
                        subject,
                        episode,
                        file,
                        at,
                    },
                ),
                (None, Some(record), Some(path), Some(digest)) => commands::relations::read(
                    &ctx,
                    commands::relations::ReadArgs {
                        subject,
                        episode,
                        record,
                        path,
                        digest,
                        coverage: match (lines, whole) {
                            (Some((from, to)), _) => model::ReadCoverage::Lines { from, to },
                            (None, true) => model::ReadCoverage::Whole,
                            (None, false) => model::ReadCoverage::Unknown,
                        },
                        at,
                    },
                ),
                _ => Err(anyhow::anyhow!(
                    "--record needs --path and --digest; or read from --from-tapes"
                )),
            }
            .map(|_| 0),
            ContextCmd::Declare {
                subject,
                cites: _,
                relies_on,
                considers,
                path,
                at,
                artifact,
                citation,
                disclosure_file,
                custody_dir,
                forge_origin,
            } => commands::relations::declare(
                &ctx,
                commands::relations::DeclareArgs {
                    subject,
                    relation: if relies_on {
                        model::DeclaredRelation::ReliesOn
                    } else if considers {
                        model::DeclaredRelation::Considers
                    } else {
                        model::DeclaredRelation::Cites
                    },
                    path,
                    at,
                    artifact,
                    citation,
                    disclosure_file,
                    custody_dir,
                    forge_origin,
                },
            )
            .map(|_| 0),
            ContextCmd::Capture {
                record,
                subject,
                pinned,
                unpinned: _,
            } => commands::relations::capture(
                &ctx,
                record,
                subject,
                if pinned {
                    model::CaptureState::Pinned
                } else {
                    model::CaptureState::Unpinned
                },
            )
            .map(|_| 0),
        },
        Cmd::Pass { cmd } => match cmd.expect("bare group returned earlier") {
            PassCmd::Open { member, note } => {
                commands::open_pass(&ctx, member, note)?;
                Ok(0)
            }
            PassCmd::Complete { pass_id, note } => {
                commands::complete_pass(&ctx, pass_id, note)?;
                Ok(0)
            }
            PassCmd::Abandon { pass_id, reason } => {
                commands::abandon_pass(&ctx, pass_id, reason)?;
                Ok(0)
            }
            PassCmd::List { json } => commands::list_passes(&ctx, json).map(|_| 0),
        },
        Cmd::Checkpoint { cmd } => match cmd.expect("bare group returned earlier") {
            CheckpointCmd::Record {
                name,
                rev,
                tag,
                note,
                milestone,
                series,
            } => commands::record_checkpoint(&ctx, name, rev, tag, note, milestone, series)
                .map(|_| 0),
            CheckpointCmd::Show { name, json } => {
                commands::show_checkpoint(&ctx, name, json).map(|_| 0)
            }
            CheckpointCmd::List { json } => commands::list_checkpoints(&ctx, json).map(|_| 0),
        },
        Cmd::Run { cmd } => match cmd.expect("bare group returned earlier") {
            RunCmd::Correction(args) => commands::run::correction(&ctx, args).map(|_| 0),
            RunCmd::Dispatch {
                intent,
                route,
                worktree,
                change,
                fork,
                range,
                journal,
                brief_event_id,
                note,
            } => {
                commands::dispatch_run(
                    &ctx,
                    commands::DispatchInput {
                        intent,
                        route,
                        worktree,
                        change,
                        fork,
                        range,
                        journal,
                        brief_event_id,
                        note,
                    },
                )?;
                Ok(0)
            }
            RunCmd::Bind {
                dispatch_event_id,
                executor_harness,
                executor_session,
                t3,
                handle,
                forked_from,
                parent_session,
                executor_role,
            } => {
                commands::bind_run(
                    &ctx,
                    &dispatch_event_id,
                    commands::BindingInput {
                        executor_harness,
                        executor_session,
                        t3,
                        handle,
                        forked_from,
                        parent_session,
                        role: executor_role.map(|role| role.name().to_string()),
                    },
                )?;
                Ok(0)
            }
            RunCmd::End {
                dispatch_event_id,
                outcome,
                reviewed_head,
                raised_json,
                deferred_json,
                collects,
                note,
            } => {
                commands::end_run(
                    &ctx,
                    &dispatch_event_id,
                    commands::EndingInput {
                        outcome,
                        reviewed_head,
                        raised_json,
                        deferred_json,
                        collects,
                        note,
                    },
                )?;
                Ok(0)
            }
            RunCmd::List { json } => {
                commands::list_runs(&ctx, json)?;
                Ok(0)
            }
            RunCmd::Cost { cmd } => dispatch_cost(&ctx, cmd.expect("bare group returned earlier")),
        },
        Cmd::Cost { cmd } => dispatch_cost(&ctx, cmd.expect("bare group returned earlier")),
        Cmd::ReviewLadder { cmd } => match cmd.expect("bare group returned earlier") {
            ReviewLadderCmd::Import { file } => {
                commands::review_ladder_import(&ctx, &infer(None)?, &file)
            }
            ReviewLadderCmd::Show { json } => {
                commands::review_ladder_show(&ctx, flag_change.as_deref(), json)
            }
        },
        Cmd::Rounds { cmd } => match cmd.expect("bare group returned earlier") {
            RoundsCmd::Limit {
                change,
                rounds,
                reason,
            } => {
                commands::set_review_rounds(&ctx, &change, rounds, reason)?;
                Ok(0)
            }
            RoundsCmd::Ladder { cmd } => match cmd.expect("bare group returned earlier") {
                ReviewLadderCmd::Import { file } => {
                    commands::review_ladder_import(&ctx, &infer(None)?, &file)
                }
                ReviewLadderCmd::Show { json } => {
                    commands::review_ladder_show(&ctx, flag_change.as_deref(), json)
                }
            },
            RoundsCmd::Guard(args) => {
                commands::guard_decision(&ctx, args)?;
                Ok(0)
            }
            RoundsCmd::External { cmd } => match cmd.expect("bare group returned earlier") {
                ExternalCmd::Verdict {
                    change,
                    verdict,
                    decided_by,
                    reference,
                    revision,
                    findings_json,
                } => {
                    commands::record_external_verdict(
                        &ctx,
                        &change,
                        commands::ExternalVerdictArgs {
                            verdict,
                            decided_by,
                            reference,
                            revision,
                            findings_json,
                        },
                    )?;
                    Ok(0)
                }
            },
            RoundsCmd::Finding {
                change,
                summary,
                body,
                blocking,
                tags,
                severity,
                patchset,
                anchor,
                forge_source,
            } => {
                let change = infer(change.as_deref())?;
                let text = match (&body.body, &body.body_file) {
                    (None, None) => None,
                    _ => Some(commands::read_body(body.body, body.body_file)?),
                };
                commands::finding(
                    &ctx,
                    &change,
                    summary,
                    text,
                    blocking,
                    tags,
                    severity,
                    patchset,
                    &anchor.to_args(),
                    &forge_source,
                )?;
                Ok(0)
            }
            RoundsCmd::Comment {
                change,
                body,
                patchset,
                anchor,
            } => {
                let change = infer(change.as_deref())?;
                let text = commands::read_body(body.body, body.body_file)?;
                commands::comment(&ctx, &change, text, patchset, &anchor.to_args())?;
                Ok(0)
            }
            RoundsCmd::Reply {
                change,
                event_id,
                body,
            } => {
                let change = infer(change.as_deref())?;
                let text = commands::read_body(body.body, body.body_file)?;
                commands::reply(&ctx, &change, event_id, text)?;
                Ok(0)
            }
            RoundsCmd::Pass { cmd } => match cmd.expect("bare group returned earlier") {
                PassCmd::Open { member, note } => {
                    commands::open_pass(&ctx, member, note)?;
                    Ok(0)
                }
                PassCmd::Complete { pass_id, note } => {
                    commands::complete_pass(&ctx, pass_id, note)?;
                    Ok(0)
                }
                PassCmd::Abandon { pass_id, reason } => {
                    commands::abandon_pass(&ctx, pass_id, reason)?;
                    Ok(0)
                }
                PassCmd::List { json } => commands::list_passes(&ctx, json).map(|_| 0),
            },
        },
        Cmd::Policy { cmd } => match cmd.expect("bare group returned earlier") {
            PolicyCmd::Show => commands::policy_show(&ctx),
            PolicyCmd::Path => commands::policy_path(&ctx),
            PolicyCmd::Write { body_file } => {
                let text = commands::read_body(None, Some(body_file))?;
                commands::policy_write(&ctx, &text)
            }
        },
        Cmd::Config {
            check_writable,
            json,
        } => {
            if check_writable {
                return commands::check_writable(&ctx, json);
            }
            let cfg = config::load()?;
            let store_root = store::Store::resolve_root(&ctx.cwd)
                .map(|p| p.display().to_string())
                .ok();
            // The same resolution `arc journal dir` answers, reported where a
            // caller already collects paths. Unresolved is a null plus the
            // resolver's diagnostic, not a failure: config stays usable in a
            // directory no journal anchors, and answers without creating one.
            let journal_resolution = journal::resolve_dir(&ctx.cwd);
            let (journal_dir, journal_error) = match journal_resolution {
                Ok(dir) => (Some(dir.display().to_string()), None),
                Err(error) => (None, Some(format!("{error:#}"))),
            };
            let mut resolved = serde_json::json!({
                "schema": style::CONFIG_SCHEMA,
                "style": style::resolved_style(&ctx.cwd, "HEAD", style::StyleFlags::default())?.keys,
                "sandbox": cfg.sandbox.as_ref().map(|p| p.display().to_string()),
                "ai_home": cfg.ai_home.display().to_string(),
                "config_file": cfg.config_path.display().to_string(),
                "config_file_exists": cfg.config_path.is_file(),
                "worktrees_dir": cfg.worktrees_dir.display().to_string(),
                "data_root": cfg.data_root.map(|p| p.display().to_string()),
                "store_root_for_cwd": store_root,
                "journal_dir_for_cwd": journal_dir,
            });
            if let Some(error) = journal_error {
                resolved["journal_resolution_error"] = serde_json::json!(error);
            }
            println!("{}", serde_json::to_string_pretty(&resolved)?);
            Ok(0)
        }
        Cmd::Sandbox { cmd } => match cmd.expect("bare group returned earlier") {
            SandboxCmd::Clone {
                prefix,
                workbench_content,
                json,
            } => commands::sandbox::clone(&ctx, Path::new(&prefix), workbench_content, json),
            SandboxCmd::Diff { prefix, json } => {
                commands::sandbox::diff(&ctx, Path::new(&prefix), json)
            }
            SandboxCmd::Discard { prefix } => commands::sandbox::discard(&ctx, Path::new(&prefix)),
        },
        Cmd::Ledger { cmd } => match cmd.expect("bare group returned earlier") {
            LedgerCmd::Status { json } => commands::ledger_status(&ctx, json),
        },
        Cmd::Doctor { json, verbose } => commands::run_doctor(&ctx, json, verbose),
        Cmd::Instructions { cmd } => {
            let InstructionsCmd::Git { check } = cmd.expect("bare group returned earlier");
            commands::instructions_git(check.as_deref())
        }
        Cmd::Hooks { cmd } => match cmd.expect("bare group returned earlier") {
            HooksCmd::Install { force } => {
                commands::hooks_install(&ctx, force)?;
                Ok(0)
            }
            HooksCmd::Uninstall => {
                commands::hooks_uninstall(&ctx)?;
                Ok(0)
            }
            HooksCmd::Status => {
                commands::hooks_status(&ctx)?;
                Ok(0)
            }
        },
        Cmd::HookRun { name, args } => Ok(commands::hook_run(&ctx, &name, &args)),
        Cmd::Workspace { cmd } => {
            let (view, json) = match cmd.expect("bare group returned earlier") {
                WorkspaceCmd::Gates {
                    under,
                    here,
                    global: _,
                    retired,
                    json,
                } => (
                    commands::WorkspaceView::Gates {
                        scope: workspace_scope(under, here)?,
                        show_retired: retired,
                    },
                    json,
                ),
                WorkspaceCmd::List { json } => (commands::WorkspaceView::List, json),
                WorkspaceCmd::Inbox {
                    under,
                    here,
                    global: _,
                    json,
                } => (
                    commands::WorkspaceView::Inbox {
                        scope: workspace_scope(under, here)?,
                    },
                    json,
                ),
                WorkspaceCmd::Pins {
                    under,
                    here,
                    global: _,
                    json,
                } => (
                    commands::WorkspaceView::Pins {
                        scope: workspace_scope(under, here)?,
                    },
                    json,
                ),
                WorkspaceCmd::Progress {
                    under,
                    here,
                    global: _,
                    plain,
                    json,
                } => (
                    commands::WorkspaceView::Progress {
                        scope: workspace_scope(under, here)?,
                        plain,
                    },
                    json,
                ),
                WorkspaceCmd::Milestones {
                    under,
                    here,
                    global: _,
                    plain,
                    json,
                } => (
                    commands::WorkspaceView::Milestones {
                        scope: workspace_scope(under, here)?,
                        plain,
                    },
                    json,
                ),
                WorkspaceCmd::Inventory {
                    storage,
                    retired,
                    under,
                    here,
                    global: _,
                    json,
                } => (
                    commands::WorkspaceView::Inventory {
                        scope: workspace_scope(under, here)?,
                        storage,
                        show_retired: retired,
                    },
                    json,
                ),
                WorkspaceCmd::Reconcile {
                    under,
                    here,
                    global: _,
                    retired,
                    limit,
                    json,
                } => (
                    commands::WorkspaceView::Reconcile {
                        scope: workspace_scope(under, here)?,
                        show_retired: retired,
                        limit: usize::from(limit),
                    },
                    json,
                ),
                WorkspaceCmd::Report {
                    under,
                    here,
                    global: _,
                    previous,
                    retired,
                    library,
                    progress,
                    milestones,
                    json,
                } => (
                    commands::WorkspaceView::Report {
                        scope: workspace_scope(under, here)?,
                        previous,
                        show_retired: retired,
                        library,
                        progress,
                        milestones,
                    },
                    json,
                ),
                WorkspaceCmd::Watch {
                    under,
                    here,
                    global: _,
                    previous,
                    retired,
                    library,
                    progress,
                    milestones,
                } => (
                    commands::WorkspaceView::Watch {
                        scope: workspace_scope(under, here)?,
                        previous,
                        show_retired: retired,
                        library,
                        progress,
                        milestones,
                    },
                    true,
                ),
                WorkspaceCmd::Retire {
                    project,
                    reason,
                    archive_unresolved,
                    dry_run,
                    json,
                } => (
                    commands::WorkspaceView::Retire {
                        project,
                        reason,
                        archive_unresolved,
                        dry_run,
                    },
                    json,
                ),
                WorkspaceCmd::Restore {
                    project,
                    reason,
                    json,
                } => (commands::WorkspaceView::Restore { project, reason }, json),
                WorkspaceCmd::Backlog {
                    since,
                    items,
                    active,
                    all,
                    under,
                    here,
                    global: _,
                    unreachable,
                    retired,
                    rank_by,
                    json,
                } => (
                    commands::WorkspaceView::Backlog {
                        since,
                        items,
                        active,
                        all,
                        scope: workspace_scope(under, here)?,
                        show_unreachable: unreachable,
                        show_retired: retired,
                        rank_by,
                    },
                    json,
                ),
            };
            let code = commands::workspace(&ctx, view, json)?;
            Ok(code)
        }
        Cmd::Restack { change, advise } => {
            let change = infer(change.as_deref())?;
            commands::restack(&ctx, &change, advise)?;
            Ok(0)
        }
        Cmd::Catchup {
            change,
            session,
            thread,
            with_delegates,
            journal,
            archived,
            startup,
            comparison,
            subject_only,
            item,
            assigned_to,
            workspace,
            here,
            transcript,
            tail,
            sessions,
            limit,
            all,
            json,
            target_harness,
        } => {
            if flag_change.is_some()
                && (journal.is_some()
                    || item.is_some()
                    || session.is_some()
                    || thread.is_some()
                    || workspace
                    || here
                    || assigned_to.is_some())
            {
                bail!(
                    "--change conflicts with --journal, --item, --session, --thread, \
                     --workspace, --here, and --assigned-to"
                );
            }
            if startup {
                context::startup::print(
                    &ctx,
                    role,
                    (change.as_deref(), flag_change.as_deref()),
                    journal
                        .as_deref()
                        .map(context::startup::Anchor::Artifact)
                        .or_else(|| item.as_deref().map(context::startup::Anchor::Item)),
                    subject_only,
                    json,
                    comparison,
                );
                Ok(0)
            } else if journal.is_some() {
                journal::run(
                    &ctx,
                    journal::JournalCmd::Catchup {
                        limit,
                        json,
                        archived: archived || all,
                    },
                    false,
                )
            } else if let Some(target_thread) = thread {
                commands::messaging::catchup_thread(&ctx, &target_thread, with_delegates, json)
            } else if let Some(target) = session {
                let target_session = (!target.is_empty()).then_some(target.as_str());
                commands::rescue(
                    &ctx,
                    None,
                    target_session,
                    target_harness.as_deref(),
                    None,
                    json,
                    false,
                    transcript,
                    tail,
                )
            } else if workspace || here {
                let scope = workspace_scope(None, here)?;
                let view = if all {
                    commands::WorkspaceView::Backlog {
                        since: None,
                        items: false,
                        active: false,
                        all: true,
                        scope,
                        show_unreachable: false,
                        show_retired: false,
                        rank_by: commands::RankBasis::Blocking,
                    }
                } else {
                    commands::WorkspaceView::Inbox { scope }
                };
                commands::workspace(&ctx, view, json)
            } else if transcript {
                let explicit = select(change)?;
                dispatch_rescue_subject(&ctx, explicit, false, true, tail, json, &artifact, &infer)
            } else if let Some(reference) = select(change)? {
                if reference.ends_with(".md") {
                    dispatch_rescue_subject(
                        &ctx,
                        Some(reference),
                        false,
                        false,
                        tail,
                        json,
                        &artifact,
                        &infer,
                    )
                } else {
                    context::catchup_change(&ctx, &reference, json || json_selected, None, None)?;
                    Ok(0)
                }
            } else {
                commands::catchup(&ctx, limit, sessions, all, assigned_to.as_deref(), json)
            }
        }
        Cmd::Fr { write } => journal::feature_request(&ctx, write),
        Cmd::Feedback(args) => commands::feedback::run(&ctx, args),
        Cmd::Progress(args) => commands::progress::run(&ctx, args),
        Cmd::Coordinate(args) => commands::coordinate::run(&ctx, args),
        Cmd::Milestone(args) => commands::milestone::run(&ctx, args),
        Cmd::Journal { cmd, global } => {
            journal::run(&ctx, cmd.expect("bare group returned earlier"), global)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn dispatch_rescue_subject(
    ctx: &commands::Ctx,
    explicit: Option<String>,
    take: bool,
    transcript: bool,
    tail: usize,
    json: bool,
    artifact: &impl Fn(&commands::Ctx, Option<&str>) -> Result<Option<String>>,
    infer: &impl Fn(Option<&str>) -> Result<String>,
) -> Result<i32> {
    match artifact(ctx, explicit.as_deref())? {
        Some(file) => {
            if transcript {
                bail!(
                    "--transcript reads the session recorded against a change; \
                     an artifact's record of what happened is its checkpoints"
                );
            }
            journal::rescue_artifact(ctx, &file, json, take)
        }
        None => match explicit {
            Some(reference) => {
                let change = infer(Some(&reference))?;
                commands::rescue(
                    ctx,
                    Some(&change),
                    None,
                    None,
                    None,
                    json,
                    take,
                    transcript,
                    tail,
                )
            }
            None => match infer(None) {
                Ok(change) => commands::rescue(
                    ctx,
                    Some(&change),
                    None,
                    None,
                    None,
                    json,
                    take,
                    transcript,
                    tail,
                ),
                Err(infer_err) => {
                    if take {
                        return Err(infer_err);
                    }
                    commands::rescue(
                        ctx,
                        None,
                        None,
                        None,
                        Some(infer_err),
                        json,
                        false,
                        transcript,
                        tail,
                    )
                }
            },
        },
    }
}

fn dispatch_export(ctx: &commands::Ctx, args: ExportCliArgs) -> Result<i32> {
    commands::export_bundle(
        ctx,
        &args.change,
        &args.output,
        args.since.as_deref(),
        args.objects_json.as_deref(),
        args.git_bundle.as_deref(),
        args.custody_dir.as_deref(),
        args.scope.into(),
        args.json,
    )?;
    Ok(0)
}

fn dispatch_import(ctx: &commands::Ctx, args: ImportCliArgs) -> Result<i32> {
    commands::import_bundle(
        ctx,
        &args.input,
        args.dry_run,
        args.provenance_only,
        args.publisher.as_deref(),
        args.received_sha256.as_deref(),
        args.custody_dir.as_deref(),
        args.json,
    )
    .map(|result| result.exit_code)
}

fn dispatch_accept(ctx: &commands::Ctx, args: AcceptCliArgs) -> Result<i32> {
    commands::accept(
        ctx,
        commands::AcceptArgs {
            input: args.input,
            branch: args.branch,
            publisher: args.publisher,
            received_sha256: args.received_sha256,
            worktree: args.worktree,
            key: args.key,
            contributors: args.contributors,
            solo: args.solo,
            dry_run: args.dry_run,
            json: args.json,
            custody_dir: args.custody_dir,
        },
    )
}

fn dispatch_rewrite(ctx: &commands::Ctx, cmd: RewriteCmd) -> Result<i32> {
    match cmd {
        RewriteCmd::Sign {
            key,
            from,
            include_shared,
            dry_run,
            no_sign,
            retag,
        } => commands::rewrite_sign(
            ctx,
            commands::SignArgs {
                key,
                from,
                include_shared,
                dry_run,
                no_sign,
                retag,
            },
        ),
        RewriteCmd::Trailers {
            edits,
            drop,
            append,
            sync,
            from,
            include_shared,
            key,
            dry_run,
            no_sign,
            retag,
        } => commands::rewrite_trailers(
            ctx,
            commands::TrailerArgs {
                key,
                from,
                include_shared,
                edits,
                drop,
                append,
                sync,
                dry_run,
                no_sign,
                retag,
            },
        ),
    }
}

fn dispatch_cost(ctx: &commands::Ctx, cmd: CostCmd) -> Result<i32> {
    match cmd {
        CostCmd::Show {
            targets,
            tag,
            footprint,
            since,
            until,
            all,
            by,
            allocate,
            idle,
            prices,
            detail,
            commit,
            json,
        } => match commit {
            Some(commit) => {
                commands::show_commit_cost(ctx, &commit, prices.as_deref(), json).map(|_| 0)
            }
            None => {
                let instant = |raw: Option<String>| {
                    raw.map(|raw| crate::journal::parse_since(&raw)).transpose()
                };
                let query = commands::CostQuery {
                    targets,
                    tags: tag,
                    footprint,
                    since: instant(since)?,
                    until: instant(until)?,
                    all,
                    by,
                    allocation: allocate
                        .as_deref()
                        .and_then(commands::CostAllocation::parse),
                    idle,
                    prices,
                };
                commands::show_cost(ctx, &query, json, detail).map(|_| 0)
            }
        },
        CostCmd::Evidence {
            targets,
            tag,
            footprint,
            since,
            until,
            all,
            output_dir,
        } => {
            let instant =
                |raw: Option<String>| raw.map(|raw| crate::journal::parse_since(&raw)).transpose();
            let query = commands::CostQuery {
                targets,
                tags: tag,
                footprint,
                since: instant(since)?,
                until: instant(until)?,
                all,
                ..commands::CostQuery::default()
            };
            commands::export_cost_evidence(ctx, &query, output_dir.as_deref()).map(|_| 0)
        }
        CostCmd::Note { target, all } => {
            commands::note_cost(ctx, target.as_deref(), all).map(|_| 0)
        }
        CostCmd::Retain { target } => commands::retain_cost(ctx, &target).map(|_| 0),
    }
}

#[cfg(test)]
#[path = "cli_tests.rs"]
mod tests;
