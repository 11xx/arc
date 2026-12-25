PROJECT QUEUES, EXPLAIN AND STATS
  arc catchup <change>   One change's summary, live state, and journal context.
  arc explain <change> [--at <event>]
                         What one change knew and what it was accepted on:
                         contract, supplied context, declared facts,
                         observed reads, rejected alternatives, evaluation,
                         coverage at acceptance, and later knowledge.
                         Observed reads are the change's read records, each
                         with its inferred blob and capture state. A
                         promoted patchset names its selection and promotion
                         in the contract, and the promoted candidate's
                         siblings are rejected alternatives. Every
                         row carries a standing: `recorded` (an event records
                         it), `declared` (somebody stated it and arc did not
                         check it), `inferred` (arc derived it; no event
                         states it), `absent` (nothing records it), or
                         `unavailable` (its source cannot be read now), with
                         a reason for all but `recorded`. The opening
                         artifact is `recorded` when its digest was captured
                         at open, `declared` when not; a pass's inferred
                         falsification reads `inferred`, beside any declared
                         one. Contract,
                         evaluation, and coverage stay on the integration's
                         basis; `--at` hides every other record made after
                         the event, or replays a change not integrated. It
                         writes nothing.
  arc catchup            Lead-facing queue across open changes, unowned
                         branches and worktrees, and the journal backlog.
                         The branches work integrates into are never unowned:
                         the default branch, every open change's target, and
                         a closed change's target that is not itself a work
                         branch.
  arc workspace backlog  The same question asked of every registered project.
    --here | --under <path>  Restrict it to one workspace directory tree.
    --rank-by blocking|availability|coverage
                         Order rows by one recorded fact; the report states
                         the basis it used.
  arc stats --by-model   Per recorded `harness:model[#effort]` coordinate
                         (keeping label-only and bare-session subjects separate
                         verbatim, and unrecorded events in `(unattributed)`):
                         change counts by end state (`integrated`, `abandoned`,
                         `closed` for asserted integrations without an arc
                         merge, `superseded`, `open`), land rate
                         (`integrated / (integrated + abandoned)`, excluding
                         `open`, `closed`, and `superseded`), first-patchset
                         approval rate over closed-out changes, patchsets,
                         rework rounds caused, and verdicts, with counts beside
                         every rate (`arc-stats-by-model/2`; accepts
                         `--since`/`--until`).
  arc stats --reviews    Lexically ordered `(reviewer, author)` pairs and
                         per-reviewer subtotals (`arc-stats-reviews/1`,
                         accepting `--since`/`--until`): verdicts by kind,
                         distinct-CR-patchset rounds opened, inline vs
                         standalone findings under their own actors,
                         dispositions with `recorded_pushback_share` keeping
                         `deferred` separate, and pair-level recorded-only
                         post-first-CR growth with zero Git forks.
  arc stats --provenance How often each provenance record was written where it
                         could have been: falsifications, journal links,
                         rejected alternatives, plan-linked briefs, cited
                         facts, changes with read records: each count beside
                         what it counts in.
  arc stats --round-trip Each integrated change's final landing, from its
                         patchset's recording (or the start of the rebase that
                         recorded it) to the integration event, split into
                         rebase, gates, waiting and integration, with reuses
                         counted; the median, the worst and the five slowest.

  Work waiting for this project lives in two places. The ledger holds changes
  already open; the journal holds everything not yet opened as one. An empty
  inbox does not mean an empty queue: check both, which is what `catchup` does.

  Every inbox bucket is an independent predicate, so a change in a state none
  of them anticipates would land nowhere and the queue would read as empty
  while work waited. The `unclassified` bucket catches exactly that and names
  the reason. A row there is a gap in the derivation rather than a resting
  place: it means arc failed to classify open work, and it is worth reporting.

  Aggregate change observations retain readable changes and name each
  unreadable change with its error on stderr, including with JSON output.
  A read aimed at one change refuses if that change cannot be read. Status
  keeps unreadable prerequisites unresolved, so they cannot authorize
  integration. Operations that require the complete dependency graph refuse
  an incomplete read. A changelog file write requires every change to be
  readable so a failed reduction cannot silently remove an entry. `arc doctor`
  reports each change whose events fail to reduce as `unreplayable-change`,
  with the reduction error, and exits 1.

  Every command in the project orientation answers for the project you are
  standing in. Some
  questions are comparisons: which project to open next, what has waited
  longest, where a verdict is the only thing missing: and those are answerable
  only across projects, which is what `workspace backlog` is for.

  A source check is worth keeping only with the revision it checked: `journal
  verified <file>` records that fact, and the open queue says so on the row.
  Nothing more is said while the stamp holds: that is what verified means;
  the row speaks up once the anchor head has moved past it.
