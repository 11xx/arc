use super::*;

#[derive(Subcommand)]
pub(super) enum ReplicaCmd {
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
    /// Canonical grouped form of replica accept; same admission, signing, gating,
    /// custody, dry-run, and JSON contract.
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
pub(super) enum ReplicaBundleCmd {
    /// Export one change as a deterministic, versioned JSON bundle.
    ///
    /// Canonical grouped form of bundle export; same closure, Git bundle, custody
    /// sidecar, dry-run, and JSON contract.
    Export(ExportCliArgs),
    /// Import arc-bundle/6 or /5 into this repository's local store.
    ///
    /// Canonical grouped form of bundle import; same admission, provenance, custody,
    /// dry-run, and JSON contract.
    Import(ImportCliArgs),
}

#[derive(Subcommand)]
pub(super) enum ReplicaProvisionalCmd {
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
pub(super) enum ReplicaAuthorityCmd {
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
pub(super) enum SlotsCmd {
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
pub(super) enum ForkCmd {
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
pub(super) enum InstructionsCmd {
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
pub(super) enum RoundsCmd {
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
pub(super) enum ReviewLadderCmd {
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
pub(super) enum PolicyCmd {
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
pub(super) enum ReceiptCmd {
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
pub(super) enum ExternalCmd {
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
pub(super) enum AdmissionCmd {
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
pub(super) enum GatesCmd {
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
pub(super) enum SandboxCmd {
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
pub(super) enum HooksCmd {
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
pub(super) struct ForgeIngestCli {
    /// Change whose append-only ledger receives the read
    pub(super) change: String,
    /// Pre-fetched provider PR JSON file ('-' for stdin)
    #[arg(long)]
    pub(super) file: String,
    /// Input JSON flavor: auto (default), gh, github-rest, or mcp
    #[arg(long, value_enum, default_value = "auto")]
    pub(super) format: forge_ingest::InputFormat,
    /// Provider name recorded in provider_identity (default: github)
    #[arg(long)]
    pub(super) provider: Option<String>,
    /// Override or supply the forge host (e.g. github.com)
    #[arg(long)]
    pub(super) host: Option<String>,
    /// Override or supply the repository as OWNER/REPO
    #[arg(long)]
    pub(super) repo: Option<String>,
    /// Override or supply the pull request number
    #[arg(long)]
    pub(super) pr: Option<u64>,
    /// Override or supply the canonical PR URL
    #[arg(long)]
    pub(super) url: Option<String>,
    /// Override or supply the base repository (OWNER/REPO)
    #[arg(long = "base-repo")]
    pub(super) base_repo: Option<String>,
    /// Override or supply the base branch ref
    #[arg(long = "base-ref")]
    pub(super) base_ref: Option<String>,
    /// Override or supply the head repository (OWNER/REPO)
    #[arg(long = "head-repo")]
    pub(super) head_repo: Option<String>,
    /// Override or supply the head branch ref
    #[arg(long = "head-ref")]
    pub(super) head_ref: Option<String>,
    /// Override or supply the provider-observed head commit SHA
    #[arg(long = "head-sha")]
    pub(super) head_sha: Option<String>,
    /// Override or supply the provider-observed base commit SHA
    #[arg(long = "base-sha")]
    pub(super) base_sha: Option<String>,
    /// Optional supplemental JSON file of PR/issue comments
    #[arg(long = "comments-file")]
    pub(super) comments_file: Option<String>,
    /// Optional supplemental JSON file of PR reviews
    #[arg(long = "reviews-file")]
    pub(super) reviews_file: Option<String>,
    /// Optional supplemental JSON file of check runs or commit statuses
    #[arg(long = "checks-file")]
    pub(super) checks_file: Option<String>,
    /// Mark a collection as truncated/incomplete (repeatable: comments, reviews, checks, pull-request)
    #[arg(long = "truncated", value_name = "COLLECTION")]
    pub(super) truncated: Vec<String>,
    /// Explicit read_id (defaults to a fresh unique read-<ulid>)
    #[arg(long = "read-id")]
    pub(super) read_id: Option<String>,
    /// Explicit RFC 3339 read_at acquisition timestamp (defaults to now UTC)
    #[arg(long = "read-at")]
    pub(super) read_at: Option<String>,
    /// Override the adapter label recorded in the observation
    #[arg(long)]
    pub(super) adapter: Option<String>,
    /// Also write the built arc-forge-observation/1 JSON manifest to FILE
    #[arg(long = "out-manifest", value_name = "FILE")]
    pub(super) out_manifest: Option<PathBuf>,
    /// Also write materialized sha256/<digest> custody files into DIR
    #[arg(long = "out-custody-dir", value_name = "DIR")]
    pub(super) out_custody_dir: Option<PathBuf>,
    /// Build and validate the observation (and optional outputs) without writing to the ledger
    #[arg(long = "dry-run")]
    pub(super) dry_run: bool,
    /// Emit arc-forge-receipt/1 (or with --dry-run, the arc-forge-observation/1 manifest)
    #[arg(long)]
    pub(super) json: bool,
}

#[derive(Subcommand)]
pub(super) enum ForgeCmd {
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
pub(super) enum HistoryCmd {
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
    /// `trailers` to recreate commits and carry recorded revisions forward.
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
pub(super) enum RewriteCmd {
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
pub(super) enum CandidateCmd {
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
pub(super) enum ContextCmd {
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

#[derive(Subcommand)]
pub(super) enum PassCmd {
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
        /// Pass ID printed by arc rounds pass open
        pass_id: String,
        /// Optional note about the completed pass
        #[arg(long)]
        note: Option<String>,
    },
    /// Declare that a review pass ended without completion
    Abandon {
        /// Pass ID printed by arc rounds pass open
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
pub(super) enum CheckpointCmd {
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
pub(super) enum RunCmd {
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
pub(super) enum CostCmd {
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
    /// it carries no commit subject or change title. It counts unmeasured
    /// T3 delegates without including binding instructions or thread links.
    /// A path separator, tilde or control character fails the transport check
    /// for retained cost facts. The refusal identifies the section and line
    /// number without quoting the line. Rerunning replaces each note with a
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
pub(super) enum LedgerCmd {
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
