BOUNDED PLANS
  Bounded multi-slice plans map onto existing Arc surfaces with no new journal
  kind or top-level verb. Each owning topic holds its full contract; this topic
  connects the pieces for a lead running a sliced plan from intake to close.

  Ledger as a progress series (`arc guide progress`, `arc progress --help`):
    Start a series linked to the plan with
    `arc progress start <topic> --title <title> --follows <plan>`
    (adding `--gated-waves`, `--wave <id=title>`, and `--proof required|none`
    as needed). Import a planner's ledger table atomically with
    `arc progress add <series> --from-tsv <file>` (or `-` for stdin; preview
    without writing via `--dry-run`). Any invalid row or dependency cycle
    refuses the whole import with all errors collected and leaves
    `events.jsonl` unchanged. Order slices with `arc progress waves` and
    `arc progress depend`; inspect claimable work with `arc progress --ready`.
    Close every item explicitly: linked changes integrate, non-code work closes
    with `arc progress done`, superseded work closes with `arc progress drop`,
    deferred work moves with `arc progress transfer`, and the completed series
    closes with `arc journal conclusion <topic> --body-file <file>` and
    `arc progress retire`.

  Checkpoints as questions (`arc guide questions`, `arc guide milestones`):
    Pose a bounded checkpoint packet on a discussion with at least two options:
    `arc journal question <file> --placement opening|closing --option <opt-a> --option <opt-b> --body-file <file>`
    and record delivery with `arc journal delivered <file> --question <id> --to person`.
    Hold waiting slices individually with `arc progress wait`, or gate open
    critical-track items in a milestone wave (including wave 0) and later gated
    waves with
    `arc milestone wave add <milestone> <id> --after-question <discussion>:<question>`
    (sideband tracks remain eligible; see `arc guide milestones` for the full
    wave-readiness rule). Answering the question (`arc journal answer`) opens
    the gate. A skipped checkpoint is never recorded as passed; record owed
    follow-up explicitly.

  Milestones as multi-track runtime (`arc guide milestones`, `arc milestone --help`, `arc begin --help`):
    Compose one or more progress series under
    `arc milestone start <topic> --title <title> --follows <plan> --wave <id=title> --brief-scaffold bounded --must-read <locator>`
    and attach series with `arc milestone track add`. Critical-track waves are
    gated by default; `--ready` lists claimable work across tracks. Opening a
    change with `arc begin <slug> --item <series>:<item>` (repeatable across
    one or more local series) inherits the enclosing open local milestone's
    `--brief-scaffold`, `--review-rounds`, `--final-round-max-lines`, and
    `--must-read` locators onto the change (explicit flags override defaults;
    `--must-read` merges and deduplicates). Defer unfinished slices across
    milestones with `arc milestone defer` and close with `arc milestone close`.

  Bounded briefs, checked siblings, and per-item proof (`arc brief --help`, `arc guide probes`, `arc guide progress`, `arc guide exit-codes`):
    Enforcement is opt-in per scaffold or per series/item; undeclared projects
    are unaffected. Inspect the built-in contract with
    `arc journal scaffolds --show bounded`.
    - Required sections: `arc brief <change> --scaffold bounded --body-file <file>`
      validates that the caller's body supplies non-empty `Ledger`, `Siblings`,
      `Scope`, `Out of scope`, and `Acceptance` sections outside HTML comments.
    - Checked siblings: a brief may include at most one fenced `siblings` block
      (`changed <path>`, `unaffected <path> -- <reason>`, or
      `deferred <path> -> <[project::]series:item>`, using literal files or
      directory prefixes, no globs; exact-path directive contradictions are
      refused at brief write). Evaluation diffs the patchset's own commits
      (`merge_base(base, head)..head`) with `--no-renames` (so both old and new
      paths of a rename count as touched) and classifies each touched path by
      longest matching prefix. Under `siblings = "enforce"` (including
      `bounded`), the block is required at write time and any declared `changed`
      path untouched in the patchset's own diff blocks readiness with exit 22
      (`siblings-unchanged`), and any touched `unaffected`/`deferred` path
      blocks readiness with exit 24 (`siblings-excluded`, naming each path's
      reason or deferred target and advising revert or `arc brief`). In
      advisory mode, touched excluded paths emit an `excluded-scope-touched`
      advisory without blocking readiness, while still disqualifying unreviewed
      final-round repair commits (`arc guide repair`). Relaxing or dropping an
      earlier brief's `unaffected`/`deferred` exclusion takes effect only when
      the later brief holds waiver authority (local briefs always satisfy it;
      imported briefs require `Role::Waiver`). Unmatched paths report in
      `undeclared_scope`, and legacy conflicting briefs resolve contradictions
      as `changed` with a `siblings-conflict` advisory.
    - Per-item proof: opt in on a local series (`--proof required`) or override
      individual items (`required` or `none`) with `arc progress proof` (see
      `arc guide progress`). Bind acceptance probes to covered items with
      `--probe <name=cmd> --for <name=series:item>` or `--probes-json`. Each
      linked standing item in an active local series whose effective item proof
      mode is `required` must be covered by a discriminating probe (failing at
      base, passing at head); any uncovered item blocks readiness with exit 23
      (`items-unproved`). Proof scope is this project's journal only.
      Integrated items surface `proved` and `proved_by` in `arc progress`.
    - Readiness precedence: `acceptance-probes-not-green` (12) ->
      `siblings-unchanged` (22) -> `siblings-excluded` (24) ->
      `items-unproved` (23) -> `hold-active` (4).

  Offline proof cost, budgets, and verification (`arc guide probes`, `arc guide gates`, `arc guide gate-costs`, `arc guide gate-rounds`, `arc verify --help`):
    Match check cost to what it protects:
    1. Slice acceptance and bug fixes -> offline acceptance probes bounded by
       `--probe-budget`, `--probe-timeout`, and layered `[probes]` policy
       (minimum effective bound wins; live tightening invalidates slower or
       unmeasured receipts; judged with the same budget and busy-host model as
       gates).
    2. Area behavior -> module or area test suites run on demand outside
       integration gates.
    3. Named invariants -> integration gate witnesses inside fixed gate budgets,
       proven to fail in the bad state first; trim or replace weaker checks
       before raising a budget.
    Run verification with explicit selectors (`arc verify <change> --all`,
    `--gate`, or `--probe`; bare `arc verify` selects nothing).

  Execution, review, and debt (`arc guide change-commands`, `arc guide debt-review`, `arc guide debt-clearance`, `arc guide contributions`):
    Record checked premises with `arc keep`, snapshot reviewable heads with
    `arc snapshot`, inspect readiness with `arc check`, record user-visible
    changes with `arc changelog`, and land with `arc land --cleanup` (or
    `arc land --together` for atomic multi-change landings). Defer review-debt clearance
    eligibility to Arc's clearance policy. Declare `arc debt` whenever independent
    review is skipped, deferred, or ineligible.
