GATE COSTS
  `arc gates [--since SINCE] [--gate NAME]` and `arc gates over` diagnose costs
  from receipts without altering acceptance. Indicators suggest what to measure.
  Diagnostic medians (lower middle) use up to the latest 20 executed runs for
  the current command, timeout and newest environment. `gates over` uses the
  overrun's effective declarations from any checkout (or the checkout's own).
  Missing fields stay unmeasured (legacy duration_ms never substitutes). Stage
  distributions, wall/CPU coverage, comparable groups and cold/warm splits are
  in `arc guide change-gates`; `overruns` groups runs by target, gate,
  declaration and budget.

  Linux counts user-space instructions across inherited descendants with a
  holder-owned perf_event_open counter installed before exec and read after
  the tree exits. An inherited task-clock counter supplies total tree CPU,
  including auto-reaped children; waited user/system time stays separate.
  CPU masks are checked at entry and the unreaped leader's exit.
  /proc/stat busy CPU excludes idle and I/O wait; capacity is elapsed time
  times online logical CPUs. The holder samples across the command tree's
  lifetime. Arc also samples from invocation startup to gate spawn, subtracting
  its process and known child-tree CPU, and excludes its measured CPU during runs.
  Incomplete, multiplexed or refused perf counters are absent measurements.

  The busy-host rule excuses a command time over its budget only when every
  condition of the rule version its receipt names holds. Version 2, the
  current rule, requires, against the newest eligible reference:
  - at most 3% more user-space instructions, at a rate of at least 10% of
    the reference's instructions per tree user-CPU second; zero counts and
    lower rates are absent evidence.
  - at least 25% unrelated CPU use both before and during the gate. Before
    is verification startup to just before spawn, at least 100 ms, less
    arc's process CPU and every earlier tree it ran. During is host busy CPU
    less the gate tree and arc's other measured CPU.
  - a clock within reference.run_ms * (1 - reference_share) / (1 -
    other_share), with 25% slack: each run's capacity left by other work.
  - a tree clock covering the run's waited user and system CPU at a share
    at most 5% below the reference's own share. Wait also reports process
    teardown the clock never sees, about a tenth of the CPU of a command
    that starts many processes, so the share is compared with the
    reference's and never with a fixed bound.
  Version 1 holds the same thresholds without the coverage condition. A
  receipt carries its reference, rule version and thresholds; readers judge
  it by the thresholds of the version it names, which must match that
  version's exactly, and by the current budget, without replacing the
  reference or consulting live load. A threshold change takes a new rule
  version. Unattributed concurrent batches, a holder or leader with
  restricted CPUs, missing or incomplete counters or host readings, and
  under version 2 a missing tree clock on the run or its reference, get no
  excuse. Other arc invocations' parallel lanes qualify
  only through the before condition.

  A reference is a clean, unmoved, unexcused direct pass, outside --parallel
  batches and acceptance probes, of the same gate and declaration on the same known hostname,
  logical CPU count and CPU model. Its tree is this run's tree or its revision
  leads to this run's destination. Its clock must fit the budget in force.
  Cached receipts never supply references.
  Legitimate added work becomes its own reference after one clock-fitting pass
  on a quiet host. Lowering the budget retires an excuse whose reference
  stops fitting. Excused runs never become references, raise evidence or
  base-pass seeds, including after a raise; neither do runs recorded under
  a suspension (`arc guide gates`). Kernel instructions are
  uncounted. Known limit: added waiting on an already busy host can fit the
  measured delay allowance; a quiet run exposes it. What the counters cannot
  follow is in `arc guide change-gates`.

  Refusals include this change's per-change increment and maximum from its
  destination budget, including the first observed refusal. They name command
  time, effective budget and sources, excess, host,
  start load averages and online cores, CPU where recorded, and excluded wait
  and preparation. Missing observations stay missing. Load above the core count
  may indicate possible host contention; start load alone grants no excuse.

  Verify warns when the median of up to 20 matching command-time observations
  in this change exceeds 80% of its budget; legacy total durations are excluded.

  Budget shares use at most the latest 20 command-time observations for the
  current command and declared timeout, in the newest observed environment.
  Legacy duration_ms samples remain in the named historical distribution and
  never enter budget shares. A median above 80% is labelled in the report.

  `arc workspace gates` rows include declared total, landing median and p90,
  and landings, paid gate time, preparation, arc's own time and landing
  time in 7/30 days. They sort by 30-day measured gate time descending (the
  known lower bound when incomplete), then project name; unobserved
  projects follow readable ones.

  For landing cost aggregation and budgets, see `arc guide gate-timings`.

  `arc gates init [--runs N] [--publication]` measures six serial rounds of
  integration gates (skipping publication-only unless `--publication`). Budgets
  are `max(worst + spread, ceil(1.05 * worst))` rounded up to 2 sig digits
  (min 1ms); `[budget]` gets `mode = "advisory"` and integration `total`
  (leaving publication-only outside total). Existing bytes are preserved;
  existing budgets, failures or mid-run edits refuse without writing.
  `arc gates over [CHANGE] [--gate G]` shows the newest over-budget or
  advisory-overrun run, sources, host observations, artifacts, cost kinds,
  slowest checks and `arc guide gate-rounds` order of work.

  Overrun observation and performance items (`arc gates`, `arc workspace gates`):
  executions deduplicate by `(origin, gate, run_id)` (never multiplied by reuse,
  imports, retries or shared landings) and group by `(target, gate, declaration,
  budget, policy_mode)` with replaced declarations labelled. Slow runs warn
  immediately; the first completed landing relying on `advisory-overrun` opens
  one typed active performance item per group (unlanded runs do not; no journal
  or review-debt writes). Visibility-only priority warns on `>=3` of the last
  `10` distinct landed trees using unexplained advisory overruns (1 slot/tree
  fixed by first qualifying landing) or a `>=2x` target active-spell run; it
  never blocks. Five successive within-target distinct landed trees recover the
  item (missing/incomparable evidence cannot); a new advisory overrun landing
  reopens the same group, preserving counts, peak excess, changes, receipts,
  host evidence and join gaps.

  `arc gates measure [--runs N] [--gate G]` (`--concurrent`: `arc guide
  gates-together`) runs declarations sequentially five times by default,
  honoring timeouts and `exclusive`/`admission` (`arc guide gates`), printing
  wall/CPU, instructions, other-CPU share, admission wait, spread and cores.
  Not-admitted rounds contribute no sample. Writes no ledger events; failed,
  timed-out, unmeasured, unknown or zero-run invocations exit 1.

  Five cost kinds:
  - waiting: paired wall/CPU medians have wall >= 100ms and wall >= twice CPU.
    CPU is observed child user plus system time; I/O and sleeps can both wait.
  - queueing: median wait_ms >= 100ms and >= 10% of median command wall time.
  - duplication: executions on integrated changes divided by integrated changes
    exceed one. The numerator matches the current command and timeout across
    environments; the denominator is every readable integrated change in the
    ledger, including changes answered entirely by reuse. Reuse, selection,
    base passes, attestation and not-admitted attempts contribute no executions.
    Changes without an execution still count in the denominator; no integrations is
    unmeasured, not a zero-cost claim.
  - preparation: median prepare_ms >= 100ms and >= 10% of median command wall.
  - real-work: paired wall/CPU measurements exist and the waiting threshold
    is not met. This is an indicator of command work, not proof of useful work.
  Waiting/real-work needs paired fields; queueing and preparation need their
  own field and wall. Absence never means zero.

  The order of work that `arc gates over` prints is steps 1 to 8 of a round
  in `arc guide gate-rounds`, which also holds the rules a gate follows.

  Levers, in order, are guidance arc states and does not automate:
  1. Use an optimized binary for spawned tests.
  2. Build an artifact the checks share once, behind a lock.
  3. Skip durability syscalls behind an explicit test-only switch.
  4. Use cheaper fixtures.
  5. Kill a throwaway process; do not ask it to exit.
  6. Use events in place of sleeps and polls.
  7. Increase harness parallelism or remove a shared serialization point.
  8. Call in process where no process is needed.
  9. Split a suite into gates by area with `paths`.
  10. Cut tests on evidence of what each has ever caught, ranked by what it guards.
  Cost and failures inform review; they do not choose which check to remove.

  For per-check timings (`timings = "checks.tsv"`, `arc-check-timings/1`)
  and command/timeout aggregation, see `arc guide gate-timings`.
