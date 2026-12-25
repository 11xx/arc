GATES
  `arc gates [--json]` lists every declaration on this tree beside its cost
  across changes, from per-change verification events. Declarations include
  `exclusive` and `admission_ms`, the effective admission limit when a lock is
  named or an explicitly declared limit. Both are null when omitted without a
  lock. Gate rows include budget_ms, sources, command-time budget share and the
  last measured over-budget run. The report includes the declared total and
  the unqualified integration sum; profile violations are listed separately.
  Runs, base passes, exact-tree reuses and selector skips are counted separately; attested
  evidence and not-admitted attempts are separate from runs and timings.
  History groups gates by name across declarations. Median (lower middle),
  p90 (nearest rank) and worst use command `run_ms`; only older events without
  it use `duration_ms`, including preparation and waiting. The report names
  how many such samples it uses. `ever_failed` describes observed runs;
  `last_failed_first` is the latest change whose first observed verification
  failure was this gate, with its time and event. Dedicated publication
  receipts are outside this per-change history.
  Each declaration includes `paths` and its effective `inert` exclusions.
  `unclaimed_paths` counts tracked paths outside inert exclusions that no
  explicit gate pattern names; a gate with no paths does not name a path.
  Unreadable changes are named, readable history is retained, and a partial
  report exits 16. JSON is `arc-gates/1`, including `confine`.
  See `arc guide gate-costs` and `arc guide gate-confinement`.

  `arc gates compare BASE HEAD [--json]` pairs recorded observations by gate
  or exact ad hoc command. See `arc gates compare --help` for references.
  A run lists its selection, which can be a subset. The full required set is
  unknown. Missing terminals leave execution unknown. Reuse, selector skips,
  bypasses and attestations supply no fresh execution. Only selected evidence
  is compared. A candidate describes a difference under recorded conditions
  and grants no clearance. Optional manifests join exact checks. Symptom
  matches require complete diagnostics. Timings cannot prove order.
  For explicit paired execution see `arc gates pair --help`.

  `arc gates paths [--json]` reports tracked paths, affected gates and why
  coverage is mandatory, using one `git ls-files` with no ledger reads or
  per-path commands. JSON `arc-gate-paths/1` has `paths` rows (`path`, `gates`,
  `inert`, `unclaimed`, `all_gates_reason`) and `unclaimed_paths` names.
  Reasons are `unclaimed`, `dangerous`, `protected-arc`, `selection-input`,
  or null; protected inputs follow `arc guide base-passes`.
  Inert paths are not unclaimed.

  See `arc guide gate-costs` (history, init, measure, overruns),
  `arc guide gate-rounds` (rules, method) and `arc guide gate-raises` (raises).

  `arc workspace gates [--json] [--under PATH|--here|--global] [--retired]`
  lists each registered project's declarations and its own ledger's costs,
  including projects without gates. Global is the default. Scope and the
  collection manifest follow `arc workspace backlog`: retired registrations
  are counted without observation, `--retired` lists them, orphaned anchors
  are failures, and empty unresolved registrations count as empty. Partial
  collection retains readable rows and exits 16. JSON is
  `arc-workspace-gates/1`. These commands record no events and their ledger
  reads do not require a parseable append policy.

  Gates are `[gates.<name>]` tables in `.arc/gates.toml` or the operator
  policy:

    command = "<shell command>"
    profiles = ["<profile>"]            omitted: required for every profile
    events = ["integration"]           omitted: integration and publication
    timeout = "10m"                     s, m, or h; omitted: no declared timeout
    budget = "2.5s"                     command wall limit for acceptance
    budget_mode = "advisory"            advisory | legacy | hard (default legacy)
    interface_budget = "10s"            limit for Change-size: interface
    invariants = "<path>"               target-branch list; ARC_INVARIANTS
    timings = "checks.tsv"             optional observations; guide gate-costs
    paths = ["src/", "tests/"]           omitted or empty: every non-inert path
    concurrent = true                   measured batch; arc guide gates-together
    exclusive = "host"                  host-wide lock name; omitted: no lock
    admission = "60s"                   lock wait limit; omitted: 60s
    environment = "<probe command>"     evidence counts only where the probe
                                        prints the same output, run against
                                        the content being evaluated
    binds = "commit"                    a pass answers for its commit, not
                                        its tree; omitted: "tree", as an
                                        older arc reads it

  `bypass` has no effect (doctor reports, check warns); unknown keys refuse.
  `interface_budget` needs `budget` and `>= budget`; under `Change-size:
  interface`, omitted `interface_budget` falls back to `budget` and on a
  stricter layer caps any wider `interface_budget` at that layer's `budget`.
  `[budget] total` sums ordinary `budget` only, never `interface_budget`.
  `invariants` reads target's list and binds reuse (`arc guide contributions`).
  `[probes]` sets default bounds and `test_paths` (`arc guide probes`).

  Budget durations accept positive whole ms (`ms`/`s`/`m`/`h`, e.g. `2.5s`,
  `0.001s`); overflow or sub-ms refuses. `[budget]` may declare `total` and
  `mode` (`advisory` | `legacy` | `hard`). Which integration gates need budgets
  is in `arc guide gate-costs`; `arc guide gates-together` covers profile/batch
  totals. Effective suites validate every profile and the unqualified case;
  missing budgets or excessive sums fail doctor and block check, accept
  and land even when gate rows are green.

  Effective budgets take the minimum of applicable destination, change-head,
  operator and staging declarations; effective `budget_mode` takes the strictest
  (`hard > legacy > advisory`), including across mixed-landing members, so a
  proposing branch cannot weaken its destination. Unmarked budgeted gates stay
  `legacy`. Absence never loosens a budget or total. Higher repo declarations
  need an accepted raise record (`arc guide gate-raises`); independent operator,
  staging and member minima still bind. Budgets and modes are outside execution
  identity: reuse selects the structurally eligible receipt, then re-evaluates
  current destination budget and mode without searching older runs or retrying;
  a refusal needs `arc verify --rerun`.

  Raw pass stays `pass` in the ledger even over budget; clock equality fits.
  Overruns depend on effective mode: `hard` refuses even on busy hosts or under
  suspensions; `legacy` accepts only via busy-host proof (`arc guide gate-costs`)
  or an active suspension; `advisory` accepts completed measured integration
  passes as `advisory-overrun` (warning on first slow pass, never on publication,
  which resolves `advisory` to `legacy`). Failures, timeouts, missing timing,
  stale trees and other blockers still refuse. Advisory overruns never set
  targets, seed work references or base passes, or earn raises. Guarded
  integrations and landings persist per-gate `gate_budget_authorizations` beside
  `gate_evidence`. Non-legacy modes and advisory overruns adopt store format 17
  (refused through format 16); unmarked legacy stores keep prior formats.

  Verify exits 1 on budget refusal (incl. `--parallel`). Status, check and show
  project current budget judgements (`verdict`, `budget_mode`,
  `budget_acceptance_basis`, `budget_ms`, `run_ms`, `excess_ms`, `sources`,
  excuse/suspension) and `gate-advisory-overrun` advisories. Missing `run_ms` is
  unmeasured (`duration_ms` never substitutes). Explain separates historical
  authorization from current applicability without rewriting closure.

  Without `timeout`, budgeted commands get `10x` effective budget (checked ms),
  including drain/cleanup and excluding admission/preparation. Evidence keeps
  `timeout_seconds` as declared and records `execution_limit_ms`/`origin`.
  `arc gates` counts excused, suspended and advisory-overrun runs. Work
  references/excuses adopt store format 12 (refused <=11); budgets adopt store
  format 9 (refused <=8) on budget writes/imports. Every evidence consumer
  judges budgets and modes in force: verify, status, accept, land,
  candidate verify/select/promote and publication.

  `arc gates suspend --for DURATION | --until RFC3339 --reason TEXT [GATE]...`
  records a ledger-local budget suspension (actor, reason, start, end, gates;
  max 24h; no GATE covers all); `arc gates resume` ends active suspensions.
  While covering a gate, passing over-budget runs are accepted wherever
  integration or candidate evidence is judged (verify, status, check,
  accept, land, candidate verify/select/promote) at judgement time: earlier
  receipts count, and ending the suspension refuses them again. Failing gates,
  missing budgets, excessive sums, operator ceilings and raise rules still
  apply; publication stays strict. Verdict is `suspended` (`budget.suspension`
  on status/check/show; verify prints `accepted over budget`). Suspended runs
  never seed references, raises or base passes. `arc gates` counts them and
  names the last; `arc gates`, `arc status` (budget_suspensions) and
  `arc catchup` list active suspensions with end and reason. Export drops them
  and foreign copies accept nothing; receivers judge receipts by their own
  budgets. Suspensions and runs under them adopt store format 13 (refused
  through format 12).

  A gate command exits 75 (`EX_TEMPFAIL`) to say it did not run, which arc
  records as `not-admitted`. Both are described in `arc guide change-gates`.

  An exclusive name admits one command at a time across checkouts and projects
  in the account (`host` conventionally reserves the machine; another name can
  reserve a browser or port). Locks and durable receipts live under
  `~/.local/ai/arc/exclusive` (or sandbox home), apart from ledger, queue and
  slot leasing. A holder keeps the lock until its last descendant exits,
  including detached children and after the launching arc exits. Requests record
  `request_id`, role (`landing` > `acceptance` > `implementation`, FIFO in
  class), monotonic `arrival_seq`, owner (PID, start ticks, project, change,
  gate), work fingerprint, private ownership token (hash only on disk),
  position, deadline and `waiting`/`admitted`/`expired`/`cancelled`/`finished`
  state. After two priority bypasses with an older waiter, the next turn admits
  the oldest waiter and resets the counter. Rebind preserves `arrival_seq` only
  when token, owner, resource, work fingerprint and role match a live waiter;
  changing work, owner or priority requires fresh admission. Waiters follow OS
  events without polling, recover dead waiters and emit flushed progress.
  `arc gates admission [<name>] [--json]` inspects read-only; `arc gates admission
  cancel <NAME> <ID> --token <TOK> [--wait]` verifies token, project and live
  PID start ticks/process group before cancelling an owned wait or command
  group, keeps the lock until the last descendant exits and never records a pass
  (`arc-gate-admission/1`). Expiry starts no command, leaves timeout untouched
  and records `not-admitted` (exit 75 on the receipt), not failure. `wait_ms`
  separates wait from `run_ms`. Positive durations (`500ms`, `2.5s`, `2m`, `1h`)
  are accepted. Both keys stay outside evidence identity; either declaration may
  require a lock, matching names take the shortest limit, project/operator name
  differences conflict, and between target and change the target's lock holds.

  For `--event integration|publication`, `[selection]`, `paths`, `inert`,
  and custom delta selectors (`arc-gate-delta/1`), see `arc guide gate-selection`.
