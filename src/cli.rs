use super::*;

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
pub(super) struct Cli {
    /// Acting identity; see `arc guide identity-options`
    #[arg(long, global = true, hide_short_help = true)]
    pub(super) actor: Option<String>,
    /// Acting harness; see `arc guide identity-options`
    #[arg(long, global = true, hide_short_help = true, env = "ARC_HARNESS")]
    pub(super) harness: Option<String>,
    /// Native acting session; see `arc guide identity-options`
    #[arg(long, global = true, hide_short_help = true, env = "ARC_SESSION")]
    pub(super) session: Option<String>,
    /// Private acting-session link; see `arc guide identity-options`
    #[arg(long, global = true, hide_short_help = true, env = "ARC_SESSION_LINK")]
    pub(super) session_link: Option<String>,
    /// Declared model and effort; see `arc guide identity-options`
    #[arg(long, global = true, hide_short_help = true)]
    pub(super) model: Option<String>,
    /// Represented subject; an empty declared model or effort refuses;
    /// see `arc guide identity-options`
    #[arg(
        long = "on-behalf-of",
        global = true,
        hide_short_help = true,
        env = "ARC_ON_BEHALF_OF"
    )]
    pub(super) on_behalf_of: Option<String>,
    /// Execution boundary; see `arc guide identity-options`
    #[arg(long, global = true, hide_short_help = true, env = "ARC_ROLE")]
    pub(super) role: Option<String>,
    /// Change selection; see `arc guide identity-options`
    #[arg(
        long = "change",
        id = "change_flag",
        global = true,
        hide_short_help = true
    )]
    pub(super) change: Option<String>,
    /// Home-directory prefix; see `arc guide identity-options`
    #[arg(
        long,
        global = true,
        hide_short_help = true,
        env = config::SANDBOX_VAR
    )]
    pub(super) sandbox: Option<String>,
    /// Print one dotted object-key/array-index path from JSON output
    #[arg(long, global = true, hide_short_help = true, conflicts_with = "fields")]
    pub(super) get: Option<String>,
    /// Print a top-level JSON field subset from JSON output (maps over arrays)
    #[arg(long, global = true, hide_short_help = true, conflicts_with = "get")]
    pub(super) fields: Option<String>,
    /// Absent prints the bounded capability map.
    #[command(subcommand)]
    pub(super) cmd: Option<Cmd>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ExecutionRole {
    Implementer,
    Reviewer,
    Lead,
}

impl ExecutionRole {
    pub(super) fn parse(value: Option<&str>) -> Result<Self> {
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
pub(super) struct AnchorOpts {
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
    pub(super) fn to_args(&self) -> AnchorArgs {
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
pub(super) struct BodyOpts {
    /// Inline body text
    #[arg(long)]
    pub(super) body: Option<String>,
    /// Read body from file ('-' for stdin)
    #[arg(long)]
    pub(super) body_file: Option<String>,
}

/// Who a patchset's work belongs to, declared as it is recorded.
#[derive(clap::Args)]
pub(super) struct AttributionOpts {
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
    pub(super) contributors: Option<Vec<String>>,
    /// Record the invoking actor as the sole contributor; a placeholder actor
    /// or a harness:session actor with an empty session refuses
    #[arg(long, conflicts_with = "contributors")]
    pub(super) solo: bool,
}

/// Cross-links a patchset records to where its work was framed.
#[derive(clap::Args)]
pub(super) struct LinkOpts {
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
    pub(super) journal_ref: Vec<String>,
    /// External thread this work belongs to, as SCHEME:ID. Arc stores the
    /// identifiers and never fetches or resolves them
    #[arg(long, value_name = "SCHEME:ID")]
    pub(super) thread: Option<String>,
}

/// CLI spelling of `KeptKind`, kept separate so clap's value names stay a
/// surface decision rather than leaking the ledger's serde spelling.
#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub(super) enum KeptKindArg {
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
pub(super) enum ExecutorRoleArg {
    Implementer,
    Reviewer,
}

impl ExecutorRoleArg {
    pub(super) fn name(self) -> &'static str {
        match self {
            ExecutorRoleArg::Implementer => "implementer",
            ExecutorRoleArg::Reviewer => "reviewer",
        }
    }
}

/// CLI spelling of delivery export scope (`arc replica bundle export --scope`).
#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub(super) enum ExportScopeArg {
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
pub(super) struct ExportCliArgs {
    /// Change to export as a versioned bundle
    pub(super) change: String,
    /// Output file ('-' for stdout)
    #[arg(long)]
    pub(super) output: String,
    /// Export only the events after this history checksum, which the
    /// receiving store must already hold. Repository events in the closure
    /// travel in every bundle, even when the change suffix is empty. An
    /// import that changes this exact prefix requires a full export.
    /// Exports stop below the oldest unresolved provisional reservation
    #[arg(long, value_name = "SHA256")]
    pub(super) since: Option<String>,
    /// Delivery scope: `change-closure` (default verified dependency
    /// closure) or `full-repository` (explicit full repository event
    /// replication)
    #[arg(long, value_enum, default_value_t = ExportScopeArg::ChangeClosure)]
    pub(super) scope: ExportScopeArg,
    /// Write an `arc-bundle-objects/1` JSON envelope with `schema` and
    /// `objects` fields for a transport
    #[arg(long, value_name = "FILE")]
    pub(super) objects_json: Option<String>,
    /// Write a self-contained standard Git bundle carrying the closure's
    /// branch, `refs/arc/{tree,keep,retained,provisional}/<change>/*`, and
    /// every remaining listed Git object without modifying refs or ledger
    #[arg(long, value_name = "FILE")]
    pub(super) git_bundle: Option<String>,
    /// Write the custody sidecar into this new or empty directory
    #[arg(long, value_name = "DIR")]
    pub(super) custody_dir: Option<String>,
    /// Print an arc-export/1 summary with scope, inventory, git-bundle
    /// metadata, and structured custody counts. Requires --output <FILE>;
    /// the summary goes to stdout
    #[arg(long)]
    pub(super) json: bool,
}

#[derive(clap::Args)]
pub(super) struct ImportCliArgs {
    /// Input file ('-' for stdin)
    pub(super) input: String,
    /// Publishing principal asserted by the authenticated receiving caller
    #[arg(long, requires = "received_sha256")]
    pub(super) publisher: Option<String>,
    /// SHA256 of the exact received bytes, supplied by the receiving caller
    #[arg(long, requires = "publisher")]
    pub(super) received_sha256: Option<String>,
    /// Validate and report without writing files, Git objects, events, or refs
    #[arg(long)]
    pub(super) dry_run: bool,
    /// Import events even when listed Git objects are missing, reporting
    /// each missing OID and role. Evidence requires those objects to arrive
    #[arg(long)]
    pub(super) provenance_only: bool,
    /// Install this arc-custody-bundle/1 sidecar directory after judging it
    #[arg(long, value_name = "DIR")]
    pub(super) custody_dir: Option<String>,
    /// Print an arc-import/1 summary with diagnostics and custody counts.
    /// Custody phase is planned, installed or not-supplied. Installed
    /// counts in a planned summary describe the prospective effect
    #[arg(long)]
    pub(super) json: bool,
}

#[derive(clap::Args)]
pub(super) struct AcceptCliArgs {
    /// Delivered arc-bundle/6 or /5 file ('-' for stdin)
    pub(super) input: String,
    /// Existing local branch matching the delivered change branch and latest
    /// patchset head, or its admitted signature-only successor. A rebased
    /// head requires a snapshot on the publishing replica before export;
    /// preserve the implementing actors with --contributors when the
    /// publisher only rebased, export again, and accept the new bundle
    #[arg(long)]
    pub(super) branch: String,
    /// Authenticated receiving caller's enrolled publishing principal
    #[arg(long)]
    pub(super) publisher: String,
    /// SHA256 of the exact received bytes
    #[arg(long)]
    pub(super) received_sha256: String,
    /// Matching clean checkout, or absent path for an owned allocation
    #[arg(long)]
    pub(super) worktree: Option<PathBuf>,
    /// Signing key override; otherwise use Git's configured key
    #[arg(long)]
    pub(super) key: Option<String>,
    /// Explicit contributor actors; defaults to the delivered declaration
    #[arg(long, value_delimiter = ',', conflicts_with = "solo")]
    pub(super) contributors: Option<Vec<String>>,
    /// Declare the acting subject as the sole contributor
    #[arg(long)]
    pub(super) solo: bool,
    /// Validate and report conditional steps without effects
    #[arg(long)]
    pub(super) dry_run: bool,
    /// Emit one arc-accept/1 document, including retained effects and readiness
    #[arg(long)]
    pub(super) json: bool,
    /// Install the arc-custody-bundle/1 sidecar the delivery's bundle binds
    #[arg(long, value_name = "DIR")]
    pub(super) custody_dir: Option<String>,
}

#[derive(Subcommand)]
pub(super) enum Cmd {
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
        /// Only changes opened by this actor; filters only when typed after `list` without `--debt`
        #[arg(long)]
        actor: Option<String>,
        /// Only changes opened from this harness; filters only when typed after `list` without `--debt`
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
    /// land` prints that advice once it has merged such a change; the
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
    /// `danger` resolves the effective protected-path range (`arc guide debt-policy`)
    /// and carries `opening_range` and `effective_range` whenever the effective base
    /// differs from the opening base.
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
    /// coverage, gating eligibility, the selected authorizing verdict, and `danger`
    /// (with `opening_range` and `effective_range` when the effective danger base
    /// differs from the opening base; see `arc guide debt-policy`).
    /// A `none = "<reason>"` declaration in the invoking checkout's
    /// .arc/changelog.toml silences no-changelog-entry and prints its reason;
    /// JSON includes the optional changelog_none reason. This declaration
    /// uses the invoking checkout, like debt advisory thresholds, rather than
    /// the change's target branch. An unreadable declaration warns on stderr
    /// and declares nothing; readiness and the exit code are unchanged.
    /// Contribution-trailer advice never changes readiness or the exit code:
    /// a commit lacking an applicable projected role trailer (`Planned-by`,
    /// `Implemented-by`, `Reviewed-by`, `Orchestrated-by`) notes auto-stamping
    /// by `arc land` and `arc land --together` when enabled and names `arc history rewrite
    /// trailers --sync` (plus `--from <rev> --append <line>` when bulk-safe),
    /// and a role line carrying a placeholder or a session id names `arc history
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
        /// An authority offer in flight reports a `land --provisional --dry-run`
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
        /// Take over another session's stale or expired claim (same takeover as `catchup --session` / `claim --take`)
        #[arg(long, conflicts_with_all = ["ttl", "stage_budget", "takeover", "because", "release", "outcome"])]
        take: bool,
        /// Emit arc-rescue/5 JSON output (with --take)
        #[arg(long, requires = "take")]
        json: bool,
        /// Release the advisory executor claim instead of acquiring one
        #[arg(long, conflicts_with_all = ["ttl", "stage_budget", "takeover", "because", "take", "json"])]
        release: bool,
        /// How work on a journal artifact stopped (with --release, artifacts only; default paused)
        #[arg(long, requires = "release", value_parser = ["paused", "abandoned", "expired"])]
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
    /// Keep a fact this work discovered, so `arc catchup` hands it back to a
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
        /// a second judgment, and `arc list --provisional` finds it until
        /// they do. Obligation selection follows approval's local-first
        /// verdict history; a trusted foreign claim cannot create one beside
        /// an authoritative local judgment. Use it when the reviewer's
        /// judgment has not been validated: an unproven model, a rushed pass,
        /// a reviewer outside their competence. arc never infers this; naming
        /// which reviewers are proven would be a routing opinion it does not
        /// hold
        #[arg(long, value_name = "REASON", requires = "verdict")]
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
    /// `--base`, and final integration checks (`arc check`, `arc land`) continue to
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
    /// signature, whatever the repository configures for commits it makes; `arc history rewrite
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
    /// Leased fixed-path checkouts kept across changes, declared by [slots]
    /// in .arc/worktrees.toml (see arc guide slots).
    ///
    /// begin --slot leases a slot; land and close release it. These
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
    /// holds the target, integration takes over the change's recorded checkout
    /// only when it is a non-symlink worktree arc created with a matching owner
    /// marker, a leased slot with matching lease token and pool registration, or
    /// the primary checkout moved by `begin --no-worktree`; an external or
    /// host-owned linked worktree is refused. Integration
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
    /// `arc history rewrite trailers --from <rev> --edits <file>` before integration.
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
    Land {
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
        /// survives closure and `arc list --debt` finds it; discharge it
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
        /// final-round integration and `arc land --together` record them respectively, and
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
    /// Record a review obligation this change carries, or set its triage importance rank
    ///
    /// To list obligations or export an audit packet, use `arc list --debt`.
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
        /// final-round integration and `arc land --together` record them respectively, and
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
    /// with import and spool provenance. Stale filings name the `arc journal list --filed` query;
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
    /// `--limit` with a `+N more: arc list --debt` pointer; unowned branches, merged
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
        /// read-only journal orientation view). With --startup, inspect one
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
