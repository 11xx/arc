  - A bounded round records what it deliberately left, so the next round
    inherits a list instead of a memory: `arc run end <dispatch> --outcome
    <o> --reviewed-head <sha> --raised-json <path|-> --deferred-json <path|->`.
    A deferral requires a `why` and gets a `def-<ulid>` when it names no id; a
    later round on the same subject discharges it with `--collects <id>`.
    `arc catchup` carries the ones still open.
  - arc holds no routing opinion. It records the --actor and --harness
    it is given and resolves an undeclared model from the acting session.
    Who to delegate to is the caller's policy, not arc's.
  - A delegated session binds its boundary with `ARC_ROLE` or `--role`. An
    implementer may not record a verdict, an external verdict, `resolve`,
    `hold`, `audit`, `debt`, `close`, or `land`. A
    reviewer may not run `debt`, `close`, or `land`. Recording a brief
    or a guard decision, `run correction`, changing review rounds and
    suspending budgets (`arc gates suspend`) require the lead role. `arc gates resume`
    is open to any role. An unset role is `lead`, with full access.
