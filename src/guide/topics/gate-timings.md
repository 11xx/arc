PER-CHECK TIMINGS AND LANDING COST REPORTING
  A gate may declare timings = "checks.tsv". Its command writes the relative
  file inside its worktree on each execution. Separate gates use separate files.
  Arc never deletes it. A file unchanged since the attempt began is stale.
  The file must be regular, with no final symlink and no parent outside the
  worktree. Ignore generated timings in Git to keep execution evidence clean.
  Missing or inaccessible files, stale files, and malformed or oversized input
  produce an advisory receipt error, never a gate failure.

  The UTF-8 line format is `arc-check-timings/1` on the first line, followed
  by one check per line: name<TAB>milliseconds<TAB>pass|fail. Names are unique,
  nonempty, at most 128 UTF-8 bytes, and contain no control characters.
  Milliseconds are unsigned whole decimal integers. At least one check is
  required. Outcomes describe observations; the command's exit status decides
  the gate outcome. For example, with literal tab characters:

    arc-check-timings/1
    parse-config	12	pass
    reject-corruption	230	fail

  Input is bounded to 65,536 bytes and 512 check entries. An exceeded limit or
  any malformed entry discards the whole file with an error. Each run keeps
  at most 32 checks, failures first, then slowest within each outcome, with
  name as the tie break. Its receipt names the number dropped. These optional
  check_timings fields travel with command timing through replay and reuse;
  absence stays absent and older receipts remain valid. The path stays outside
  declaration identity and declaration-conflict checks: it observes a command
  and changes nothing the command checks or what its existing evidence proves.

  Reports aggregate direct executions of the current command and timeout in
  the newest environment. They show the ten slowest retained check names by
  median cost, participation count, and changes on which the check failed.
  A check with no retained failure prints "never failed in N runs, costs M
  seconds". N counts only runs retaining that check, not reuses or missing
  observations. This is recorded history, not proof that a check caught nothing
  or that it can be cut. Dropped checks and invalid or absent timings are
  counted explicitly. Arc builds no result store, impact planner or diff judge.

  Landing costs use the latest 100 readable integrated changes, including
  asserted and legacy closures and each completed stack member separately.
  Each change pays the sum of run_ms of its executed, named integration gates
  through closure, including failures and reruns. Reuse, selection, base passes,
  attestation and not-admitted attempts pay nothing; publication is excluded.
  A stack's shared execution is charged only to the member recording it.
  Missing run_ms makes that change unmeasured; duration_ms is never substituted.
  Median (lower middle) and p90 (nearest rank) are known only when assigning
  every unmeasured cost zero or arbitrarily large values yields the same result;
  otherwise that statistic and any dependent budget judgment are unmeasured.
  The report names missing samples and the zero-execution share of all window
  landings. Empty history has no median or share.
  The 7/30-day windows use closure time and include every readable change
  landed within that period, charging its complete landing cost there.
  Paid totals are null if any such change is unmeasured or the sum
  overflows; measured_ms retains the known lower bound. Unreadable changes
  remain collection failures.
  Preparation paid is reported beside gate time for the same landings and
  windows, and for each gate over its runs, from prepare_ms on the same
  receipts by the same rules: a receipt without prepare_ms leaves its
  landing's preparation unmeasured, and a percentile is stated only when
  known. The landing budget judges gate time alone.

  Landing time is what a landing cost the person waiting: gate time,
  preparation and arc's own commands, summed per landing, window and
  period, and by `arc show` for an integrated change. Each event's stamp
  (`arc guide schemas`) gives its process's running time and the gate and
  preparation time it had recorded, as the two columns count it, on any
  change. arc's own time sums, over the processes that wrote the change's
  events from the shipped patchset's `patchset-added` through the
  integration event (the `arc stats --round-trip` window), running time
  less that gate time at the change's last event in each; no other ledger
  is read. Admission waiting (`wait_ms`) and publication or not-admitted
  gate runs stay in arc's own time; a process its concurrent gates outran
  counts zero. Time between commands is not counted. Work after a
  command's last event on the change is not seen, so each command's time
  is a lower bound; a command landing several changes counts in each. An
  event lacking a stamp field leaves its landing's own time and sum
  unmeasured. The sum is reported, never budgeted: it includes time a
  project cannot change, and the landing budget judges gate time alone.

  Total bounds the worst-case integration suite and is enforced.
  Landing declares typical executed cost and is advisory, reported against
  the latest-100 median with a doctor advice finding when exceeded.
  Declare landing = "2s" in [budget]; it needs no raise record and never
  changes acceptance. Its value comes from the invoking change's destination
  branch, or the current branch without a matching change, combined with the
  operator's landing declaration by minimum; change-head additions do not bind.
  A detached checkout without a matching destination reports it unobserved.
  A [budget] table enforces when it has no `landing` key, the empty table
  included, or when beside `landing` it sets `total`, `raise`, `raise_per`
  or `exclude` to other than its default; `landing` alone, or with those
  keys at their defaults such as an empty `exclude`, does not. An enforcing
  table in any layer of the effective suite makes every required
  integration gate need a budget, in every profile. Per-gate budgets
  without such a table require none of the others. The gates needing one include a gate the destination
  declares and a change's head removes, since the change still owes it. A
  removed gate that has a budget on the
  destination keeps it; one that has none cannot be given one, so a change
  cannot both remove it and declare a total. Land the replacement first
  with no total declared, then declare budgets and the total in a following
  change, once the destination holds only the gates it keeps; the refusal
  names this route.
