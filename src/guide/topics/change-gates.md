  A gate runs where its change lives, under `arc guide gate-confinement`.
  `verify`, `snapshot --verify`, `done`, and `rebase --verify` execute the
  command in the change's recorded worktree
  and record the evidence at that worktree's head, whichever checkout of the
  repository the command was typed in; the run says which tree it used when
  that is not the one you are standing in. Which gates are required is read
  from the change's target branch, wherever you stand, plus any gate the change
  itself adds, so `status`, `verify`, and `land` agree on what is owed; a
  change cannot delete or weaken a gate its target declares, and `status` lists
  where the declarations in play differ. A change whose target branch cannot be
  resolved is blocked (`target-unreadable`), since nothing says what it owes.
  A recorded brief's gate-shaped probe warning and `arc show`'s review
  checklist use the change's target declarations wherever they are run.
  A change whose worktree is gone has nowhere to gate: give it one with `git
  worktree add`, or record evidence arc did not run with `verify --attest`.

  Executed verification receipts separate `wait_ms` in slot or declared exclusive
  admission (`arc guide gates`), `prepare_ms` configuring build storage, and `run_ms`
  from the command's spawn through its leader's exit and output drain.
  `duration_ms` spans admission, in-run preparation, execution and
  bookkeeping. `prepare_ms` also includes preparation before environment
  probes; a batch charges that shared preparation to its first executed
  command. Preparation before execution need not be inside `duration_ms`.
  A wrapper's own admission wait belongs to its command's `run_ms`; arc
  cannot separate work inside a command. `show --json` and `status` carry
  these observations.
  `load_average` holds the host's 1, 5 and 15 minute load averages and
  `core_count` its online logical CPUs, sampled at command start.

  `cpu_user_ms` and `cpu_system_ms` sum the command's and its descendants'
  usage, excluding arc's holder. The holder is a child subreaper and uses
  wait4 for the command and adopted children, including usage their waited
  descendants contribute. CPU is absent unless every descendant was reaped;
  a timeout or group cleanup that interrupts accounting, or unavailable
  accounting, supplies no CPU figure. Work delegated to an existing external service
  is outside that accounting. Unavailable host observations are absent.

  The busy-host rule (`arc guide gate-costs`) keeps a loaded machine from
  being blamed on a change; it is not proof against a change built to
  deceive it. Work a gate hands to processes outside its tree (a service, a
  container daemon, an emulator) counts as other load, before and during the
  gate. An exec the counters cannot follow lowers the tree clock's share of
  waited CPU, and a drop within the rule's coverage slack hides. A
  descendant that narrows its own CPU set is not seen. A pass on a quiet host exposes each: nothing is
  excused there.
  Attestations, bypasses and older events supply no missing measurements.
  `arc stats` uses `run_ms`, falling back to `duration_ms` only for events
  without command timing. These observations impose no cost limit.

  `change-integrated` and `landing-completed` events (and `closure.stage_timings`
  on `arc-state/3`) carry optional monotonic `stage_timings` measured from
  `CLOCK_MONOTONIC` for `lock_wait`, `verification` (distinguishing `executed`,
  `reused`, `mixed`, and `none-required`, plus non-overlapping `admission_ms`,
  `prepare_ms`, and `run_ms` so concurrent checks never inflate totals),
  `ref_update`, pre-publication `hooks`, and only `push` work Arc observes.
  Legacy records, interrupted recoveries before `applied`, partial movement,
  post-publication hooks, and unobserved stages stay absent rather than
  fabricated. Shared landings record one receipt rather than one per member.

  `arc gates [--since SINCE] [--gate NAME]`, `arc show`, and `arc stats
  --round-trip [--since TS] [--until TS]` (text and JSON) report these stage
  distributions and per-gate wall/CPU coverage read-only without introducing
  automatic thresholds:
  - Percentiles use lower median (`(n - 1) / 2`) and nearest-rank p90
    (`ceil(0.9 * n)` 1-indexed, clamped to `[1, n]`).
  - Shared multi-member landings deduplicate by `landing_attempt`, counting
    each atomic landing once in stage distributions (`deduplicated_members`
    reports stack members collapsed).
  - Missing `stage_timings`, CPU, or `run_ms` (including legacy `duration_ms`-only
    receipts) are counted explicitly as `unknown` with coverage ratios and
    `uncertain = true` on incomplete samples; unknowns are never imputed as 0 ms.
    Non-executed, attested, not-admitted, copied (`work_copied`), and
    out-of-period events are counted explicitly under `excluded`.
  - Per-gate `comparable_groups` partition runs by comparable command and
    measurement conditions (`command`, `timeout_seconds`, `environment`,
    `hostname`, `cpu_model`, `logical_cpus`, `execution_mode`, `checkout`
    [`cold` vs `warm-slot`], and `confined`), keeping preparation, wait,
    admission, CPU, and command wall separate. Cold vs warm-slot preparation
    and run costs are also reported separately on stage and round-trip views.
  - `arc show` renders recorded landing stages and per-verification wall/CPU
    durations in text and exposes `closure.stage_timings` and `timing_summary`
    on `arc-state/3` JSON without altering `landing_time`.

  A pass already recorded for the content answers again instead of running
  again: `verify`, `snapshot --verify`, `done`, `rebase --verify` and an
  integration queue record `verification-reused` for each declared gate whose
  newest evidence there passed under the same declaration and environment,
  and run the rest; `--rerun` on `verify` and `snapshot` runs them anyway.
  Acceptance runs each local gate itself, and `arc publication` reuses only
  with its own `--skip-green`. What a pass answers for, and the `binds =
  "commit"` declaration that narrows it to one commit, is in `arc guide
  rules-evidence`.

  A gate or environment probe runs in its own process group, which a
  terminal's interrupt does not reach. When SIGINT, SIGTERM or SIGHUP reaches
  arc while one runs, arc kills that group, records no result from the run,
  says on stderr that it was interrupted, and then ends with the same signal,
  so a calling shell sees an interruption rather than a failure. A signal
  arc inherited as ignored stays ignored.

  An exclusive admission expiry (`arc guide gates`) or a command that exits
  75 (`EX_TEMPFAIL`), as a wrapper does when a host
  admission queue gives up before any check starts, records `not-admitted`:
  evidence of nothing, neither a pass nor a failure. A timeout outranks it, so
  a command that exits 75 after overrunning its timeout timed out. The gate is
  not green; `status`, `check` and `show` say it did not run and should be
  rerun, `verify` reruns it rather than reuse an older pass, acceptance
  refuses it as unobserved, and a publication guard that ran no failing gate
  records `not-admitted` and exits 1. A not-admitted attempt cannot answer
  an earlier failure.

  Recorded bypasses are history and satisfy no integration or publication requirement.

  `done` moves its caller's live claim to `verifying` before it snapshots,
  and only after every snapshot input is accepted: the attribution,
  `--thread`, and each `--journal-ref`: so an input it refuses leaves the
  claim's stage and its clock as they were.

  A profile with no declared gate runs none: `done`, `verify --all`, and
  `verify --against` exit 0 without appending evidence or preparing
  worktrees, saying plainly that no gate is declared (pointing callers to
  `arc verify --command <cmd>` for ad hoc verification); `verify --gate`
  still refuses undeclared gates and `arc land --together` keeps its empty-gate refusal.
  `arc verify --dry-run` (and `--json` for `arc-verify-preview/1`) previews
  the exact repository, change, profile, event, evaluated revision/tree,
  selected gates, and reuse vs. execute/forced-rerun disposition without
  running gates, preparation, or writing receipts.

  While a change declares `iterating`, `check` reports `iterating` and
  suppresses `no-valid-approval`; every other blocker still applies.
  `arc iterating <change> --off` restores the approval check.

  A findings batch (`--findings-json` on `review`, `audit`, and `external
  verdict`) is read for `blocking`, `severity`, `summary`, `body`, and
  `anchor`, and an anchor for `path`, `side`, `line_start`, `line_end`, and
  `context`. A field that looks like a misspelling of one its finding or
  anchor omits, such as `blocker` or `line`, refuses the batch: the omitted
  field would be recorded at its default, and a non-blocking finding lets an
  approval through. Any other unknown field is ignored with a warning naming
  it; a finding's `id` is ignored silently, since arc assigns finding IDs.

  `review --snapshot` validates the batch and the verdict before it records
  the patchset, and keeps the change locked from that patchset until the
  verdict on it is recorded: a refused review records no patchset, and a
  command acting on the change in between reports the lock busy. Whether an
  approval gates is said once the verdict is recorded; a failure to evaluate
  it is a warning naming the recorded verdict, and the review still succeeds.
