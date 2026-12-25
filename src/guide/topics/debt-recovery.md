  Coming back to owed work:

    arc catchup                     debt-owed bucket, including closed changes
    arc catchup                     summarize overlap with open changes
    arc catchup --all               expand the overlaps shown (see catchup --help)
    arc list --debt                 owed reviews in inbox order
    arc list --debt --packet        export the filtered queue for audit
    arc list --debt                 change IDs alone, for scripting
                                    (--importance <rank>... or
                                     --min-importance <rank> narrows by rank)
    arc list --provisional          approvals still owed corroboration
                                    (query filters on flags alone; the acting
                                     identity never narrows a read, so --debt
                                     lists every harness's obligations)
    arc diff <change> --integrated  the exact range that landed, for an audit
    arc audit <change> --verdict <v>          record a post-integration review
    arc findings <change> --audit             what an audit raised

  Use `arc list --help` for the filters. For example,

    arc list --debt --min-importance high --kind nothing-read --json
    arc list --debt --production-session <id> --author <model> --packet

  Each filter applies to the change. A planner's session can select work by
  another author. Session evidence includes the shipped patchset's retained
  executors and the bound plan's planners. Author models come from ledger
  implementers, never commit trailers. A role coordinate alone establishes
  no session. JSON `items` carry the effective kind, recorded debt facts and
  the session and model sets used for selection under `origins`. Changes
  whose missing coordinates leave a filter undecided appear by ID only in
  `unresolved` (stderr in text), outside the selected batch.

  A packet adds each integration's base, head, base..head range, diff
  footprint and shipped patchset's bound brief (null when unbound). A
  missing integration base or shipped patchset, unreadable diff or dangling
  brief reference refuses the export. The packet's `receipt` holds an
  `arc-review-receipt/1` in the same order, null for an empty selection.
  Its `issued_at` is the newest selected change event or integration
  closure time, keeping identical histories reproducible. Extract `receipt`,
  fill it as in `arc receipt --help`, then submit that object with
  `arc audit --receipt <file>`.
  Export records nothing and confers no review authority.

  A debt stands in one of three states, and every view that shows it reads
  the same one. `declared`: the change has not integrated, so nothing is owed
  yet and no review has answered it. `owed`: the change integrated and no
  eligible review has answered it. `discharged`: one has, and the debt names
  it. `arc show` and `arc explain` print the state in words (`Declared, not
  yet integrated`, `Owed`, `Owed (discharged)`); `arc status --json` and
  `arc chain --review --json` carry it as `debt_standing`, and every JSON
  view of the debt itself as `debt.standing`. `debt_outstanding`, the
  debt queues and the waiver keep their meaning: true, listed and binding
  only for `owed`, which is why a declared debt is absent from `arc catchup`,
  `arc list --debt` and the workspace backlog.

  When a guarded integration records an independent approval of the
  shipped patchset as its authorization, a waiver bound to an earlier
  patchset stays in the event history and creates no shipped obligation.
  The approval must have receiver review authority and satisfy applicable
  clearance. When retired this way, the projection carries no
  current debt: `debt` is omitted from `arc show --json` and `arc status
  --json` (along with `debt_standing` on `status --json` and `chain
  --review --json`), `debt_outstanding` is `false`, and the change is
  absent from `arc list --debt`, `arc catchup`, and the
  workspace debt queues. A waiver used to authorize integration remains an
  obligation of the shipped patchset, with its declared extent.

  Declare the auditor even after `eval "$(arc env)"`. See `arc audit --help`
  for represented reviewers, receipts and `--record-undischarged`.

  An independent read of the revision that shipped, recorded after the debt
  was declared, that approves it or requests changes discharges it: whether
  it came from `arc review` before the merge or `arc audit` after. The debt
  records that no such read existed, not that one command must supply it. A
  `changes-requested` read is that review; its findings carry what remains.
  A `comment-only` read judged nothing: it is kept as a read and the debt
  stays owed. Clearance follows `arc guide debt-clearance`. Without assessed
  policy, actor and model authorship decide independence. `arc audit` prints `debt
  discharged` only when its own read discharged the debt, and otherwise what
  the debt still owes and why this read leaves it owed.
  A debt that carries no production record still has its shipped patchset's
  recorded authorship to compare against, so a legacy obligation discharges as
  it did before production summaries existed. An integrated closure that
  recorded no source patchset recovers it from the ledger: the patchset whose
  head is its integrated commit, else the latest one recorded before the
  closure. Only a range with no patchset at all has nothing to compare: its
  read is recorded, and declared trailers alone neither discharge nor refuse
  it.

  Under `review_clearance = "assessed"` (`arc guide debt-clearance`) only a
  clearing read discharges a debt of any kind. Every other read since the
  declaration is a findings read: its verdict and findings stand, the debt
  stays owed, and `arc status`, `arc show` and `arc check` list it beside the
  obligation as `debt.findings_reads`, with kind `findings`, its reason and
  remedy. Ladder reasons name family, floor, lower effort or missing evidence. A
  `comment-only` read remains a read that judged nothing.

  Coverage is judged last: a read that every rule above lets discharge the
  debt discharges it only when its extent covers the obligation's (`arc
  guide debt-obligations`). Otherwise it is partial coverage: the debt stays
  owed, and `arc status`, `arc show` and `arc check` list the read beside the
  obligation as `debt.partial_coverage` (`debt_partial_coverage` in `arc
  check --json`), with kind `partial`, its extent, the reason
  (`read-extent-not-established`, `obligation-extent-not-established`,
  `domain-mismatch`, `base-mismatch`, `revision-mismatch`, `scoped-read`,
  `entries-excluded`, `entries-missing`) and the obligation paths it leaves
  unread. A discharged debt says how in `debt.discharge_extent`: `covered`,
  or `not-established` where neither side named an extent. A
  `changes-requested` read within its extent discharges as any read does;
  its findings carry what remains. A verdict records no extent, so only an
  audit discharges an obligation that names one.

  An audit is a separate event from the verdict that shipped, so attaching one
  never rewrites what shipped with what review. An approving audit must come
  from an identity the ledger does not credit with authorship: otherwise the
  obligation would discharge itself: though anyone may audit into
  `changes-requested`, since raising problems needs no independence. Planning
  and orchestrating are recorded as the auditor's held roles and never refuse;
  integrating somebody else's work is not contributing to it. An auditor is
  compared with the authors, planners and orchestrators under the model its
  audit records and, where its session store observed another, the observed
  model too: either matching refuses, warns, holds the role or leaves the
  debt owed, and the message names the model that matched.

  A review finding the change shipped unresolved, whether open, still-open,
  disputed, or contested, stays that way in what shipped. `arc resolve` on
  the integrated change records its later disposition, such as `resolved
  --commit <fix>`, `obsolete`, or `accepted-risk`, beside that state, and
  readers show both: how it shipped, and how it stood after integration;
  `explain` lists the disposition as later knowledge. A finding resolved,
  accepted-risk, or obsolete in the receiver's eligible disposition graph at
  integration takes none. Replay preserves recorded dispositions and
  references regardless of receiver trust; release permission is assessed in
  the receiver's projection.
  Such a disposition is not a verdict and discharges no debt.

  `arc findings --format sarif` reports every unresolved finding, review or
  audit. A finding leaves it only when its applicable history has a single
  resolved, accepted-risk, or obsolete tip; that history is the later
  dispositions when there are any, otherwise the finding's own.

  Where `forbid_self_approval` is off and identity rules allow recording,
  an author can record an approval of their work. Both `arc review` and
  `arc audit` name the recorded reviewer, which patchset they wrote and
  whether arc assumed their identity. Such a verdict leaves an
  independent-review debt owed. A read under a model the ledger credits as
  implementer, recorded or observed, leaves the debt owed at any effort,
  regardless of `forbid_self_approval`, unless the tie-break election in
  `arc guide debt-review` applies. Where the ledger records no model for the implementer,
  the read is judged by the actor, session and harness it records; commit
  trailers are declared text and never supply the missing model.
  That policy governs approval authority, not independent coverage.

IMPORTANCE
  Deficit kind measures how much review coverage is missing; importance
  measures how urgent or risky what shipped is to drain. The two axes are
  strictly orthogonal:

    critical    highest-risk or urgent obligation; drained first
    high        elevated risk or blast radius; default for `[danger]` paths
                and floor for `--dangerous` changes
    normal      ordinary obligation (default when undeclared without danger)
    low         low-risk or routine work; still owed until discharged

  Importance never discharges, weakens, or excuses a review obligation, never
  overwrites `missing`, and never alters integration authorization or
  `--expect-basis`. A `low` debt remains `owed` until an eligible read
  discharges it.

  Rank an obligation at declaration, at integration, or afterwards without
  rewriting commits or altering patchset bindings:

    arc debt <change> --reason <why> --importance <rank> [--note <why>]
    arc debt <change> --importance <rank> [--note <why>]
    arc land <change> --debt <why> --importance <rank>

  Ranking writes an append-only `debt-importance-declared` event naming the
  in-force debt event as provenance (`against`). The latest rank attaches to
  the change and carries forward across later debt re-declarations on newer
  patchsets so re-declaring never silently downgrades a rank. Repeating the
  same rank, note, and declarer is idempotent and writes nothing. Ranking a
  change with no debt in force (none declared, retired waiver, or already
  discharged) refuses without writing.

  DANGER DEFAULT AND FLOOR. Derived on every read from ledger facts alone
  (never written as an event): a change integrated touching a project-declared
  `[danger]` path (`declared-path`) defaults undeclared debt to `high`
  (`source: danger`) and yields to an explicit declaration (`low`, `normal`,
  `high`, or `critical`, `source: declared`) while keeping `danger` provenance
  in JSON and text (`danger default high: ...`). A change opened `--dangerous`
  (`escalated`) holds a hard `high` floor: declaring `low` or `normal` records
  the declaration and note verbatim while effective rank stays `high`
  (`source: danger`), and declaring `critical` raises it above the floor
  (`source: declared`). Undeclared (`not-declared`), untouched, and
  undetermined danger scopes do not raise the rank. Neither rule alters the
  underlying audit obligation or integration authorization. On bundle import,
  `debt-importance-declared` requires `debt-input` or `waiver` authority.

  QUEUES AND FILTERING. `arc list --debt`, `arc catchup`,
  `arc workspace backlog` and `arc workspace report` share one queue order.
  Sort by effective importance
  (`critical`..`low`), then deficit kind (`nothing-read`..`findings-deferred`),
  then `below-floor` reads within `ineligible-review`, then oldest declaration
  first, then `change_id`. Project breaks any remaining ties in the report.
  Narrow `arc list --debt` with repeatable
  `--importance <rank>` or `--min-importance <rank>`. `arc show`, `arc
  status`, `arc check`, `arc explain`, and JSON views expose effective `rank`,
  `source` (`declared`, `danger`, `default`), `declared`, `danger`, and
  `debt_importance_history` (on `arc show --json`).
