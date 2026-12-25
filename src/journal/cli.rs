use super::*;

#[derive(Subcommand)]
pub enum LaneCmd {
    /// Open or replace an advisory work lane
    ///
    /// A lane's owner is the declared harness and session together, so both
    /// must be given. Opening replaces only that owner's own previous lane;
    /// another harness presenting the same session string keeps its lane.
    /// Liveness follows the owner's latest recorded activity by timestamp,
    /// whatever order records reached the log in; a spooled write promoted
    /// late never lowers it.
    /// Ownership checks and lane changes share the journal transition lock.
    Open {
        /// Kebab-case topic slug naming the lane
        topic: String,
        /// Journal topics this lane covers, so `journal open` can annotate
        /// the items another session is already holding
        #[arg(long)]
        scope: Option<String>,
        /// How long the lane stays live without activity (e.g. 30m, 2h)
        #[arg(long, default_value = "2h")]
        ttl: String,
        /// What the lane is currently doing, shown beside it
        #[arg(long)]
        status: Option<String>,
        /// Read the lane status from a file ('-' for stdin)
        #[arg(long, conflicts_with = "status")]
        status_file: Option<String>,
        /// Advisory arc-work-intent/1 JSON scoped to --item. See arc coordinate --help
        #[arg(long, requires = "item", value_name = "JSON")]
        intent: Option<String>,
        /// Progress series item this lane is working on (`<series>:<item>`),
        /// surfaced as an advisory pre-change claim on `arc progress`
        #[arg(long)]
        item: Option<String>,
    },
    /// Renew a lane owned by this harness and session.
    /// Recorded renewal requires both owner coordinates and compares them verbatim.
    /// Lane existence and ownership are checked before status input and again
    /// under the transition lock; opening and closure share that lock
    Renew {
        /// The lane to renew
        topic: String,
        /// Replace the liveness window (defaults to the lane's current one)
        #[arg(long)]
        ttl: Option<String>,
        /// Replace what the lane is currently doing
        #[arg(long)]
        status: Option<String>,
        /// Read the lane status from a file ('-' for stdin)
        #[arg(long, conflicts_with = "status")]
        status_file: Option<String>,
    },
    /// Close a lane
    ///
    /// A live lane closes only for the owning harness and session; a stale
    /// one closes for anyone with `--outcome expired`. Recorded closure requires
    /// both owner coordinates; foreign expiry is checked at the event timestamp.
    /// Ownership checks and lane changes share the journal transition lock.
    Close {
        /// The lane to close
        topic: String,
        /// How the lane ended
        #[arg(long, value_enum, default_value = "done")]
        outcome: LaneOutcome,
        /// Free-text detail recorded with the closure
        #[arg(long)]
        note: Option<String>,
    },
    /// List current live and stale lanes
    /// Records no events; ledger reads do not require a parseable append policy.
    List {
        /// Emit the machine-readable JSON view instead of text
        #[arg(long)]
        json: bool,
    },
}

/// The source coordinate a write may declare.
///
/// A key names one item inside a source, so it is refused without the source
/// it indexes into rather than recorded as a bare label.
#[derive(clap::Args, Clone)]
pub struct SourceArgs {
    /// What this item was distilled from, as space-separated `key=value`
    /// pairs naming either a recorded session or an intake item. A session
    /// needs `harness=<name> session=<id> ts=<rfc3339>`, with `turn=<n>`,
    /// `schema=<name>`, and `coverage=<state>` recorded only when supplied.
    /// An intake item is exactly `intake=<name> item=<id>`: a name matching
    /// `[a-z][a-z0-9-]{0,31}` and one token of at most 128 bytes. The two
    /// forms never mix. No transcript text or item body enters the journal
    #[arg(long, value_name = "SPEC")]
    pub source: Option<String>,
    /// One nonempty token without whitespace or controls naming an item
    /// inside that source. A later write under
    /// the same key records nothing and reports the existing item's
    /// disposition instead. The source half of that identity is the harness
    /// and session for a recorded session, and the intake and item for an
    /// intake item, whichever session writes
    #[arg(long, value_name = "KEY", requires = "source")]
    pub item_key: Option<String>,
}

/// The arguments every kind-writing verb takes. `note --kind <k>` and the
/// kind's own subcommand are the same write; the subcommand exists so the
/// closed set is legible from `arc journal --help` rather than from a flag's
/// value enum.
#[derive(clap::Args)]
pub struct KindWrite {
    /// Kebab-case topic slug
    pub topic: String,
    /// Body source: a file path, or '-' for stdin (written verbatim)
    #[arg(long)]
    pub body_file: Option<String>,
    /// Title for the `# <title>` heading; refuses if the body already opens
    /// with an H1 (`# `); a body opening on prose is otherwise headed from the
    /// topic slug
    #[arg(long)]
    pub title: Option<String>,
    /// Scaffold template around the body (.arc/templates/<name>.md or a
    /// built-in: sol-low, sol-high, reviewer, bounded, discussion, feedback).
    /// The body takes the place of the template's `{{body}}` line, or follows
    /// a template without one; a heading the body opens with stays the
    /// artifact's first line
    #[arg(long, conflicts_with = "no_scaffold")]
    pub scaffold: Option<String>,
    /// Record the body alone, without the kind's default scaffold
    #[arg(long)]
    pub no_scaffold: bool,
    #[command(flatten)]
    pub source: SourceArgs,
    /// Write to the repository-local outbox instead of the journal, for a
    /// caller that cannot reach the journal directory. `arc journal spool
    /// --promote` files it later, keeping this write's identity. Cleanup
    /// ownership is optional; an unrecorded owner keeps the checkout
    #[arg(long)]
    pub spool: bool,
    /// Planner identity for a plan artifact; repeat once per planner. Each
    /// value is a one-line JSON object whose only fields are `actor`,
    /// `harness`, `session`, and `model`, each a nonempty string or null. An
    /// absent or null field records nothing, and at least one field must be
    /// a string. Effort is not a field: it rides in `model` as
    /// `<model>#<effort>`. Values join the body's `planned-by:` headers;
    /// omitted, a plan records those headers, or else the invoking identity.
    /// A planner it records with a placeholder harness, session, actor or
    /// model, or a session id as its model, refuses: omit the field
    #[arg(
        long = "planned-by",
        value_name = "JSON",
        conflicts_with = "no_planner"
    )]
    pub planned_by: Vec<String>,
    /// Preserve unknown planner authorship when transporting a plan.
    #[arg(long, conflicts_with = "planned_by")]
    pub no_planner: bool,
    /// Attach a raster image (PNG, JPEG, WebP, or GIF, up to 5 MiB) content-addressed
    /// under `attachments/<sha256>.<ext>` and append its Markdown reference; repeatable.
    /// Source paths are never written into the artifact or event log
    #[arg(long = "attach", value_name = "FILE")]
    pub attach: Vec<PathBuf>,
}

#[derive(Subcommand)]
pub enum JournalCmd {
    /// Print the resolved journal directory (creates nothing)
    ///
    /// Use it when a filesystem path is required. To read an artifact whose
    /// filename is known, `arc journal show <file.md>` needs no path, and
    /// searching the filesystem for the name is never the way to find it.
    ///
    /// Directory precedence and stable anchors: `arc guide journal-resolution`.
    /// `arc journal bind [<dir>]` creates a durable project outside Git.
    /// ARC_JOURNAL_DIR selects a directory; writes under it record no binding.
    /// Records no events; ledger reads do not require a parseable append policy.
    Dir {
        /// Print the cold sibling archive directory
        #[arg(long)]
        archive: bool,
        /// Explain the resolution source and stable anchor
        #[arg(long)]
        explain: bool,
    },
    /// Create and record a durable journal binding for a directory outside Git
    ///
    /// Prints <ai-home>/journals/<directory-path-slug>. The directory must exist
    /// and must be outside arc's home and every journal. Git repositories,
    /// including those with no commits, already imply a journal and refuse.
    /// Existing bindings and configured journal scopes refuse with their path.
    /// ARC_JOURNAL_DIR writes do not record bindings; use bind without the
    /// override to establish a durable project. --global is not supported.
    Bind {
        /// Directory to bind (defaults to the current directory)
        dir: Option<PathBuf>,
    },
    /// Check the journal for malformed or stale state (read-only)
    ///
    /// Exits 0 when the journal is clean or carries only advice, and 1 when it
    /// reports a problem. A journal that cannot be read at all also exits 1,
    /// with the error on stderr and no report; a usage error exits 2.
    /// Question state and corrections follow event-log append order.
    /// Transition checks include complete successor publication evidence and
    /// source retirement, with both hot and archived bodies considered. Position
    /// and evidence blocks are matched to their typed events for every artifact
    /// kind in both storage tiers. A missing half, ambiguous keyed evidence
    /// receipt or mismatch with the recorded payload is a problem. Indented
    /// code and unrecorded fenced entry examples are prose; recorded position,
    /// evidence, question, and answer markers terminate an open fence, and a
    /// heading repeating an entry ID already met is a quotation.
    /// Records no events; ledger reads do not require a parseable append policy.
    Doctor {
        /// Emit JSON with the journal dir, the problems, and the advice
        #[arg(long)]
        json: bool,
    },
    /// List journal writes parked in the repository-local outbox, for a
    /// caller that could not reach the journal directory. Unrecorded cleanup
    /// ownership keeps the checkout after promotion
    Spool {
        /// File each spooled write into the journal, oldest first, keeping
        /// the identity and timestamp it was spooled with and naming this caller
        /// as its promoter. A conflicting source key leaves the spooled write
        /// in the outbox. Events replay at their promotion append positions
        #[arg(long)]
        promote: bool,
    },
    /// Write a timestamped artifact and append its journal line
    Note {
        #[command(flatten)]
        write: KindWrite,
        /// Artifact kind (closed set). Defaults to `note`. `later`, `incident`,
        /// and `review` share this write path cleanly; distinct write verbs
        /// keep separate contracts (`log` stays a log-only event without a file).
        /// `arc journal discussion <topic>` opens a discussion with the same
        /// options and default `discussion` scaffold as `--kind discussion`
        #[arg(long, value_enum, default_value = "note")]
        kind: JournalKind,
    },
    /// File a proposal nobody is building yet
    FeatureRequest {
        #[command(flatten)]
        write: KindWrite,
    },
    /// Record work waiting for a session
    Todo {
        #[command(flatten)]
        write: KindWrite,
    },
    /// Hand an unfinished thread to the next session
    Handoff {
        #[command(flatten)]
        write: KindWrite,
        /// Prepend a `## State` section read from the repository: branch,
        /// head, distance from the change's target, dirty or clean, the
        /// worktree, the change and its claim, open queue depth, child changes
        /// targeting the current branch, related sibling projects, active
        /// advisory delegates (when in live T3 or `--include-delegates`), and
        /// the installed Arc build and primary repository head. Confirmed local
        /// checkouts also record an advisory change and observed head for
        /// resume. Refused outside a Git repository
        #[arg(long)]
        derive: bool,
        /// Name the checkpoint this handoff stops at: a line naming it and
        /// its revision is added to the body. Refused when this repository
        /// records no checkpoint by that name, and with `--global`
        #[arg(long, value_name = "NAME")]
        checkpoint: Option<String>,
        /// Release live claims held by the acting session on open changes in
        /// the local ledger (when present) and open journal artifacts (with
        /// outcome `paused`)
        #[arg(long = "release-claims")]
        release_claims: bool,
        /// Include a related sibling project in derived handoff state; repeat
        /// for multiple projects (requires `--derive`)
        #[arg(long = "related-project", value_name = "PROJECT", requires = "derive")]
        related_project: Vec<String>,
        /// Include a non-authoritative advisory list of running or undelivered
        /// T3 delegates in derived handoff state (automatic inside a live T3
        /// thread; requires `--derive`)
        #[arg(long = "include-delegates", requires = "derive")]
        include_delegates: bool,
    },
    /// Attach an advisory change and observed head to an unlinked local handoff
    ///
    /// Supply a bare recorded handoff filename, exact local change ID and
    /// full local commit ID observed when the handoff was written. The
    /// association is a declaration. Arc cannot verify the past checkout
    /// from the body. This appends a journal event and grants no authority.
    LinkHandoff {
        /// Recorded handoff filename in this project journal
        file: String,
        /// Exact local change ID
        change: String,
        /// Full commit ID observed when the handoff was written
        head: String,
    },
    /// Record a plan before it becomes work
    Plan {
        #[command(flatten)]
        write: KindWrite,
    },
    /// Record what a piece of work concluded
    Conclusion {
        #[command(flatten)]
        write: KindWrite,
    },
    /// Record a settled decision, which is what resolves a discussion.
    /// With `--resolves <discussion>` and `--basis agreed|ruling`, binds the
    /// decision structurally to the discussion's recorded convergence, exact
    /// accepted position revision, observed round count, and optional operative
    /// scope (`--scope`, e.g. `plan-only`, `design`, `execute`). Refuses
    /// `--basis agreed` without a standing acceptance and refuses `--rounds`
    /// contradicted by the recorded exchange.
    Decision {
        #[command(flatten)]
        write: KindWrite,
        /// Bare local discussion filename resolved by this decision
        #[arg(long, value_name = "FILE")]
        resolves: Option<String>,
        /// Structural decision basis: `agreed` requires a standing exact
        /// acceptance on `--resolves`; `ruling` records an explicit resolution
        #[arg(long, value_enum)]
        basis: Option<DecisionBasis>,
        /// Position ID whose exact recorded resolution this decision adopts
        /// (binds its current revision digest; requires `--resolves`)
        #[arg(long, value_name = "POSITION_ID")]
        accepted: Option<String>,
        /// Observed discussion round count this decision rests on; refused
        /// when the recorded exchange contradicts it (requires `--resolves`)
        #[arg(long, value_name = "N")]
        rounds: Option<usize>,
        /// Operative scope authorized by this decision (e.g. `plan-only`,
        /// `design`, `execute`, or a concise one-line scope statement). Never
        /// collapses a proposal or plan-only scope into execution permission or
        /// dispatch delivery (requires `--basis`)
        #[arg(long = "scope", value_name = "TEXT")]
        operative_scope: Option<String>,
    },
    /// Record a durable fact, surfaced by `catchup` every session.
    /// --global selects the operator journal; bodies are read with show.
    Memory {
        #[command(flatten)]
        write: KindWrite,
    },
    /// Record tool or workflow friction observed in this project
    Feedback {
        #[command(flatten)]
        write: KindWrite,
    },
    /// Append a log-only journal line (no artifact file is created).
    /// Prepared appends and promotions recover before writing; unprepared
    /// torn trailing lines refuse with a command preserving their bytes.
    /// With `--source --item-key --outcome no-action` the line is the standing
    /// answer that this source item needs no work, so a later scan of the same
    /// session is answered without an artifact entering any queue
    Log {
        /// Kebab-case topic slug
        topic: String,
        /// Free-text journal message
        message: String,
        #[command(flatten)]
        source: SourceArgs,
        /// Record this source item as needing no work at all. `no-action` is
        /// the only outcome a log line can carry: every other disposition
        /// belongs to an artifact
        #[arg(long, value_parser = [NO_ACTION], requires = "item_key")]
        outcome: Option<String>,
        /// Write to the repository-local outbox instead of the journal, for a
        /// caller that cannot reach the journal directory. Cleanup ownership is
        /// optional; an unrecorded owner keeps the checkout
        #[arg(long)]
        spool: bool,
    },
    /// Record a further source of an existing artifact: another recorded
    /// session, or an intake item. One item may be evidenced by several
    /// sources; this appends the extra coordinate as an event and never
    /// touches the artifact's body
    SourceAttach {
        /// Artifact filename inside the journal dir (a name, not a path)
        filename: String,
        /// Source to attach, in the `--source` grammar of the write verbs:
        /// `harness=<name> session=<id> ts=<rfc3339>` with optional `turn=`,
        /// `schema=` and `coverage=`, or `intake=<name> item=<id>`
        #[arg(long, value_name = "SPEC")]
        source: String,
        /// This caller's key for the item inside that source
        #[arg(long, value_name = "KEY")]
        item_key: Option<String>,
    },
    /// What one recorded session, or one intake item, already produced here:
    /// every item key filed against it, its disposition, the artifact when
    /// one exists, and the events behind it (journal-source/2). Typed links
    /// include their recorded writer and withdrawals. Evidence events
    /// identify the block and its writer separately from the source. This is what
    /// makes a repeated scan cheap — an item already filed, discharged, or
    /// judged to need no action answers for itself instead of being
    /// distilled again. Name a recording with `--harness` and `--session`,
    /// or an intake item with `--intake` and `--item`.
    /// Records no events; ledger reads do not require a parseable append policy.
    #[command(group(
        clap::ArgGroup::new("origin")
            .required(true)
            .args(["harness", "intake"])
    ))]
    Source {
        /// The recording's harness, as the source reference recorded it
        #[arg(long, requires = "session")]
        harness: Option<String>,
        /// The native session id, as the source reference recorded it
        #[arg(long, requires = "harness")]
        session: Option<String>,
        /// The intake's name, as `--source intake=<name>` recorded it
        #[arg(long, requires = "item", conflicts_with_all = ["harness", "session"])]
        intake: Option<String>,
        /// The intake item's ID, as `--source item=<id>` recorded it
        #[arg(long, requires = "intake", conflicts_with_all = ["harness", "session"])]
        item: Option<String>,
        /// Report only this item key
        #[arg(long, value_name = "KEY")]
        item_key: Option<String>,
        /// Emit structured JSON instead of text
        #[arg(long)]
        json: bool,
    },
    /// Compare local filings, pickup, delivery evidence and gaps (arc-journal-reconcile/1)
    ///
    /// Reads one journal and its local ledger. Select the operator journal explicitly
    /// with --global. The default covers live unpinned work including feedback.
    /// Use --scope actionable for a historical cohort, or --scope all to include
    /// references. Bounds and kinds filter before counting. An exact file is
    /// compared with current work but counts only itself. Pending transitions and
    /// up to 20 possible lost follow-ups sit outside the current queue counts.
    ///
    /// Recorded lineage, citations, promotions and waits retain their own standing.
    /// Exact nonblank bytes, brief digests, plan slices and keyed origins suggest
    /// overlap. A shared topic or effective title is only a search hint. Counts of
    /// pickup outcomes can overlap across slices. A landing or a recorded done
    /// outcome alone establishes neither full coverage, acceptance nor deployment.
    /// Probe results bind their own briefs and revisions. Staleness follows filed
    /// activity, independently of handoff age, verification and lease expiry.
    /// Gaps mean partial observations. No foreign ledger or registry is consulted.
    /// For a non-Git binding outside the project slug, set ARC_JOURNAL_DIR.
    ///
    /// --history expands one file, typed entry or exact change/event pair,
    /// including archived records and withdrawn links. It skips cohort overlap.
    /// Each expansion lists up to 20 direct links, artifacts, changes and topic
    /// hints, 20 recent records per file and 20 kept facts and cited events per
    /// change. Excerpts quote the first 1024 characters. Follow inspect commands
    /// for complete reasoning and check whether stated conditions still hold.
    /// A declared hypothesis or citation is unverified. A changed target
    /// preserves the original judgment without establishing its current scope.
    /// A standing distinct link to a whole file excludes only that pair from
    /// comparisons while both bodies match. Larger groups name excluded pairs.
    Reconcile(reconcile::Options),
    /// Add a position block to an artifact and emit a typed `position` event.
    /// `--stance` writes the `Position: for | against | amend` line above the
    /// body; without it, the body can provide that line itself. `--accepts
    /// <position-id>` records exact acceptance of that position's current
    /// recorded revision; any body text is preserved as commentary without
    /// amending the accepted resolution, and `--stance amend` or `against` is
    /// refused. Conditional acceptance is `--stance amend` without `--accepts`.
    /// Use `arc journal position <file> --body-file - --question <id> --option
    /// <opt>` to argue under one branch of an open question instead of
    /// unconditionally. Target availability is checked before reading the body
    /// and again under the transition lock. Refusals on closed or consumed
    /// discussions state that the position was not lost and print a runnable
    /// evidence or successor command.
    Position {
        /// Artifact filename inside the journal dir (a name, not a path)
        filename: String,
        /// Position or item this answers: a position ID, legacy timestamp, or
        /// item slug. Quote the claim answered on the line below the stance
        #[arg(long = "ref")]
        reference: Option<String>,
        /// Body source: a file path, or '-' for stdin (the position argument,
        /// written verbatim below a tool-computed `### Position` heading).
        /// Optional when `--accepts` is given
        #[arg(long, required_unless_present = "accepts")]
        body_file: Option<String>,
        /// Stance to write above the body and record on the typed event. Omit
        /// this when the body already opens with its own `Position:` line.
        #[arg(long, value_enum)]
        stance: Option<PositionStance>,
        /// Position ID whose exact recorded resolution this position accepts.
        /// Binds the target position's current revision digest so later edits
        /// or amendments do not carry acceptance forward; incompatible with
        /// `--stance amend` or `against`
        #[arg(long, value_name = "POSITION_ID")]
        accepts: Option<String>,
        /// Argue under one option of an open question, rather than
        /// unconditionally. Pass the question ID; `--option` names the branch
        #[arg(long)]
        question: Option<String>,
        /// The option this position argues under; requires `--question`
        #[arg(long)]
        option: Option<String>,
        /// Explicitly append to an unresolved discussion in cold storage.
        #[arg(long)]
        archived: bool,
        /// Attach a raster image (PNG, JPEG, WebP, or GIF, up to 5 MiB) content-addressed
        /// under `attachments/<sha256>.<ext>` and append its Markdown reference; repeatable
        #[arg(long = "attach", value_name = "FILE")]
        attach: Vec<PathBuf>,
    },
    /// Append an evidence block to a live artifact of any kind and emit a typed
    /// `evidence` event. Use it to add a finding, an option, or a revised
    /// section to a todo, feature request, plan, or other live item instead of
    /// filing a successor. The block is append-only, states no stance, and
    /// never enters a stance tally: argue a discussion with `arc journal
    /// position`, and replace a recorded field with `arc journal correct`. A
    /// consumed artifact refuses; file a successor. `show` prints the block,
    /// `filed` counts it per item, and it is recorded activity, so it keeps an
    /// open item from going stale. Structural position headings in the body
    /// refuse; fenced and indented examples are prose. Target availability is
    /// checked before reading the body and again under the transition lock.
    /// Evidence cannot be appended in cold storage;
    /// use `journal unarchive` before appending. `append` names the same
    /// command for a living document that grows by sections.
    ///
    /// A source records provenance separately from the writer. Add an item key
    /// for a recoverable append. The receipt names the original artifact,
    /// disposition and evidence ID even on a different target or after archive.
    /// Retries compare the trimmed title, published body (final newlines
    /// normalized) and ordered attachments. Generated image labels use their
    /// order so identical bytes can be supplied under a different filename.
    /// A mismatch refuses. Earlier filings
    /// and legacy records answer with their existing disposition without
    /// comparing payloads. Keyed evidence refuses unrecorded evidence blocks
    /// and embedded structural entry headings. Without a key each submission
    /// appends a new block.
    ///
    /// --relation binds a reason to --ref FILE[#ENTRY] with the whole target
    /// --basis from journal reconcile, or to an exact local --cite-change and --cite-event,
    /// or both. Partial fulfillment requires --portion and --residual FILE.
    /// Targets and residuals can be archived or consumed. Only the receiving
    /// artifact must be live and hot. Declare an actor or harness and session.
    /// The complete link participates in retry identity. Withdraw by evidence
    /// ID with journal retract, even after archival. No link settles a question,
    /// closes work or grants permission. Inspect either end with journal
    /// reconcile FILE --history. Local references accompany journal exports.
    #[command(visible_alias = "append")]
    Evidence {
        #[command(flatten)]
        link: Box<relations::Options>,
        /// Declare applicability or record a witnessed deployment for one series item.
        /// See `arc guide settlement` for JSON fields, identity and withdrawal rules.
        #[arg(long, value_name = "JSON", conflicts_with = "relation")]
        deployment: Option<String>,
        #[command(flatten)]
        source: SourceArgs,
        /// Artifact filename inside the journal dir (a name, not a path)
        filename: String,
        /// Body source: a file path, or '-' for stdin (written verbatim below
        /// a tool-computed `### Evidence` heading). Optional when `--attach` is given
        #[arg(long, required_unless_present = "attach")]
        body_file: Option<String>,
        /// One line naming the block, written after the heading's writer and
        /// time and recorded on the event; a rendered page and its contents
        /// use it in place of "Evidence". `journal correct --target <evd-id>
        /// --field title` amends it
        #[arg(long)]
        title: Option<String>,
        /// Attach a raster image (PNG, JPEG, WebP, or GIF, up to 5 MiB) content-addressed
        /// under `attachments/<sha256>.<ext>` and append its Markdown reference; repeatable
        #[arg(long = "attach", value_name = "FILE")]
        attach: Vec<PathBuf>,
    },
    /// Record that an artifact was checked against the project's source at the
    /// current anchor revision. The revision is omitted when the anchor has no
    /// Git head; the stamp appears on the open queue until the artifact is
    /// consumed or the anchor moves.
    Verified {
        /// Artifact filename inside the journal dir (a name, not a path)
        filename: String,
        /// Optional context for what the source check established
        #[arg(long)]
        note: Option<String>,
    },
    /// Pin an artifact as a standing reference and emit a typed `pinned`
    /// event. A pin is a fact about an artifact of any kind, consumed or not,
    /// so a research note, a finished plan, or a discussion can each be one.
    /// `catchup` lists pins first; a pinned artifact never enters `open` or
    /// the queues read from it, is never stale in `filed`, is skipped by
    /// `archive --consumed`, and refuses `archive` and `relocate` until
    /// unpinned. The artifact must be in hot storage. Pinning again with the
    /// recorded reason and guide name writes nothing. `--guide` gives the
    /// pin a run-time guide route; see `arc guide guide-topics`. Omitting
    /// `--guide` preserves an existing guide name
    Pin {
        /// Artifact filename inside the journal dir (a name, not a path)
        filename: String,
        /// One line saying why the artifact stays visible
        #[arg(long)]
        reason: Option<String>,
        /// Kebab-case guide topic, distinct from built-in topics and command routes
        #[arg(long, value_name = "TOPIC")]
        guide: Option<String>,
    },
    /// Remove an artifact's pin and emit a typed `unpinned` event, returning
    /// an actionable artifact to the queues and removing its run-time guide
    /// route, if any. An artifact that is not pinned refuses
    Unpin {
        /// Artifact filename inside the journal dir (a name, not a path)
        filename: String,
    },
    /// List pinned artifacts, most recently active first: title, reason, the
    /// count of appended blocks and the newest one, and storage when the body
    /// is not hot, and the published copy (arc-journal-pins/1). `--global`
    /// lists the operator journal's pins; `arc workspace pins` lists every
    /// project's.
    /// Records no events; ledger reads do not require a parseable append policy.
    Pins {
        /// Emit structured JSON instead of text
        #[arg(long)]
        json: bool,
    },
    /// Render an artifact as a standalone HTML page for reading away from
    /// the terminal: its title as corrected, its body, every appended block
    /// under its title, and a table of contents, which a narrow screen shows
    /// folded when it has more than eight entries. The page has no scripts and
    /// sends no referrer; raw HTML shows as code, links keep only http(s),
    /// mailto and in-page anchors, and images load over https or from verified
    /// journal attachments (`attachments/<sha256>.<ext>`) embedded inline as
    /// `data:` raster image URIs. Missing or corrupt attachments degrade to an
    /// escaped notice and warn on stderr. An
    /// artifact address in the text links to that artifact's published copy,
    /// or to its block on this page. A home-directory path, a path under a
    /// directory arc knows is local, a private, shared or link-local address,
    /// or a private host name refuses, naming each; `--strip-private`
    /// replaces them in the page (and strips embedded image metadata) and
    /// `--keep-private` renders them as written. This includes embedded image
    /// metadata, withdrawal reasons, and published destinations.
    /// Stripping a private destination leaves the citation as text.
    /// Reads the address forms `show` takes. Several addresses
    /// render in one run with `--json`, which reads each journal's event log
    /// once; an address that fails is reported in its entry and the rest
    /// still render, exiting 16.
    /// Records no events; ledger reads do not require a parseable append policy.
    Render {
        /// Artifact address: a filename, `<project>::<file>`,
        /// `<journal-dir>::<file>`, or a topic for its newest live artifact.
        /// Several need `--json`
        #[arg(required = true, value_name = "ADDRESS")]
        addresses: Vec<String>,
        /// Write the output to this file instead of stdout. Rendering to the
        /// same path each time lets a publisher that maps paths to copies
        /// update the same one
        #[arg(long, value_name = "FILE")]
        out: Option<PathBuf>,
        /// Replace each private stretch with a placeholder naming its kind,
        /// in the page only, instead of refusing
        #[arg(long, conflicts_with = "keep_private")]
        strip_private: bool,
        /// Render private text as written, for a page that stays on its
        /// owner's network. The count still shows on stderr and in `--json`
        #[arg(long)]
        keep_private: bool,
        /// Only the page's markup (header, contents and text) for a host page
        /// that supplies the document, the stylesheet and a footer. Carries
        /// no render date, so the same journal gives the same bytes
        #[arg(long)]
        fragment: bool,
        /// One `arc-journal-render/1` document: the stylesheet once, then per
        /// address its journal, file, title, kind, block count, the sha256
        /// and length of the body as read, private stretches found,
        /// published URL and HTML, or the error that stopped it
        #[arg(long)]
        json: bool,
    },
    /// Record where a rendered copy of an artifact lives and emit a typed
    /// `published` event; the latest one is in force. `render`, `pins` and
    /// `catchup` print it, and an address of this artifact in another page
    /// links to it. Arc publishes nothing and never fetches the URL. The body
    /// may be hot or archived; recording the URL in force writes nothing
    Published {
        /// Artifact filename inside the journal dir (a name, not a path)
        filename: String,
        /// The http(s) URL the publisher returned
        #[arg(long)]
        url: String,
    },
    /// Pose a question on a discussion that only a person can settle, and emit
    /// a typed `question` event. Placement is the design: `opening` is answered
    /// before any position is filed, so everyone argues from the same premise;
    /// `closing` is answered once the argument is in. There is no mid-argument
    /// placement — a question that blocks halfway makes the caller watch a run
    /// they delegated. Argue a closing question on both sides first, with
    /// `arc journal position <file> --body-file - --question <id> --option
    /// <opt>`. Pose one with `arc journal question <file> --placement
    /// opening|closing --option A --option B --body-file -`
    Question {
        /// Artifact filename inside the journal dir (a name, not a path)
        filename: String,
        /// When it is answered: `opening` settles a premise before any
        /// position is filed; `closing` settles a choice the argument raised.
        /// There is deliberately no mid-argument placement
        #[arg(long, value_parser = ["opening", "closing"])]
        placement: String,
        /// An answer the question offers; repeat for each. Two or more
        #[arg(long = "option", required = true)]
        options: Vec<String>,
        /// Body source: a file path, or '-' for stdin (what the question asks,
        /// written verbatim below a tool-computed `### Question` heading)
        /// Target availability is checked before reading and again under the
        /// transition lock.
        #[arg(long)]
        body_file: String,
        /// Who may settle it: `person` (the default, what the prose always
        /// meant), `anyone`, or `delegate` with --delegate <name>. A question
        /// marks what this session should not settle alone, not that no
        /// model may answer — an operator who delegated the call names the
        /// delegate
        #[arg(long, value_parser = ["person", "anyone", "delegate"])]
        settle_by: Option<String>,
        /// Settle-by delegate, as the name allowed to answer (use with
        /// --settle-by delegate)
        #[arg(long, requires = "settle_by")]
        delegate: Option<String>,
    },
    /// Append a work checkpoint to an artifact this session has claimed:
    /// where the work stands, what comes next, and what a successor should
    /// read. Requires a live claim held by this identity. Later checkpoints
    /// in one claim are ordinary progress and replace its earlier ones; a
    /// correction names what it replaces with `--supersedes`, and the flag
    /// repeats so a takeover converges several continuations at once
    Checkpoint {
        /// Artifact filename inside the journal dir (a name, not a path)
        filename: String,
        /// Body source: a file path, or '-' for stdin (direction, remaining
        /// work, and rejected approaches, written verbatim below a
        /// tool-computed `### Work checkpoint` heading)
        /// Target availability is checked before reading and again under the
        /// transition lock.
        #[arg(long)]
        body_file: String,
        /// The action a successor should take next
        #[arg(long)]
        next: Option<String>,
        /// The command that says whether the work is good
        #[arg(long)]
        gate: Option<String>,
        /// What the work waits on: `change:<id>`, or free text for anything
        /// outside arc
        #[arg(long)]
        blocker: Option<String>,
        /// The checkpoint this one corrects; repeat to converge several in
        /// one takeover. Every target stays readable
        #[arg(long)]
        supersedes: Vec<String>,
        /// Attach a raster image (PNG, JPEG, WebP, or GIF, up to 5 MiB) content-addressed
        /// under `attachments/<sha256>.<ext>` and append its Markdown reference; repeatable
        #[arg(long = "attach", value_name = "FILE")]
        attach: Vec<PathBuf>,
    },
    /// List the scaffolds a write can add to its body, and print one before
    /// using it. A journal artifact is append-only, so choosing between
    /// `--scaffold`, a kind's default, and `--no-scaffold` blind makes a
    /// wrong guess permanent
    /// Records no events; ledger reads do not require a parseable append policy.
    Scaffolds {
        /// Print this scaffold's declared requirements (if any) and body instead of listing the names
        #[arg(long, value_name = "NAME")]
        show: Option<String>,
        /// Emit the machine-readable JSON view instead of text
        #[arg(long)]
        json: bool,
    },
    /// Every open question, across the journal, or one handle-grouped ballot.
    /// arc records what agents cannot settle alone; it does not ask. This is
    /// the view an agent reads to raise the question through its own harness
    /// prompt — file, id, placement, the options to offer, which branches were
    /// already argued, and any same-journal active progress items or open gated
    /// milestone waves waiting on it (`waited on by:` in text; optional
    /// `waited_by` with `series_items` and `milestone_waves` in
    /// `arc-journal-questions/4` JSON, omitted when empty) — and `answer` is
    /// where the reply comes back. With `--handle <opaque>`, groups every
    /// question delivered under that handle within this journal into immutable
    /// numbered slots (`1..N`) ordered by first delivery, including settled
    /// slots so numbers never shift (`M of N answered`; optional `handle`,
    /// `slot`, `status`, `answer`, and `suggestion_summary` in JSON). Without
    /// `--handle`, prints no slot numbers. `--json` carries the same, for
    /// building the prompt without parsing text. `--html` renders static,
    /// script-free embeddable HTML (`--out FILE`, `--fragment` without the
    /// document wrapper); private text refuses fail-closed by default unless
    /// `--strip-private` replaces stretches with placeholders or
    /// `--keep-private` keeps them for local operator display. Indented code
    /// and unrecorded fenced question and answer examples are prose; recorded
    /// entry, question, and answer markers terminate an open fence, and a
    /// heading repeating an entry ID already met is a quotation.
    /// Records no events; ledger reads do not require a parseable append policy.
    /// Recorded models that are missing, placeholders or session ids print as
    /// model not recorded, qualified by the harness when it is established.
    /// JSON production identities retain raw models with model_recorded: false
    /// when missing, placeholders or session ids; valid models omit the flag.
    Questions {
        /// Group questions delivered under this handle into a numbered ballot
        /// (`1..N`) in first-delivery order (including settled slots)
        #[arg(long, value_name = "OPAQUE")]
        handle: Option<String>,
        /// Include unanswered questions on consumed, archived, or relocated artifacts
        #[arg(long = "include-closed")]
        include_closed: bool,
        /// Emit structured JSON instead of text
        #[arg(long, conflicts_with = "html")]
        json: bool,
        /// Render the ballot or open question queue as static embeddable HTML
        #[arg(long, conflicts_with = "json")]
        html: bool,
        /// Write HTML output to this file instead of stdout (requires `--html`)
        #[arg(long, value_name = "FILE", requires = "html")]
        out: Option<PathBuf>,
        /// Emit only `<style>...</style>` and `<div class="arc-ballot">...</div>`
        /// without `<!DOCTYPE html>`, `<html>`, `<head>`, or `<body>` (requires `--html`)
        #[arg(long, requires = "html")]
        fragment: bool,
        /// Replace detected private stretches with kind placeholders instead of
        /// refusing (requires `--html`)
        #[arg(long, conflicts_with = "keep_private", requires = "html")]
        strip_private: bool,
        /// Render private text verbatim (HTML-escaped) for local operator display,
        /// reporting kept stretch count on stderr when non-zero (requires `--html`)
        #[arg(long, requires = "html")]
        keep_private: bool,
    },
    /// Settle one open question, or answer a handle-grouped ballot in batch.
    /// Each answer append carries its own block digest and precise timestamp,
    /// so answers to a reopened question remain distinct during revision
    /// exchange. Branches that lost stay in the file: a branch argued and not
    /// taken is the only record that the alternative was explored rather than
    /// never considered. After recording an answer, prints one line per active
    /// standing progress item and open gated milestone wave in the same journal
    /// whose wait named the question (`no longer waits on <id>`) with its
    /// derived post-answer readiness (`ready` or remaining blockers), ignoring
    /// retired series, closed milestones, and non-standing or integrated items.
    /// Single mode: `arc journal answer <file> --question <id> --option <chosen>
    /// --body-file -` (or `--other "<answer>"`). Batch mode: `arc journal answer
    /// --handle <opaque> --batch <file|-> [--body-file <file>]`, reading lines
    /// `<slot><letter>`, `<slot>=<option>`, or `<slot> other <text>` (blank
    /// lines and `#` comments ignored). Everything after `=` up to the LF or
    /// CRLF line ending is the exact option, including spaces and tabs.
    /// Letters select positions a through z, ignoring ASCII case. Only use
    /// letters shown on the ballot. A letter naming another option is
    /// ambiguous, and menus over 26 options have no shortcuts.
    /// Batch answering is validated as a
    /// whole, applied in slot order, safe to re-run: invalid, conflicting, or
    /// ambiguous single-letter lines refuse with zero writes, while exact-same
    /// already-settled slots report `already settled` and skip. Pass global
    /// `--on-behalf-of <subject>` when a lead records an operator's reply.
    Answer {
        /// Artifact filename inside the journal dir (a name, not a path;
        /// required in single mode, omitted with `--handle` and `--batch`)
        filename: Option<String>,
        /// The question being settled (required in single mode)
        #[arg(long)]
        question: Option<String>,
        /// The option chosen; must be one the question offered. A typo is
        /// refused rather than silently recorded as an answer nobody offered
        #[arg(long, conflicts_with = "other")]
        option: Option<String>,
        /// An answer none of the offered options expressed, in the answerer's
        /// own words. Recorded as settling the question and as evidence the
        /// option set was inadequate, which `arc journal questions` reports —
        /// a menu the answerer had to step outside of was framed wrong, and
        /// that is worth knowing before the next one is posed
        #[arg(long, value_name = "ANSWER")]
        other: Option<String>,
        /// Body source: a file path, or '-' for stdin (why, written verbatim
        /// below a tool-computed `### Answer` heading). Required in single
        /// mode; optional shared rationale in `--batch` mode (empty when
        /// omitted; cannot be `-` when `--batch -` reads stdin).
        #[arg(long)]
        body_file: Option<String>,
        /// Delivery handle grouping the ballot slots to answer in `--batch`
        /// mode
        #[arg(long, value_name = "OPAQUE")]
        handle: Option<String>,
        /// Batch reply file, or '-' for stdin (`<slot><letter>`,
        /// `<slot>=<option>`, or `<slot> other <text>` per line; requires
        /// `--handle`)
        #[arg(long, value_name = "FILE")]
        batch: Option<String>,
    },
    /// Suggest one of a question's options without settling it. A suggestion
    /// carries the suggesting identity and its reason, shows beside the
    /// question in every question view, and is input to a decision: it never
    /// closes the question and never counts toward the stance tally. Use
    /// `arc journal suggest <file> --question <id> --option <opt> --body-file -`
    Suggest {
        /// Artifact filename inside the journal dir (a name, not a path)
        filename: String,
        /// The open question the suggestion is input to
        #[arg(long)]
        question: String,
        /// The option suggested; must be one the question offered
        #[arg(long)]
        option: String,
        /// Body source: a file path, or '-' for stdin (the reason, recorded
        /// verbatim on the suggestion event)
        /// Target availability is checked before reading and again under the
        /// transition lock.
        #[arg(long)]
        body_file: String,
    },
    /// Record that a caller delivered an open question to somebody. arc keeps
    /// the fact; it sends nothing, holds no messaging credentials, and infers
    /// no delivery from prose. Without it a question queue cannot separate
    /// prompting work still to do from an answer merely pending, so every
    /// question view reports `delivery: unknown|unasked|delivered|answered`.
    /// Deliveries accumulate — asking twice records twice and erases nothing —
    /// and a question waiting on one named delegate accepts only that
    /// delegate. Questions sharing a `--handle` form a numbered ballot in
    /// first-delivery order within one journal. Use `arc journal delivered
    /// <file> --question <id> --to person|anyone|delegate:<name> [--handle
    /// <opaque>]`
    Delivered {
        /// Artifact filename inside the journal dir (a name, not a path)
        filename: String,
        /// The question that was delivered
        #[arg(long)]
        question: String,
        /// Who was asked: `person`, `anyone`, or `delegate:<name>`
        #[arg(long = "to", value_name = "RECIPIENT")]
        to: String,
        /// Whatever opaque identifier the delivery system handed back — a
        /// thread id, a ticket, a message URL. Recorded verbatim so the
        /// delivery can be found again outside arc, and never resolved
        #[arg(long, value_name = "OPAQUE")]
        handle: Option<String>,
    },
    /// Replace one field of one recorded entry without rewriting it. The entry
    /// stays in the artifact as it was filed and a `### Correction` block
    /// records the replacement; derived views read the corrected value.
    /// `--target` names the entry: `artifact`, a position ID, an evidence ID,
    /// a question ID, or `answer:<question id>`. A consumed artifact accepts corrections — it
    /// is closed to new work, but a wrong record stays wrong
    Correct {
        /// Artifact filename inside the journal dir (a name, not a path)
        filename: String,
        /// The entry to correct: `artifact`, a position ID, an evidence ID,
        /// a question ID, or `answer:<question id>`
        #[arg(long)]
        target: String,
        /// The field to replace. Which fields exist depends on the target:
        /// `title` and, on a plan, `planners` on the artifact; `stance`,
        /// `option`, `ref`, `actor`, and `model` on a position; `option`,
        /// `actor`, and `model` on an answer; `actor` and `model` on a
        /// question; `title`, `actor`, and `model` on an evidence block. A corrected actor, model or planner is held to what a
        /// write records: a placeholder or a session id model refuses. A
        /// model is checked against the target entry's session and the invoking
        /// session; an answer target uses its latest settlement, and a
        /// correction of it applies to the settlement it was made against,
        /// not to one that replaced it. Headers and
        /// recorded planner coordinates undergo the same semantic validation
        /// before credit is granted. A planner correction that fails the same
        /// checks when read reads as
        /// `planner_status: malformed` in `show --json`
        #[arg(long, value_parser = CORRECTABLE_FIELDS)]
        field: String,
        /// What the field should have said
        #[arg(long)]
        value: String,
        /// Why the recorded value was wrong
        #[arg(long)]
        note: Option<String>,
    },
    /// Withdraw a recorded entry while leaving it visible. A retracted position
    /// leaves the stance tally and the branches argued under a question; a
    /// retracted answer reopens the question it settled, and answering it again
    /// settles it with the new answer, which a later retraction can withdraw in
    /// turn. Retracted evidence is
    /// marked withdrawn in `show --json`. The block stays in the
    /// artifact, because an argument withdrawn is a different record from an
    /// argument never made. Consumed and archived artifacts accept retractions.
    /// Withdrawing a typed link requires a declared actor or harness and session.
    /// The link, its basis and any residual owner remain readable in history.
    Retract {
        /// Artifact filename inside the journal dir (a name, not a path)
        filename: String,
        /// The entry to withdraw: a position ID, an evidence ID, or `answer:<question id>`
        #[arg(long)]
        target: String,
        /// Body source: a file path, or '-' for stdin (why it is withdrawn,
        /// written verbatim below a tool-computed `### Retraction` heading)
        /// Target availability is checked before reading and again under the
        /// transition lock.
        #[arg(long)]
        body_file: String,
    },
    /// Repair the recorded authorship of one artifact's creation event, in
    /// place. A maintenance operation the operator selects: ordinary journal
    /// mutation stays append-only and no correction block is appended. Only
    /// the named fields and dependent model evidence of the one creation
    /// (`note`) event change; every
    /// other record keeps its bytes, and the previous log is kept as
    /// `events.jsonl.bak`. Repair and every event append share an event-write
    /// lock across the read and replacement. Other event kinds are refused because
    /// their identity carries contribution, decision, or continuation that
    /// provenance repair must not rewrite, and so is a creation event
    /// recording an on-behalf-of subject. `--dry-run` names the exact record
    /// and every other record carrying the replaced identity, and writes
    /// nothing. Legacy placeholder harnesses and sessions read as absent and
    /// do not identify sibling references during repair. A model replacement is a flag declaration compared with the
    /// retained observation; changing harness or session clears that
    /// observation because it belongs to the replaced session. A pending exchange
    /// refuses repair; finish it first with `arc journal import <bundle>`, or
    /// `arc journal --global import <bundle>` for the global journal.
    Reattribute {
        /// Artifact filename this project's journal or its cold archive holds
        /// (a name, not a path). A file only another known journal holds, or
        /// its `<journal-dir>::<file>` reference, is refused naming that
        /// journal and its project, where the repair runs
        filename: String,
        /// The event kind to repair; only the creation event (`note`) is
        /// supported and anything else is refused by name
        #[arg(long, default_value = "note")]
        event: String,
        /// Replacement actor; absent leaves the recorded actor alone. Every
        /// replacement is held to what a write records: a placeholder, or a
        /// session id as the model, refuses, under --dry-run too
        #[arg(long = "set-actor", value_name = "ACTOR")]
        set_actor: Option<String>,
        /// Replacement harness; absent leaves the recorded harness alone
        #[arg(long = "set-harness", value_name = "HARNESS")]
        set_harness: Option<String>,
        /// Replacement session; absent leaves the recorded session alone.
        /// The effective model must not equal this session. Unnamed model
        /// fields otherwise keep their historical values
        #[arg(long = "set-session", value_name = "SESSION")]
        set_session: Option<String>,
        /// Replacement model; absent leaves the recorded model alone.
        /// A model equal to the effective recorded session refuses; a supplied
        /// --set-session selects that session for validation
        #[arg(long = "set-model", value_name = "MODEL")]
        set_model: Option<String>,
        /// Name the record and the other records carrying the replaced
        /// identity, then write nothing
        #[arg(long)]
        dry_run: bool,
    },
    /// Dump understood journal events as newline-delimited JSON in append order.
    /// A trailing line without its newline refuses with a recovery diagnostic.
    /// Owned claim and lane lifecycle events without complete identity are
    /// unsupported; journal doctor reports them.
    /// Records no events; ledger reads do not require a parseable append policy.
    Events {
        /// Cap the number of events (first appended first)
        #[arg(long)]
        limit: Option<usize>,
    },
    /// List actionable artifacts in primary, later, feature-request, and feedback tiers
    ///
    /// Incomplete successors appear separately as pending transitions; they
    /// supply no actionable counts and cannot be promoted. A pinned artifact
    /// is a standing reference, not work, and is left out until unpinned.
    /// Records no events; ledger reads do not require a parseable append policy.
    /// Recorded models that are missing, placeholders or session ids print as
    /// model not recorded, qualified by the harness when it is established.
    /// JSON production identities retain raw models with model_recorded: false
    /// when missing, placeholders or session ids; valid models omit the flag.
    Open {
        /// Restrict to one actionable kind; lower-priority tiers stay separate
        #[arg(long, value_parser = parse_journal_kind_filter)]
        kind: Option<String>,
        /// Emit arc-journal-open/1 JSON, including the pending recovery bucket
        #[arg(long)]
        json: bool,
    },
    /// List artifacts newest first, optionally filtered by kind, consumption
    /// state, storage tier, or view (read-only)
    ///
    /// Hot storage is the default; `--archived` selects the cold archive.
    /// `--kind memory --active` lists live unconsumed memories (matching
    /// `memories`), `--filed` groups filings by writing session (matching
    /// `filed`), and `--inventory` projects lifecycle facts and ledger
    /// coverage (matching `inventory`). `open` and `questions` remain separate
    /// views. With a filename, `show` reads it; with an exact topic,
    /// `show --latest` resolves it.
    /// Records no events; ledger reads do not require a parseable append policy.
    /// Recorded models that are missing, placeholders or session ids print as
    /// model not recorded, qualified by the harness when it is established.
    /// JSON production identities retain raw models with model_recorded: false
    /// when missing, placeholders or session ids; valid models omit the flag.
    List {
        /// Restrict to one kind (with `--inventory`, restricts to one actionable kind)
        #[arg(long, value_parser = parse_journal_kind_filter)]
        kind: Option<String>,
        /// Exclude consumed artifacts (with `--kind memory`, matches the active memory view)
        #[arg(long, conflicts_with_all = ["filed", "inventory", "archived"])]
        active: bool,
        /// Group filed artifacts by writing session with sources, changes, and
        /// consumption outcomes (`arc-journal-filed/1`)
        #[arg(long, conflicts_with_all = ["kind", "inventory", "archived", "file"])]
        filed: bool,
        /// Filter `--filed` by an exact writing or source session id, only when explicitly typed
        #[arg(long)]
        session: Option<String>,
        /// Mark open actionable items stale beyond this many days under `--filed` (default 14)
        #[arg(long, requires = "filed")]
        stale: Option<u64>,
        /// Project orthogonal lifecycle facts and ledger coverage
        /// (`arc-journal-inventory/6`)
        #[arg(long, conflicts_with = "filed")]
        inventory: bool,
        /// Inspect one exact artifact under `--inventory`
        #[arg(long, requires = "inventory", value_name = "FILE")]
        file: Option<String>,
        /// List cold archived artifacts (with `--inventory`, includes terminal and unresolved rows)
        #[arg(long, conflicts_with = "filed")]
        archived: bool,
        /// Emit structured JSON instead of text
        #[arg(long)]
        json: bool,
    },
    /// Print one artifact's raw Markdown body, or one entry inside it, to
    /// stdout (read-only)
    ///
    /// The argument is an address, never a path:
    ///
    ///   <file>                   an artifact in this project's journal
    ///   <entry-id>               one entry, wherever this journal records it
    ///   <project>::<address>     either, in another project's journal, by
    ///                            registered slug or label
    ///   <journal-dir>::<address> either, in the journal at that absolute
    ///                            directory
    ///
    /// An entry ID is unique within its journal, so it is the whole address
    /// of an entry. `<file>#<entry-id>` also reads it, and is refused unless
    /// that artifact records the entry.
    ///
    /// Any other argument is a topic, which shows its newest live artifact
    /// and names it on stderr. An entry ID is `pos-`, `evd-`, `q-`, `cp-`,
    /// `cor-` or `ret-` followed by its ULID, and is never read as a topic.
    /// Each journal is read the same way: the hot journal first, then its
    /// cold archive, so an archived artifact reads as a live one does.
    /// Whole artifacts are regular files. Their names and the cold archive
    /// directory are opened without following symbolic links.
    /// `arc journal discussion <file.md>` reads an artifact's stances and
    /// open questions.
    ///
    /// An entry prints the sections its ID heads, verbatim, from the heading
    /// to the next entry heading; a question's answers follow it. stderr
    /// names the artifact, the cold archive when it lives there, each
    /// corrected field in force and any retraction, so stdout is the text a
    /// reader quotes. A retracted entry still prints. A bare ID this journal
    /// does not record is refused naming each other known journal that does;
    /// an ID recorded on a different artifact than the one named is refused
    /// naming its artifact. A `<project>::` qualifier is a read convenience:
    /// recorded references name the journal directory.
    /// Records no events; ledger reads do not require a parseable append policy.
    /// JSON artifact and entry recorded_by objects retain the raw model with
    /// model_recorded: false when missing, a placeholder or a session id;
    /// valid models omit the flag. JSON includes typed evidence links and
    /// cited_by backlinks with their withdrawals, independent of prose.
    Show {
        /// An artifact or entry address, or a topic
        filename: String,
        /// Resolve the newest artifact filed under this exact topic (hot before
        /// cold archive). Inside one
        /// timestamp second a transition's terminal successor is preferred,
        /// then recording order, never the filename suffix. JSON emits
        /// `arc-journal-latest/1`
        #[arg(long)]
        latest: bool,
        /// Restrict `--latest` resolution to one artifact kind, including kinds
        /// no longer written. Refused unless `--latest` is set
        #[arg(long, requires = "latest")]
        kind: Option<String>,
        /// Emit the versioned artifact metadata projection: the body, the
        /// planners credited with `planner_status` and its sources, and
        /// `planner_correction_event`, the amendment ID of the planner
        /// correction in force. Positions and evidence carry their ID, heading,
        /// body, recorded identity, corrected fields, and retraction status.
        /// Sourced evidence includes its source and any item key. Entries with
        /// unmatched blocks have null recorded identity and detached events
        /// have null heading and body. Indented code and unrecorded fenced
        /// entry examples are prose; recorded position, evidence, question, and
        /// answer markers terminate an open fence, and a heading repeating an
        /// entry ID already met is a quotation. Entry bodies keep their
        /// indentation, and a position's stance is the line the discussion
        /// tally reads. Corrections and retractions
        /// list typed amendment events in log order. A correction that fails validation reads
        /// `planner_status: malformed` and credits no planner.
        ///
        /// An entry address emits `arc-journal-entry/1` instead: `address` in
        /// its canonical `<entry-id>` spelling under the qualifier given,
        /// `journal` (hot directory), `file`, `storage` (`hot` or `cold`),
        /// `id`, `kind`, `text` (what stdout prints), `recorded_by`,
        /// `corrected` (field and value pairs in force), `retracted`,
        /// `retraction_note`, and `entry`: for a position or evidence, the
        /// object `arc-journal-artifact/3` lists for it; otherwise null.
        #[arg(long)]
        json: bool,
    },
    /// Open a new discussion from a topic slug, or read the derived summary of
    /// an existing discussion artifact.
    ///
    /// When the positional argument ends with `.md`, reads the derived summary
    /// (read-only): stance tally, participants, replies, convergence state,
    /// age, and resolution with a resolver-participation flag. Write-only
    /// flags are refused in summary mode.
    /// JSON lists typed evidence backlinks separately from the stance tally.
    /// Convergence derives `agreed` or `open` strictly from typed `--accepts`
    /// events matching the target position's exact current revision (never
    /// from prose), reports the accepted position and revision, accepting
    /// participant, observed round, each participant's last position, repeated
    /// same-party turns, and `next_participant` when strict two-party
    /// alternation uniquely determines one (or null with an uncertainty reason).
    /// The tally counts `Position: for | against | amend` lines inside
    /// `### Position` blocks, and flags blocks that state no stance. Indented
    /// code and unrecorded fenced entry examples are prose; recorded position,
    /// evidence, question, and answer markers terminate an open fence, and a
    /// heading repeating an entry ID already met is a quotation. Reports
    /// each open question with the positions argued under every option, so a
    /// branch nobody explored is visible before the question is answered.
    /// Resolve a discussion with `journal consume --outcome done --decision
    /// <file>`.
    ///
    /// When the positional argument does not end with `.md`, creates a new
    /// discussion under that kebab-case topic with the same options and
    /// default `discussion` scaffold as `arc journal note <topic> --kind
    /// discussion`. `--json` is refused in create mode.
    /// Summary reads record no events; ledger reads do not require a parseable
    /// append policy.
    /// Recorded models that are missing, placeholders or session ids print as
    /// model not recorded, qualified by the harness when it is established.
    /// JSON production identities retain raw models with model_recorded: false
    /// when missing, placeholders or session ids; valid models omit the flag.
    Discussion {
        #[command(flatten)]
        write: KindWrite,
        /// Emit structured JSON instead of text (summary mode only, when the argument ends with `.md`)
        #[arg(long)]
        json: bool,
    },
    /// Adopt an existing journal for this project, recording the move.
    /// Refuses when both journals hold content: two histories are separable
    /// only while they are apart
    Rebind {
        /// The journal directory to adopt, as `journal doctor` names it
        from: String,
    },
    /// Print the current UTC timestamp in the journal house format (read-only)
    /// Records no events; ledger reads do not require a parseable append policy.
    Stamp,
    /// Manage advisory session work lanes
    Lane {
        #[command(subcommand)]
        command: LaneCmd,
    },
    /// Open a workbench: a directory in the journal for working material that
    /// outlives a session
    ///
    /// `arc journal workbench <slug> --purpose TEXT` creates
    /// `workbench/<slug>-<YYYYMMDD>/` under the journal with an index file,
    /// `WORKBENCH.md`, records a `workbench-opened` event, and prints the
    /// directory's absolute path as its last line. Anything may be written
    /// inside it. Arc records opening, adopting, linking, closing and
    /// archiving, never the content, and reads the content only to count
    /// files and bytes and to see when anything in it last changed. It
    /// rewrites the index from those records at each one.
    ///
    /// Opening a slug already open with the same purpose records nothing and
    /// prints that workbench's path; another purpose refuses. A second
    /// workbench of one slug and day takes a numeric suffix. `catchup` and
    /// `journal open` list open workbenches with purpose, size and age, and
    /// mark one stale once neither a record nor a file in it has changed for
    /// 14 days. `journal archive <name>` moves a closed workbench to the cold
    /// archive and `journal unarchive <name>` brings it back. The subcommands
    /// below name a workbench by its name, or by its slug while one workbench
    /// of that slug is open. Journal exchange carries no workbench:
    /// `arc guide journal-workbenches`
    #[command(args_conflicts_with_subcommands = true, subcommand_negates_reqs = true)]
    Workbench(workbench::WorkbenchArgs),
    /// Mark one or more artifacts consumed so they leave the `open` queue.
    /// Consuming more than one artifact requires `--kind` so mixed-kind
    /// selections are refused before any event is written. `--dry-run`
    /// validates the selection and previews exact filenames, kinds, and
    /// outcome without writing.
    ///
    /// For a bound project journal use --disposition FILE --kind KIND
    /// --dry-run. Inspect the JSON, then repeat the selection with --apply
    /// TOKEN in place of --dry-run within 15 minutes. The token binds the
    /// caller, project, ordered selection, recorded events, bodies, claims,
    /// questions, local ledger observations and effects. Apply checks them
    /// again under the journal locks before publishing one batch. The ledger
    /// is observed separately. Neither a token nor evidence grants authority.
    ///
    /// FILE (or - for stdin) is a JSON array of 1 to 100 objects, up to 1 MiB.
    /// Each names file (unique live actionable filename), action, reason
    /// and evidence (one current typed evidence ID on that file). Use
    /// journal evidence --relation with a whole local --ref and --basis.
    /// Reason and acceptance are single lines of 1 to 2048 bytes each.
    ///
    /// done requires acceptance accounting in "acceptance" and a "decision"
    /// filename matching whole supports evidence for an active decision
    /// (a conclusion also works outside discussions). discarded needs whole
    /// supports evidence. superseded names "owner" matching duplicate-of
    /// (same kind) or the live residual of partial evidence. Partial coverage
    /// never establishes done. keep and defer leave work and claims open.
    /// For closure, list every open claim ID in "acknowledge_claims".
    /// Resolve conflicts or questions separately, then refresh evidence.
    /// An operator question needs its standing operator answer. A withdrawal
    /// disputes a recorded disposition in journal reconcile --history
    /// without reopening work. Applied items report exact consumption IDs.
    ///
    /// For example, a duplicate has {"file":"SOURCE","action":"superseded",
    /// "reason":"Same acceptance scope","owner":"OWNER","evidence":"evd-ID"}.
    /// Use exact filenames for SOURCE and OWNER and put the object in an array.
    /// The arc-journal-disposition/1 report gives issued_at and expires_at in
    /// Unix seconds, a token (issue time and SHA-256 digest), ledger_observed_at,
    /// and the checked items. Any journal event invalidates the preview.
    /// Use an active project binding without --global or ARC_JOURNAL_DIR.
    /// Finish interrupted journal writes separately before retrying.
    Consume {
        /// Artifact filenames inside the journal dir (names, not paths)
        #[arg(required_unless_present = "disposition", num_args = 1..)]
        filenames: Vec<String>,
        /// Require every selected artifact to be this kind (required when
        /// consuming more than one artifact)
        #[arg(long, value_parser = parse_journal_kind_filter)]
        kind: Option<String>,
        /// Select explicit local dispositions from a JSON file or - for stdin
        #[arg(long, value_name = "FILE", requires = "kind", conflicts_with_all = ["filenames", "outcome", "note", "decision", "drop_questions", "acknowledge_claim"])]
        disposition: Option<PathBuf>,
        /// Apply exactly the preview identified by this unexpired token
        #[arg(
            long,
            value_name = "TOKEN",
            requires = "disposition",
            conflicts_with = "dry_run"
        )]
        apply: Option<String>,
        /// How it was discharged
        #[arg(long, value_enum, default_value = "done")]
        outcome: ConsumeOutcome,
        /// Optional context appended to the journal line
        #[arg(long)]
        note: Option<String>,
        /// Decision artifact that records the verdict (valid with --outcome
        /// done); carries any structured decision basis onto the consumption
        /// event after checking consistency with the consumed discussion
        #[arg(long)]
        decision: Option<String>,
        /// Consume anyway, leaving an unanswered question undecided. Say in
        /// `--note` where the question went, or it goes nowhere
        #[arg(long)]
        drop_questions: bool,
        /// Acknowledge one open claim on the artifact by ID (repeatable).
        /// Consumption ends the work somebody else is doing, so it names
        /// every claim it ends rather than discovering them afterwards
        #[arg(long = "acknowledge-claim")]
        acknowledge_claim: Vec<String>,
        /// Validate the selection and preview what would be consumed without writing
        #[arg(long)]
        dry_run: bool,
    },
    /// Reverse a recorded consumption without rewriting the event log.
    ///
    /// Appends typed `reopened` events under the event lock bound (`reopens`)
    /// to each active unreversed consumption selected under the transition
    /// lock, so each named artifact returns to the state it held before the
    /// consumption without clearing a distinct, later consumption during
    /// replica exchange; history keeps both `consumed` and `reopened` events.
    /// Structural handoff consumptions (`journal transition`,
    /// `begin --from-journal`, and `journal promote --global`) are protected
    /// in every selector. With one project file, --consumption ID reverses
    /// only that active ID (from the apply result or journal reconcile
    /// --history). Other consumptions remain active, including on exchange.
    /// Otherwise explicit filenames bind a reversal to every active
    /// unreversed consumption on each named artifact; the `--session` /
    /// `--since` (and optional `--until`) batch form selects only currently
    /// consumed non-handoff artifacts whose standing (and every active)
    /// consumption belongs to that session and window, skipping artifacts
    /// carrying another active consumption outside the window. `--dry-run`
    /// names each matched artifact without writing anything. `--global`
    /// targets the operator journal.
    Reopen {
        /// Artifact filenames inside the journal dir (names, not paths).
        /// Required unless reopening by `--session` and `--since`.
        files: Vec<String>,
        /// Reverse only this exact active consumption on one local project file
        #[arg(long, value_name = "ID", conflicts_with_all = ["since", "until"])]
        consumption: Option<String>,
        /// Reopen every currently consumed artifact whose standing (and every
        /// active) consumption was recorded by this session inside the
        /// `--since`/`--until` window. Pass an explicit acting session before
        /// `reopen` (or via `ARC_SESSION`).
        #[arg(long, value_name = "ID")]
        session: Option<String>,
        /// Inclusive start of the consumption window: RFC 3339 or journal
        /// stamp (`YYYYMMDDTHHMMSSZ`), used with `--session`.
        #[arg(long, value_name = "TIME")]
        since: Option<String>,
        /// Inclusive end of the consumption window: RFC 3339 or journal
        /// stamp (`YYYYMMDDTHHMMSSZ`), used with `--session` and `--since`.
        #[arg(long, value_name = "TIME")]
        until: Option<String>,
        /// Why the consumption is reversed, recorded on each `reopened` event
        #[arg(long)]
        reason: String,
        /// List each artifact that would be reopened without writing anything
        #[arg(long)]
        dry_run: bool,
    },
    /// Park a live actionable artifact in the later tier without changing its
    /// filename, kind, entry IDs, claims, positions, evidence, or history.
    ///
    /// Appends a typed `parked` event under the transition lock. Consumed,
    /// archived, relocated, pending-transition, non-actionable, and
    /// already-parked artifacts are refused without writing. `--dry-run`
    /// validates and previews without writing. `--global` targets the operator
    /// journal.
    Park {
        /// Artifact filename inside the journal dir (a name, not a path)
        filename: String,
        /// Optional single-line reason recorded on the `parked` event
        #[arg(long, visible_alias = "note")]
        reason: Option<String>,
        /// Validate and preview without writing anything
        #[arg(long)]
        dry_run: bool,
    },
    /// Restore a parked artifact to its home queue tier without changing its
    /// filename, kind, entry IDs, claims, positions, evidence, or history.
    ///
    /// Appends typed `unparked` event(s) bound to each active park state under
    /// the transition lock (including historical `later`-kind filings).
    /// Consumed artifacts are refused so closed work is never revived; use
    /// `journal reopen` to reverse a consumption. Passing `--park-id` rejects
    /// stale or concurrent transitions whose active park state no longer
    /// matches. `--dry-run` validates and previews without writing. `--global`
    /// targets the operator journal.
    Unpark {
        /// Artifact filename inside the journal dir (a name, not a path)
        filename: String,
        /// Optional single-line reason recorded on each `unparked` event
        #[arg(long, visible_alias = "note")]
        reason: Option<String>,
        /// Require and reverse only this exact active park ID (or `kind:later`),
        /// refusing if the standing park state changed concurrently
        #[arg(long = "park-id", value_name = "ID")]
        park_id: Option<String>,
        /// Validate and preview without writing anything
        #[arg(long)]
        dry_run: bool,
    },
    /// Change a live artifact's workflow kind without rewriting history: a
    /// typed successor is written, linked back with `supersedes`, and the
    /// source is retired as superseded. The safe manual sequence, performed
    /// as one guarded operation rather than hand-composed by every caller.
    /// Promotion to a code change stays with `begin --from-journal`, which
    /// is implementation authorization and never a kind conversion.
    /// The complete body is staged durably before the relation is recorded and
    /// published exclusively. Reusing a matching preparation syncs its file
    /// and directory before recording the relation. Retry uses those staged bytes.
    /// Plan targets require valid inherited planner metadata or --no-planner.
    /// A legacy successor requires verification against the original body and title;
    /// a mismatch preserves the artifact and refuses retirement. A successor
    /// whose publication evidence is incomplete is a pending transition and
    /// is refused as a source; retry the transition that created it.
    Transition {
        /// Artifact filename inside the journal dir (a name, not a path)
        filename: String,
        /// The successor's kind
        #[arg(long, value_enum)]
        to: JournalKind,
        /// Body source for the successor: a file path, or '-' for stdin.
        /// Omitted, the successor carries the source body verbatim under a
        /// heading naming what changed
        #[arg(long)]
        body_file: Option<String>,
        /// Title for the `# <title>` heading; a body opening on prose is
        /// otherwise headed from the topic slug
        #[arg(long)]
        title: Option<String>,
        /// Why the kind is changing, recorded in the transition event
        #[arg(long)]
        reason: Option<String>,
        /// Print the successor and the lifecycle effects without writing
        /// anything
        #[arg(long)]
        dry_run: bool,
        /// Acknowledge one open claim on the source artifact by ID
        /// (repeatable). A kind change retires the source, ending work in
        /// progress on it
        #[arg(long = "acknowledge-claim")]
        acknowledge_claim: Vec<String>,
        /// Assert an additional material planner on a plan successor
        /// (repeatable): a one-line JSON object in the shape `arc journal
        /// plan --help` states for --planned-by. A planner the successor would
        /// record, asserted or inherited, that carries a placeholder or a
        /// session id model refuses, under --dry-run too; correct an inherited
        /// one with `arc journal correct <file> --target artifact --field
        /// planners`, or pass --no-planner
        #[arg(long = "planned-by", conflicts_with = "no_planner")]
        planned_by: Vec<String>,
        /// Preserve unknown authorship on a plan successor.
        #[arg(long)]
        no_planner: bool,
    },
    /// Promote a live project memory into the operator journal. Requires
    /// --global. Both journals record the relation; the project memory is
    /// consumed as superseded and its historical body is retained. Both
    /// journals must have settled exchanges. An interrupted promotion is
    /// completed before subsequent writes or by retrying the same command.
    /// Complete staged bodies publish exclusively; success requires body and
    /// event replay verification. Changed bodies or a different global journal
    /// refuse recovery. Open claims require release-claim.
    /// Cleanup keeps global recovery discoverable until the source intent is
    /// durably removed. A committed relation with a remaining source intent
    /// is verified in hot or archived storage and needs only metadata cleanup.
    Promote {
        /// Project memory filename (a name, not a path).
        filename: String,
    },
    /// Move artifacts to the cold sibling archive without deleting history.
    /// A pinned artifact refuses until `journal unpin`. A closed workbench's
    /// name moves its whole directory there by one rename; an open one
    /// refuses until `journal workbench close`, and `--consumed` moves
    /// artifacts only
    Archive {
        /// Artifact filename inside the hot dir (a name, not a path), or a
        /// closed workbench's name
        #[arg(required_unless_present = "consumed", conflicts_with = "consumed")]
        filename: Option<String>,
        /// Archive every consumed actionable artifact, including lower-priority
        /// tiers. Pinned ones stay, each named on stderr
        #[arg(long)]
        consumed: bool,
        /// With --consumed, include only artifacts older than this many days
        #[arg(long, requires = "consumed")]
        older_than_days: Option<u64>,
        /// Optional context appended to each journal line
        #[arg(long)]
        note: Option<String>,
        /// Acknowledge one open claim being ended by the shelf operation.
        #[arg(long = "acknowledge-claim")]
        acknowledge_claim: Vec<String>,
        /// Explicitly shelve an unresolved discussion without consuming it.
        #[arg(long, conflicts_with_all = ["consumed", "older_than_days"])]
        unresolved: bool,
    },
    /// Restore one archived artifact, or one archived workbench, to hot storage.
    Unarchive {
        /// Archived artifact filename inside the journal dir (a name, not a
        /// path), or an archived workbench's name
        filename: String,
    },
    /// Move artifacts out of this journal into a directory arc does not read,
    /// leaving a tombstone.
    ///
    /// Each body is copied into the destination under its own filename,
    /// verified against its digest, and then removed from the hot directory,
    /// the cold archive, and any prepared transition copy, so `show`,
    /// `inventory --archived`, catchup, and every workspace view stop reaching
    /// it. A
    /// `relocated` event records the file, the destination path, the reason,
    /// and the body digest. The event log keeps what earlier events recorded
    /// about the artifact, such as its topic and title.
    ///
    /// Readers treat the tombstone as the artifact's fate. `show` and writes
    /// name the destination, `filed` reports the fate `relocated`, and
    /// supersedes and successor links to the artifact are marked relocated.
    /// Its open claims end, its storage moves and transitions read as
    /// settled, and `journal doctor` reports a tombstone whose body is still
    /// present. Exports refuse to carry a relocated artifact, and imports
    /// hold back a bundled copy of one, with what references it, so a peer
    /// replica cannot restore it. A peer's own copy is relocated there.
    ///
    /// The destination must lie outside arc's home and every known journal;
    /// it is created with mode 0700 when missing, and copies are written with
    /// mode 0600. Every named file is checked before anything moves. Refuses
    /// a destination that already holds the filename with a different body,
    /// and an artifact with an open claim, an unfinished transition or
    /// storage move, or unanswered questions, unless `--acknowledge-claim`,
    /// `--acknowledge-transition`, or `--drop-questions` accepts it, and a
    /// pinned artifact until `journal unpin`. Rerunning an interrupted
    /// relocation finishes it.
    Relocate {
        /// Artifact filenames inside the journal dir (names, not paths)
        #[arg(required = true)]
        files: Vec<String>,
        /// Destination directory outside arc
        #[arg(long, value_name = "DIR")]
        to: String,
        /// Why the artifacts leave the journal, recorded on each tombstone
        #[arg(long)]
        reason: String,
        /// End this open claim with the relocation; repeat for each
        #[arg(long = "acknowledge-claim", value_name = "ID")]
        acknowledge_claim: Vec<String>,
        /// Relocate an artifact whose transition or storage move is
        /// unfinished, leaving it unfinished
        #[arg(long)]
        acknowledge_transition: bool,
        /// Relocate an artifact with unanswered questions, leaving them
        /// undecided
        #[arg(long)]
        drop_questions: bool,
        /// Check every artifact and print what would move; write nothing
        #[arg(long)]
        dry_run: bool,
    },
    /// Replace passages in one artifact's body in place, hot or archived.
    ///
    /// `--replace OLD --with NEW` pairs apply in order, each to every
    /// occurrence, and each must match; `--body-file` supplies the whole new
    /// body instead. The rewrite keeps every appended entry's heading line, in
    /// order, and a `supersedes:` first line unchanged. A `redacted` event
    /// records the reason, the body digests before and after, and the before
    /// and after digests of each changed section (the base text, or an
    /// appended entry by its identity). It never records the removed text,
    /// and refusals do not repeat it.
    ///
    /// `journal export` carries the redacted body with its event, and
    /// `journal import` takes a recorded redaction's result as the section's
    /// current revision on both sides of a merge, so a bundle written before
    /// the redaction never restores what it removed. Refuses a relocated
    /// artifact, an unfinished storage move, and an unfinished transition
    /// whose prepared copy would keep the old text. Rerunning an interrupted
    /// redaction finishes it.
    Redact {
        /// Artifact filename inside the journal dir (a name, not a path)
        filename: String,
        /// Text to replace; pair each with --with
        #[arg(
            long = "replace",
            value_name = "OLD",
            requires = "with",
            conflicts_with = "body_file",
            allow_hyphen_values = true
        )]
        replace: Vec<String>,
        /// Replacement for the --replace at the same position
        #[arg(
            long = "with",
            value_name = "NEW",
            requires = "replace",
            allow_hyphen_values = true
        )]
        with: Vec<String>,
        /// The whole new body: a file path, or '-' for stdin
        #[arg(long, required_unless_present = "replace")]
        body_file: Option<String>,
        /// Why the text is removed, recorded on the redaction
        #[arg(long)]
        reason: String,
        /// Check the rewrite and print what would change; write nothing
        #[arg(long)]
        dry_run: bool,
    },
    /// Export selected journal artifacts as a versioned bundle for another
    /// replica. --global exports the operator journal without Git pairing.
    /// The bundle carries each artifact body, every log record written
    /// about it as written, including records this build cannot read and
    /// records state replay sets aside, its body digest, the exporting
    /// replica, and every artifact the selection references by filename.
    /// A relocated artifact cannot travel, so naming or referencing one
    /// refuses the export. Keyed evidence must match its receipt or a recorded
    /// redaction. Typed links carry local targets and residual artifacts even
    /// after withdrawal. A cited ledger event travels only as an identifier.
    /// Exports arc-journal-bundle/2.
    /// Checksums retain event field order and opaque payload tokens, excluding
    /// formatting whitespace.
    /// Records no events; ledger reads do not require a parseable append policy.
    Export {
        /// Artifact filenames inside the journal dir (names, not paths); the
        /// dependency closure of what they reference travels with them
        #[arg(required = true)]
        files: Vec<String>,
        /// Output file ('-' for stdout)
        #[arg(long)]
        output: String,
    },
    /// Import arc-journal-bundle/2 or /1 from another paired replica.
    /// --global accepts only operator journal bundles, without Git pairing.
    /// Prefix revisions retain the longer body. Concurrent appended sections
    /// merge by event identity, ordered by timestamp then ID. Answers to a
    /// reopened question retain distinct append identities.
    /// Edits to the base or a shared block refuse the entire bundle, naming
    /// both digests and the first differing block, unless a recorded
    /// redaction relates the two revisions: the redacted one is kept on
    /// either side. Storage tiers must agree. A bundled copy of an artifact
    /// this journal relocated is held back with what references it.
    /// Checksums retain event field order and opaque payload tokens, excluding
    /// formatting whitespace.
    /// Import refuses the entire bundle if two records decode to the same
    /// understood event. Ignored fields do not distinguish events, and a
    /// missing optional field is equivalent to an explicit null.
    /// Artifacts carrying unsupported events are held back as a unit, reported
    /// with the event kind and schema; their dependent artifacts are held back
    /// too. Admitted artifacts retain their provenance. Receipts cover only
    /// admitted artifacts, so held-back artifacts are retried on every import.
    /// Deduplication includes understood physical log records rejected by
    /// state replay.
    /// Events replay at their receiving append positions.
    /// Keyed evidence must match its block and payload or a recorded redaction.
    /// Competing owners of a keyed evidence receipt refuse the bundle.
    /// A completely admitted bundle changes nothing on a repeated import.
    /// Interrupted writes retain a prepared transaction; an import completes
    /// it before comparing revisions. Every journal write, including provenance
    /// repair and spool promotion, refuses a pending import and names its
    /// bundle digest and the remedy: `arc journal import <bundle>`, or
    /// `arc journal --global import <bundle>` when the global journal holds it.
    /// Reads stay allowed.
    /// Recovery refuses to overwrite unexpected body or event-log changes.
    /// --dry-run requires a completed exchange.
    Import {
        /// Input file ('-' for stdin)
        input: String,
        /// Validate and report without writing artifacts, events, or a receipt
        #[arg(long)]
        dry_run: bool,
    },
}

impl JournalCmd {
    /// Whether the command records an event or otherwise changes the journal.
    /// A write stands on the checkout that owns the Git state it records; a
    /// read only needs the journal.
    fn writes(&self) -> bool {
        match self {
            JournalCmd::Dir { .. }
            | JournalCmd::Doctor { .. }
            | JournalCmd::Source { .. }
            | JournalCmd::Reconcile(_)
            | JournalCmd::Scaffolds { .. }
            | JournalCmd::Questions { .. }
            | JournalCmd::Events { .. }
            | JournalCmd::Pins { .. }
            | JournalCmd::Render { .. }
            | JournalCmd::Open { .. }
            | JournalCmd::List { .. }
            | JournalCmd::Show { .. }
            | JournalCmd::Export { .. }
            | JournalCmd::Stamp => false,
            JournalCmd::Discussion { write, .. } => !write.topic.ends_with(".md"),
            JournalCmd::Spool { promote } => *promote,
            JournalCmd::Lane { command } => matches!(
                command,
                LaneCmd::Open { .. } | LaneCmd::Renew { .. } | LaneCmd::Close { .. }
            ),
            JournalCmd::Workbench(args) => args.writes(),
            JournalCmd::Consume { dry_run, .. }
            | JournalCmd::Transition { dry_run, .. }
            | JournalCmd::Reopen { dry_run, .. }
            | JournalCmd::Park { dry_run, .. }
            | JournalCmd::Unpark { dry_run, .. }
            | JournalCmd::Relocate { dry_run, .. }
            | JournalCmd::Redact { dry_run, .. } => !dry_run,
            _ => true,
        }
    }
}

/// The checkout a read-only journal command standing in a journal directory
/// runs from, and the refusal the others standing there get. `None` leaves
/// the caller's directory alone.
pub(super) fn read_scope(ctx: &Ctx, cmd: &JournalCmd) -> Result<Option<PathBuf>> {
    if is_global_dir(&ctx.cwd)? {
        return Ok(None);
    }
    if std::env::var_os("ARC_JOURNAL_DIR").is_some() {
        return Ok(None);
    }
    let Some(anchor) = recorded_anchor(&ctx.cwd)? else {
        return Ok(None);
    };
    let anchor = PathBuf::from(anchor);
    if cmd.writes() {
        bail!(
            "journal writes run from the project checkout, not from its journal directory: cd {} and run this there",
            anchor.display()
        );
    }
    if !anchor.is_dir() {
        if let Some(retirement) = registration_retirement(&ctx.cwd)? {
            bail!(
                "this journal's registration was retired at {}; read it with ARC_JOURNAL_DIR={}",
                retirement.retired_at,
                ctx.cwd.display()
            );
        }
        bail!(
            "this journal records the project at {}, which is not there; run from where the project lives now, or set ARC_JOURNAL_DIR",
            anchor.display()
        );
    }
    Ok(Some(anchor))
}

pub fn run(ctx: &Ctx, cmd: JournalCmd, global: bool) -> Result<i32> {
    if global && matches!(&cmd, JournalCmd::LinkHandoff { .. }) {
        bail!("journal link-handoff requires a project journal");
    }
    if let JournalCmd::Bind { dir } = &cmd {
        if global {
            bail!("journal bind creates a project journal; --global is not supported");
        }
        return bind(ctx, dir.as_deref());
    }
    if global
        && matches!(
            &cmd,
            JournalCmd::Handoff {
                checkpoint: Some(_),
                ..
            }
        )
    {
        bail!("--checkpoint names a checkpoint in a repository; a --global handoff has none");
    }
    if let JournalCmd::Promote { filename } = &cmd {
        if !global {
            bail!("journal promote requires --global");
        }
        return promote_memory(ctx, filename);
    }
    let global_ctx;
    let ctx = if global {
        global_ctx = ctx.with_cwd(config::global_journal_dir()?);
        &global_ctx
    } else {
        ctx
    };
    // A journal directory records the project it belongs to. Read-only
    // commands answer for that project exactly as they would from its
    // checkout; a write needs the checkout itself, where the Git state a
    // write records lives.
    let relocated;
    let ctx = match read_scope(ctx, &cmd)? {
        Some(anchor) => {
            relocated = ctx.with_cwd(anchor);
            &relocated
        }
        None => ctx,
    };
    if cmd.writes()
        && !matches!(
            cmd,
            JournalCmd::Import { .. }
                | JournalCmd::Reattribute { dry_run: true, .. }
                | JournalCmd::Consume {
                    disposition: Some(_),
                    ..
                }
                | JournalCmd::Reopen {
                    consumption: Some(_),
                    ..
                }
        )
    {
        if let Ok(dir) = resolve_dir(&ctx.cwd) {
            if let Err(error) = recover_journal_writes(&dir) {
                if !out_of_reach(&error) {
                    return Err(error);
                }
            }
        }
    }
    match cmd {
        JournalCmd::Bind { .. } => unreachable!("binding is dispatched before scope selection"),
        JournalCmd::Dir { archive, explain } => {
            let resolution = resolve(&ctx.cwd)?;
            let directory = if archive {
                archive_dir(&resolution.directory)
            } else {
                resolution.directory
            };
            if explain {
                println!("source: {}", resolution.source.as_str());
                println!(
                    "anchor: {}",
                    resolution
                        .anchor
                        .as_deref()
                        .map(|path| path.display().to_string())
                        .unwrap_or_else(|| "none".into())
                );
                println!("directory: {}", directory.display());
            } else {
                println!("{}", directory.display());
            }
            Ok(0)
        }
        JournalCmd::Promote { .. } => {
            unreachable!("promotion is dispatched before scope selection")
        }
        JournalCmd::Doctor { json } => doctor(ctx, json),
        JournalCmd::Spool { promote } => spool(ctx, promote),
        JournalCmd::Note { write, kind } => write_kind(ctx, kind, write),
        JournalCmd::FeatureRequest { write } => write_kind(ctx, JournalKind::FeatureRequest, write),
        JournalCmd::Todo { write } => write_kind(ctx, JournalKind::Todo, write),
        JournalCmd::Handoff {
            write,
            derive,
            checkpoint,
            release_claims,
            related_project,
            include_delegates,
        } => handoff(
            ctx,
            write,
            derive,
            checkpoint.as_deref(),
            release_claims,
            !global,
            &related_project,
            include_delegates,
        ),
        JournalCmd::LinkHandoff { file, change, head } => {
            handoffs::declare(ctx, &file, &change, &head)
        }
        JournalCmd::Plan { write } => write_kind(ctx, JournalKind::Plan, write),
        JournalCmd::Conclusion { write } => write_kind(ctx, JournalKind::Conclusion, write),
        JournalCmd::Decision {
            write,
            resolves,
            basis,
            accepted,
            rounds,
            operative_scope,
        } => decision(
            ctx,
            write,
            resolves.as_deref(),
            basis,
            accepted.as_deref(),
            rounds,
            operative_scope.as_deref(),
        ),
        JournalCmd::Memory { write } => write_kind(ctx, JournalKind::Memory, write),
        JournalCmd::Feedback { write } => write_kind(ctx, JournalKind::Feedback, write),
        JournalCmd::Log {
            topic,
            message,
            source,
            outcome,
            spool,
        } => log_line(ctx, &topic, &message, &source, outcome.as_deref(), spool),
        JournalCmd::SourceAttach {
            filename,
            source,
            item_key,
        } => source_attach(ctx, &filename, &source, item_key.as_deref()),
        JournalCmd::Source {
            harness,
            session,
            intake,
            item,
            item_key,
            json,
        } => {
            // The acting identity's global `--harness` and `--session` share
            // these ids, so their values reach an intake query too; clap has
            // already refused a typed mix of the two forms.
            let origin = match (intake, item, harness, session) {
                (Some(intake), Some(item), _, _) => {
                    SourceOrigin::Intake(IntakeSource::new(&intake, &item)?)
                }
                (None, None, Some(harness), Some(session)) => {
                    SourceOrigin::Session { harness, session }
                }
                _ => bail!(
                    "name a recording with --harness and --session, or an intake item with --intake and --item"
                ),
            };
            source_report(ctx, &origin, item_key.as_deref(), json)
        }
        JournalCmd::Reconcile(options) => reconcile::run(ctx, global, options),
        JournalCmd::Position {
            filename,
            reference,
            body_file,
            stance,
            accepts,
            question,
            option,
            archived,
            attach,
        } => position(
            ctx,
            &filename,
            reference.as_deref(),
            body_file.as_deref(),
            stance,
            accepts.as_deref(),
            question.as_deref(),
            option.as_deref(),
            archived,
            &attach,
        ),
        JournalCmd::Evidence {
            link,
            deployment,
            source,
            filename,
            body_file,
            title,
            attach,
        } => evidence(
            ctx,
            (
                link.link()?,
                deployment
                    .as_deref()
                    .map(deployment::Submission::parse)
                    .transpose()?,
            ),
            &source,
            &filename,
            body_file.as_deref(),
            title.as_deref(),
            &attach,
        ),
        JournalCmd::Verified { filename, note } => verified(ctx, &filename, note.as_deref()),
        JournalCmd::Pin {
            filename,
            reason,
            guide,
        } => pins::pin(ctx, &filename, reason.as_deref(), guide.as_deref()),
        JournalCmd::Unpin { filename } => pins::unpin(ctx, &filename),
        JournalCmd::Pins { json } => pins::list(ctx, json),
        JournalCmd::Render {
            addresses,
            out,
            strip_private,
            keep_private,
            fragment,
            json,
        } => page::render(
            ctx,
            &addresses,
            match (strip_private, keep_private) {
                (true, _) => page::PrivateText::Strip,
                (_, true) => page::PrivateText::Keep,
                _ => page::PrivateText::Refuse,
            },
            page::RenderOutput {
                out: out.as_deref(),
                fragment,
                json,
            },
        ),
        JournalCmd::Published { filename, url } => page::record_published(ctx, &filename, &url),
        JournalCmd::Question {
            filename,
            placement,
            options,
            body_file,
            settle_by,
            delegate,
        } => question(
            ctx,
            &filename,
            &placement,
            &options,
            &body_file,
            settle_by.as_deref(),
            delegate.as_deref(),
        ),
        JournalCmd::Answer {
            filename,
            question,
            option,
            other,
            body_file,
            handle,
            batch,
        } => answer_dispatch(
            ctx,
            filename.as_deref(),
            question.as_deref(),
            option.as_deref(),
            other.as_deref(),
            body_file.as_deref(),
            handle.as_deref(),
            batch.as_deref(),
        ),
        JournalCmd::Suggest {
            filename,
            question,
            option,
            body_file,
        } => suggest(ctx, &filename, &question, &option, &body_file),
        JournalCmd::Delivered {
            filename,
            question,
            to,
            handle,
        } => delivered(ctx, &filename, &question, &to, handle.as_deref()),
        JournalCmd::Correct {
            filename,
            target,
            field,
            value,
            note,
        } => correct(ctx, &filename, &target, &field, &value, note.as_deref()),
        JournalCmd::Retract {
            filename,
            target,
            body_file,
        } => retract(ctx, &filename, &target, &body_file),
        JournalCmd::Reattribute {
            filename,
            event,
            set_actor,
            set_harness,
            set_session,
            set_model,
            dry_run,
        } => reattribute::reattribute(
            ctx,
            &filename,
            &event,
            reattribute::Reattribution {
                actor: set_actor.as_deref(),
                harness: set_harness.as_deref(),
                session: set_session.as_deref(),
                model: set_model.as_deref(),
            },
            dry_run,
        ),
        JournalCmd::Scaffolds { show, json } => scaffolds(ctx, show.as_deref(), json),
        JournalCmd::Checkpoint {
            filename,
            body_file,
            next,
            gate,
            blocker,
            supersedes,
            attach,
        } => checkpoint(
            ctx,
            &filename,
            &body_file,
            next.as_deref(),
            gate.as_deref(),
            blocker.as_deref(),
            &supersedes,
            &attach,
        ),
        JournalCmd::Questions {
            handle,
            include_closed,
            json,
            html,
            out,
            fragment,
            strip_private,
            keep_private,
        } => {
            let html_output = html.then_some(page::QuestionsHtmlOutput {
                out: out.as_deref(),
                fragment,
                private: match (strip_private, keep_private) {
                    (true, _) => page::PrivateText::Strip,
                    (_, true) => page::PrivateText::Keep,
                    _ => page::PrivateText::Refuse,
                },
            });
            questions(ctx, handle.as_deref(), include_closed, json, html_output)
        }
        JournalCmd::Events { limit } => events(ctx, limit),
        JournalCmd::Open { kind, json } => open(ctx, kind, json),
        JournalCmd::List {
            kind,
            active,
            filed: show_filed,
            session,
            stale,
            inventory: show_inventory,
            file,
            archived,
            json,
        } => {
            if !show_filed && session.is_some() {
                eprintln!("error: --session requires --filed");
                return Ok(2);
            }
            if show_filed {
                filed(ctx, session.as_deref(), stale.unwrap_or(14), json)
            } else if show_inventory {
                inventory(ctx, file.as_deref(), archived, kind.as_deref(), json)
            } else {
                list(ctx, kind, active, archived, json)
            }
        }
        JournalCmd::Show {
            filename,
            latest: is_latest,
            kind,
            json,
        } => {
            if is_latest {
                latest(ctx, &filename, kind.as_deref(), json)
            } else {
                show(ctx, &filename, json)
            }
        }
        JournalCmd::Discussion { write, json } => {
            if write.topic.ends_with(".md") {
                let flags = discussion_write_flags(&write);
                if !flags.is_empty() {
                    eprintln!(
                        "error: journal discussion {} reads a summary and does not accept write flag(s): {}",
                        write.topic,
                        flags.join(", ")
                    );
                    return Ok(2);
                }
                discussion_summary(ctx, &write.topic, json)
            } else {
                if json {
                    eprintln!(
                        "error: journal discussion {} opens a new discussion and does not accept --json (pass a <file.md> artifact name for JSON output)",
                        write.topic
                    );
                    return Ok(2);
                }
                write_kind(ctx, JournalKind::Discussion, write)
            }
        }
        JournalCmd::Rebind { from } => rebind(ctx, &from),
        JournalCmd::Stamp => stamp(),
        JournalCmd::Lane { command } => lane(ctx, command),
        JournalCmd::Workbench(args) => workbench::run(ctx, args),
        JournalCmd::Consume {
            disposition: Some(path),
            kind,
            apply,
            dry_run,
            ..
        } => disposition::consume(
            ctx,
            &path,
            kind.as_deref().context("missing --kind")?,
            dry_run,
            apply.as_deref(),
        ),
        JournalCmd::Consume {
            disposition: None,
            apply: _,
            filenames,
            kind,
            outcome,
            note,
            decision,
            drop_questions,
            acknowledge_claim,
            dry_run,
        } => consume_many(
            ctx,
            &filenames,
            kind.as_deref(),
            outcome,
            note.as_deref(),
            decision.as_deref(),
            drop_questions,
            &acknowledge_claim,
            dry_run,
        ),
        JournalCmd::Reopen {
            consumption: Some(id),
            files,
            session,
            reason,
            dry_run,
            ..
        } => {
            if session.is_some() || files.len() != 1 {
                bail!("--consumption requires one filename and no session filter");
            }
            disposition::reverse(ctx, &files[0], &id, &reason, dry_run)
        }
        JournalCmd::Reopen {
            consumption: None,
            files,
            session,
            since,
            until,
            reason,
            dry_run,
        } => reopen(
            ctx,
            &files,
            session.as_deref(),
            since.as_deref(),
            until.as_deref(),
            &reason,
            dry_run,
        ),
        JournalCmd::Park {
            filename,
            reason,
            dry_run,
        } => park(ctx, &filename, reason.as_deref(), dry_run),
        JournalCmd::Unpark {
            filename,
            reason,
            park_id,
            dry_run,
        } => unpark(
            ctx,
            &filename,
            reason.as_deref(),
            park_id.as_deref(),
            dry_run,
        ),
        JournalCmd::Transition {
            filename,
            to,
            body_file,
            title,
            reason,
            dry_run,
            acknowledge_claim,
            planned_by,
            no_planner,
        } => transition(
            ctx,
            &filename,
            to,
            body_file.as_deref(),
            title.as_deref(),
            reason.as_deref(),
            dry_run,
            &acknowledge_claim,
            &planned_by,
            no_planner,
        ),
        JournalCmd::Archive {
            filename: Some(name),
            note,
            unresolved,
            acknowledge_claim,
            ..
        } if workbench::names_workbench(&name) => {
            if unresolved || !acknowledge_claim.is_empty() {
                bail!(
                    "--unresolved and --acknowledge-claim apply to artifacts, not to a workbench"
                );
            }
            workbench::archive(ctx, &name, note.as_deref())
        }
        JournalCmd::Archive {
            filename,
            consumed,
            older_than_days,
            note,
            unresolved,
            acknowledge_claim,
        } => archive(
            ctx,
            filename.as_deref(),
            consumed,
            older_than_days,
            note.as_deref(),
            unresolved,
            &acknowledge_claim,
        ),
        JournalCmd::Unarchive { filename } if workbench::names_workbench(&filename) => {
            workbench::unarchive(ctx, &filename)
        }
        JournalCmd::Unarchive { filename } => unarchive(ctx, &filename),
        JournalCmd::Relocate {
            files,
            to,
            reason,
            acknowledge_claim,
            acknowledge_transition,
            drop_questions,
            dry_run,
        } => relocate(
            ctx,
            &files,
            &to,
            &reason,
            RelocationAcknowledgements {
                claims: &acknowledge_claim,
                transition: acknowledge_transition,
                questions: drop_questions,
            },
            dry_run,
        ),
        JournalCmd::Redact {
            filename,
            replace,
            with,
            body_file,
            reason,
            dry_run,
        } => {
            if replace.len() != with.len() {
                bail!("each --replace needs one --with");
            }
            let rewrite = match body_file {
                Some(body_file) => Rewrite::Body(read_body_verbatim(&body_file)?),
                None => Rewrite::Replace(replace.into_iter().zip(with).collect()),
            };
            redact(ctx, &filename, rewrite, &reason, dry_run)
        }
        JournalCmd::Export { files, output } => export_artifacts(ctx, &files, &output).map(|()| 0),
        JournalCmd::Import { input, dry_run } => import_artifacts(ctx, &input, dry_run),
    }
}
