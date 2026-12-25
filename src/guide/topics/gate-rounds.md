GATE ROUNDS
  A gate decides whether a change may land. A round brings one project's
  gates inside a bound the operator sets; this topic is enough to run one.
  Declarations, selection and budget judgement are defined in
  `arc guide gates`, cost kinds, levers and check timings in
  `arc guide gate-costs`, and raises in `arc guide gate-raises`.

  What arc does for a round, each defined in its topic:
  - Budgets. A round declares a budget for each integration gate and a
    `[budget] total`. `arc guide gates` defines what arc then requires and
    how it judges a run; `arc guide gate-raises` defines raising one.
  - Not running again. A gate should not run again for content it has
    passed, nor for paths that cannot affect it. Exact-tree reuse and
    selection by `paths` (`arc guide gates`) and adopted base passes
    (`arc guide base-passes`) serve that aim; each names when the gate
    runs anyway.
  - Checks that never started. By convention a gate's own wrapper exits 75
    when its checks never started, and arc records that as not run, never
    as a pass; `arc guide change-gates` defines it and what outranks it.

  The rest is judgement, which no command holds:
  - The bound comes first. The operator names it in seconds before anything
    is measured: a total, and a share per gate where the operator splits it.
    A measurement over the bound is the list of what to cut or make fit,
    never a reason to move it. Nothing is skipped to fit.
  - A check earns its place by what it guards, not by being cheap. Rank the
    checks by what must never break, fund those first, and give what is left
    to the rest. Cutting by cost alone removes the slowest checks, whatever
    they guard.
  - A witness states one claim, runs in a few seconds, and fails first on
    the unfixed code or a faulty variant, for the reason it names.
  - No inventories on the landing path: no whole suite, matrix, sweep or
    all-frame comparison runs at integration because it exists. Publication
    is rare and off that path. It checks the artifact it ships and may run
    the remaining suite; a failure there is fixed, or the test removed,
    before the release. A check that guards a landing is made to fit, not
    moved to publication.
  - No retries. A failure fails; a flake is a defect; busy-host acceptance
    is defined in `arc guide gates`. A check that fails only under load
    is fixed or given less concurrency.
  - Nothing passes with coverage owed. A check that did not run is reported
    as not run, and a named check that was skipped or missing fails its gate.
  - A check gets a private home, temporary directory and state. It never
    reaches the person's own.
  - Prefer making a defect unrepresentable. A type, a module boundary or a
    single source of truth that rules a defect out beats any test of it. Two
    lists of the same thing are a defect waiting to happen; derive both from
    one.

  When a defect gets through:
  1. Reproduce it, or show the static contradiction that proves it.
  2. Name the layer that should have caught it.
  3. Make the bad state unrepresentable or remove the second source of
     truth. Only when neither is possible, add the smallest witness that
     fails first.
  4. Record the escape, naming that layer, with
     `arc journal note --kind incident <topic> --body-file <path>`, so the gate
     decision's revisit trigger fires on evidence.
  5. Delete the checks the repair supersedes.

  A round is one session. It ends with every gate inside the bound and the
  round recorded. `arc gates over` prints steps 1 to 8 as the order of work.
  1. Get the number first. Ask the operator for the bound before measuring.
  2. Measure serially, before changing anything: `arc gates measure`. Then
     read `arc gates`, which sorts each gate's recorded runs into the cost
     kinds of `arc guide gate-costs` and lists its slowest checks when the
     gate declares `timings`. A fixed cost per check, such as starting a
     process or a browser or waiting out a server's shutdown, shows in those
     checks and in the test runner's per-test setup and teardown.
  3. Remove the waste, which costs no coverage: the levers of
     `arc guide gate-costs` in their order, up to cutting tests. Duplication
     answers to reuse, `paths` and base passes; queueing, to fewer and
     shorter runs holding an `exclusive` lock. A build a gate needs is
     declared as preparation, `[prepare]` in `.arc/worktrees.toml`
     (`arc guide files`), so `arc gates` shows its time beside the gate's
     rather than inside it. Landing time adds arc's own commands to both
     (`arc guide gate-costs`); the bound judges gate time alone.
  4. Rank the checks by what they guard, as above, and cut from the bottom
     until the bound holds, never by cost alone.
  5. Make what matters fit. Shorten the product's waits inside the test,
     leaving whole any wait a check depends on. Start the longest checks
     first, each on its own worker.
  6. Lower concurrency until nothing fails under load: contention sets the
     ceiling, not the core count. Gates share a run only as a measured batch
     (`arc guide gates-together`).
  7. Stop at a named floor, as below.
  8. Raise the budget last, within the change's allowance:
     `arc gates raise <gate> --reason <text>`.
  9. Prove it. `arc gates init` runs six serial rounds of every integration
     gate and writes budgets from them; a failed round writes nothing. Where budgets
     are declared it refuses: `arc gates measure --runs 6` measures six runs
     of each gate, every gate's worst run must fit its budget, and a budget
     may be lowered by hand (`arc guide gate-raises`). The budgets must fit
     the bound. Each regression check fails with its fix reverted.
  10. Write it into the project. `.arc/gates.toml` is the one home of what
     the round settled: `budget` per gate and `[budget] total`; `paths` for
     each gate, with `arc gates paths` showing what no gate claims;
     `exclusive` where two runs disturb each other; and `[selection]` with
     `inert` for paths that affect no gate and `base_passes` for selection
     across changes. A README points at the declaration rather than
     repeating its numbers.
  11. Record the round in the project's journal with
     `arc journal conclusion <topic> --body-file <path>`: the bound, each
     gate before and after, what was cut and what it guarded, the floors
     named, and what surprised.
     `arc workspace gates` is the view across projects, including those
     with no gates or no budget yet.

  When to stop:
  - A floor is named and left: a browser's second to start, a compiler's
    interface cascade. Fighting a floor is the rabbit hole.
  - No infrastructure before a measurement asks for it: no result store,
    impact planner or judge until receipts show the duplicate or the
    misclassification it would remove.
  - A fix that needs a second session is filed as its own work, with the
    measurement that justifies it, by
    `arc journal todo <topic> --body-file <path>`.
  For how landing witnesses sit alongside slice acceptance probes and on-demand
  area suites in bounded plans, see `arc guide bounded-plans`.
