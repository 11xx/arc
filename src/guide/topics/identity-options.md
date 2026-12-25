GLOBAL OPTIONS
  --actor
    Acting identity, from ARC_ACTOR when the flag is absent. Falls back to
    <harness>:<session> when both are known, else git user.name; arc
    records either as an identity nobody declared. A write refuses when
    none of these names one, and refuses a declared placeholder (unknown,
    none, n/a, ...) or a harness:model form carrying one; a
    harness:session form is an actor. A read proceeds without one

  --harness
    Harness label, e.g. claude, codex, opencode. A write refuses a
    placeholder such as unknown; omit a harness nobody established

  --session
    Native session ID of the acting harness thread. A write refuses a
    placeholder such as unknown; omit a session nobody established

  --session-link
    Private link for the acting session; recorded only in arc events

  --model
    Declare a model slug with optional #effort. Without this flag or
    ARC_MODEL, each invocation resolves the acting session store once when
    it writes. A corroborated Claude recording without a model selection
    is re-read every 50 ms for up to 1 second; other store answers return
    immediately. Declarations retain any observed disagreement and its
    coordinate. Model and supplied effort segments must be nonempty.
    A write refuses a placeholder model or effort (unknown,
    none, n/a, ...) and a session id as the model, whether flagged or in
    ARC_MODEL: drop the declaration and arc records the observed model

  --on-behalf-of
    Subject represented by the recorder. A write refuses a placeholder
    or a harness:model form carrying one. A plain harness:id identifies
    a session when both parts use only ASCII letters, digits, hyphens
    and underscores. Use harness:id:model[#effort] to declare its model.
    With a plain harness and a portable model outside the plain id syntax,
    harness:model[#effort] declares a model without a session, e.g.
    agent:worker.7 or agent:worker#high. An empty declared model or
    effort refuses even with --model.

    --model outranks either subject declaration. Each declaration records
    model_source as flag. ARC_MODEL describes the recorder. Only the
    subject's own session can supply an observation or disagreement for
    its model. The event keeps the recorder's session evidence. For a
    sessionless model declaration, the ledger keeps an established
    recorder model separately. Cost rows and the patchset's recorder
    use that evidence. In `arc stats --by-model`, a contributing recorder
    can use that separate model. The worker's declaration alone cannot
    identify the recorder's model. Review independence uses the
    represented model and any conflicting observation.

  --role
    Execution boundary: implementer | reviewer | lead

  --change
    Change to act on, wherever the positional is optional

  --sandbox
    Absolute prefix that stands in for the home directory: every root arc
    writes by default (ledger under a data root, journal, registry,
    configuration, worktrees, temp) lives beneath it

  --get <PATH>
    Select one value from JSON output by dotted object key or array index
    (for example `next_action` or `blockers.0`). Mutually exclusive with
    `--fields`. Strings print unquoted; objects and arrays print compact JSON.
    Finite NDJSON streams (`arc events` without `--follow` or `--id`, and
    `arc journal events`) are selected line by line, and an empty NDJSON
    stream exits 0 with no output. Streaming commands (`watch`,
    `workspace watch`, `events --follow`), bare command groups, and non-JSON
    writes without `--json` refuse with exit 2 before running; non-JSON
    stdout on a selected read refuses with exit 2.

  --fields <LIST>
    Select comma-separated top-level keys from a JSON object, or from each
    object in a JSON array or finite NDJSON stream. Mutually exclusive with
    `--get`, with the same streaming, write, empty-NDJSON, and non-JSON rules.

TRACING
  ARC_TRACE=1 writes one `arc-perf/1` JSON line to stderr as arc exits,
  whatever the outcome: a status the command chose, an error, refused
  arguments, an interrupt or a panic. Stdout, the exit status and the
  ledger are unchanged, and nothing is written anywhere else. Any other
  value, or none, traces nothing.

  The record names the subcommand path (`command`, null when arguments were
  refused before one was selected), the build, `outcome` (exited, error,
  usage, interrupted, panicked), `exit_code` and `elapsed_ms`. It carries no
  path, session id or argument value.

  Counters are logical, one per call arc makes, not syscalls:
    ledger.<namespace>   for change, repository and import files: directory
                         enumerations and entries listed, opens attempted and
                         opened, bytes, files decoded, events typed, and
                         shared_hits served by an earlier read in the process
    counts               repository_materializations, changes_reduced,
                         scope_derivations, receipt_validations,
                         replica_materializations, status_reports,
                         journal_projections; session_candidates and
                         session_rows, the recordings session discovery's
                         backends scanned and the project's rows they kept
    cache.<value>        hits and misses of a value read once and reused:
                         for the process, or while it holds a lock
    children             runs by kind: the program name, and Git's subcommand;
                         `ms` is time spent waiting on a child arc ran to
                         completion, and a child it only started has a run
                         and no time
  `phases` holds the calls and exclusive milliseconds of enumerate, read,
  decode, reduce, scope, round_trip, journal, sessions, listing and
  children. `sessions` is session discovery as a whole and `listing` one
  call per backend listing its store, each on a thread of its own. A phase
  entered inside another on its thread is subtracted from the outer one;
  phases on concurrent threads are summed, so they can total more than
  elapsed_ms; time outside every phase is not attributed.

  `children.git_by_site` counts Git launches by source file and line, without
  runtime paths or argument values. Git answers are held per canonical checkout
  and resolved administrative directory, and object and revision probes batch
  through one `cat-file --batch-command` reader per administrative directory
  while reads are stable. Repository locations, existing full-OID resolutions,
  blobs, trees, and absent paths proven inside an existing commit's tree
  survive Git writes; absent full OIDs are never cached, and branch, HEAD and
  ref reads expire on writes. Git writes, project commands, lock acquisitions
  and fresh observations close open batch readers. Project commands and every
  lock acquisition, including an uncontended lock, discard every held answer.
  Authorization boundaries start fresh mutable observations. Movement guards
  take independent observations. Integration's agreement between readiness
  and the decision's own target observation is in `arc guide
  change-integration`.

  `coverage` names what the counters see. `ledger: store` counts ledger
  files read through the store's readers, not a file a diagnostic opens on
  its own; `children: arc` counts processes arc starts, not those a library
  starts for it, such as session discovery's.
