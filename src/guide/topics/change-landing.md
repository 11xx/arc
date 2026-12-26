  Some changes must reach their target together or not at all. `arc metadata
  <a> --lands-with <b>` records that two open changes with one target land
  together; `--remove-lands-with <b> --reason <why>` withdraws it. Each is one
  repository event, written under the graph lock, so both ends see it at once.
  The relation is symmetric, and a component is every change it joins
  transitively. `status`, `show` and `check` list a change's component with
  each member's state.

  No integration path takes a member alone. `land`, a queue of `land
  a b` (its members are gated and moved one at a time), provisional
  integration, and `close --assert-integrated` refuse while another member is
  open, with blocker `lands-with` (exit 19) and the remedy `arc land --together` naming
  every open member. An integrated member satisfies its part. A member
  abandoned or superseded wedges the rest with the same blocker until the
  relation is withdrawn, and the remedy names that withdrawal.

  `arc land --together <change>... [--into T] [--debt <why>] [--no-trailers] [--dry-run [--json]]`
  (or `--cleanup`) installs several changes in one guarded transition, in
  dependency order: each after every member it is `blocked_by`, ties in the
  order given; a cycle refuses. Earlier members satisfy prerequisites, recorded
  as `landing <attempt>`. A member whose base is the revision before it (the
  target for the first, the previous member's landed head after) lands as it
  is; with `[trailers] auto = true`, each layer stamps applicable missing role
  trailers bottom-to-top while preserving trees and respecting `commit.gpgsign`
  (unless `--no-trailers`, `[trailers] auto = false`, or none are missing).
  When every member stands on the revision before it, it is a stack and nothing
  is replayed; otherwise it is composed by replaying each other member with
  `git replay`, as `arc rebase` does, after writing the intent. The composed
  head is pinned by `refs/arc/landing/<attempt>` until the target holds it or
  the attempt ends. Original and landed commits live in the intent alone; no
  `history-rewritten` event is written, so revision resolution never follows a
  trial commit. A replay conflict stops the attempt, closes nothing, and names
  the member and `arc rebase <member>` (exit 11).

  Name every open member of each component. Arc judges each member under
  the destination's policy at the starting revision. An active external
  refusal on an open member's recorded head blocks the plan even with
  `--debt` (exit 3). A member on its recorded parent keeps its own
  approval and incurs no replay debt.

  Without `--debt`, a dry run names the eligible local approval that would
  carry if the replay preserves the edit. Execution compares the original
  and landed edits using the identity test in `arc guide repair`. An
  identical edit carries the approval as `replayed-identical`. If the edit
  changes, Arc refuses (exit 3) even if Git found no conflict. The refusal
  lists up to three differing paths in byte order and counts the rest.
  Matching added and removed lines can still have a different position
  or context. The refusal identifies those paths when text hunks establish
  the match. A provisional or external approval alone cannot carry. If a
  member relies on final-round triage, rebase it and triage the new range
  before landing on a new parent.

  Explicit `--debt` selects `replayed-unread` for an approved replay onto
  a different parent even if the edit is identical. Completion records the
  approval, recorded base and landed parent (`arc guide debt-obligations`).
  For a member without approval, `--debt` follows `arc land --debt`,
  including an ineligible read's event, findings reason and qualifiers.
  With or without debt, landing requires integration
  authority. Each required gate must cover the combined head under its
  binding.

  A target that integrates with no-ff or receives contributions refuses, and
  `integration.history = squash` refuses more than one commit. `--dry-run`
  prints the plan, as `arc-landing-plan/1` with `--json`: the shape, the
  members and their pins (patchset, base, head, whether it is replayed and
  the approval selected for replay, brief digest, approval or debt basis,
  holds, findings, component, prerequisites, gates and budget constraints,
  policy, danger scope), the combined total, the components, and the gate
  union, each gate with its binding and the members requiring it. A dry run
  produces no composed head. Execution prepares an attempt before replay.

  `arc land --together --preview <change>... [--json]` computes the ordered trees in
  disposable Git storage. The same target, debt and trailer options apply.
  It checks replay identity and projects unsigned ancestry. It reports each
  plan, the before and after trees, gates still owed and the first failing
  member after the successful prefix. A conflict exits 11. A changed edit
  requiring debt exits 3. Neither prefix can land through preview. A changed
  pin invalidates the report. No gate, probe, checkout, signature, approval
  or attempt is produced. Preview cannot accompany dry run, recovery,
  abandonment or splitting. Execution always plans and checks afresh.
  Scratch lives under the sandbox cache or the user cache. Incomplete
  cleanup reports its location. Shallow or substituted history, custom
  Git drivers and checkout checks involving submodules can prevent an
  isolated comparison. Gate environments stay unobserved.
  Add `--diagnose GATE:TARGET:NAME --max-comparisons N` to compare supplied
  check evidence for whole components. See `arc land --help`.

  Across repositories, preview retains single-change integration preflight.
  It supports fast-forwards from the recorded base and refuses unsupported
  equivalence. The ordered tree vector cannot establish compatibility during
  or after sequential installs. A later install can fail after earlier ones
  succeeded. JSON uses `arc-composition-preview/1` for both forms.

  Both planning and execution refuse an empty required-gate union (exit 5),
  for a stack or a composed landing, before any attempt is prepared.

  The intent is written to `landing-intents/<attempt>.json` in the ledger
  directory, and a `landing-prepared` event names the attempt. Until it
  finishes, its members show `pending landing <attempt>` (blocker
  `landing-pending`, exit 20) and refuse every other terminal transition,
  naming `arc land --recover <attempt>`. The gates every member requires
  run once, with no ledger or change lock held, and their evidence carries
  `landing: <attempt>`. A stack runs the planned gate union at its top head,
  using the selected destination even when its recorded target differs;
  a gate two members declare differently, `binds` included, or one the top
  head does not declare the same way, refuses. A composed landing runs every member's
  gates at the composed head, recorded on its last member. They run in a
  checkout the attempt owns. Arc leases a slot when the repository declares
  `[slots]` and one is available. With no pool or an exhausted pool, gates
  run in a disposable worktree under the worktrees directory. On exhaustion
  Arc prints its path and warns of a cold build. Exhaustion requires every
  slot to be readable and leased or in use. An unreadable slot in a pool
  with no available slot makes Arc refuse with the slot table. Other lease
  errors also stop the attempt. Arc releases the slot or removes the
  disposable worktree once the gates have run. Reuse
  follows each gate's binding: a tree-bound pass by tree, a commit-bound
  pass only at the gated head's own commit. A failed gate abandons the
  attempt, closes nothing and drops the pin.

  Both landing forms fold the minimum gate budgets and total across every
  member's effective destination, head and operator obligations. Budget-only
  differences do not conflict in execution identity. The combined suite must
  satisfy the strictest total, even when each member's gate rows are green.
  Every gate in that suite counts once regardless of its requiring profile.
  `arc guide gates-together` defines batch scheduling and its total discount
  within one attempt; preparation, admission, replay and additional split
  attempts are outside that bound. Before authorization, every shared receipt
  is judged against every requiring member's budget. A budgeted gate refuses
  authorization if its selected receipt cannot be resolved on the top member.
  Missing run_ms or a
  budget refusal under `arc guide gates` names the member, gate, run time and budget, leaves
  the target unmoved and does not trigger splitting or an implicit retry.
  Effective budgets, totals and sources are pinned, confirmed and retained in
  each member's authorization.

  Commit takes replica authority, the target, the graph, each member's
  transition lock in change-ID order, then repository events, and reads
  everything pinned again; any difference refuses naming the field and
  abandons the attempt. The exact completion and its basis are saved
  (`authorized`), then one ref transaction moves the target from its old
  revision and creates `refs/arc/landing-applied/<attempt>`; the target
  checkout follows (`applied`); one `landing-completed` event is appended
  (`published`); the applied ref goes once cleanup is done. Each member's
  closure derives from that event: integrated via the landing, with
  `target_before` the revision the landing started from, which every
  declaration and policy reader keeps reading, and `range_base` and
  `integrated_commit` its own landed range in the installed history (for a
  replayed member, the commits it landed as), which `diff --integrated`,
  audits, `stats` and cost attribution read. The shared gate run is counted
  once, on the top member. Every reader of a closure sees a member closed
  by its landing: `doctor`, import admission, `accept` preflight, receipts
  after integration, and a cost `--footprint` of the lander. `--at` a point
  before the completion replays without it, so the member reads open. A
  member's export carries the completion that closed it; an attempt still
  pending is not exported.

  `--max-attempts N` (default 1, the first attempt included) bounds a
  landing's attempts. When a gate fails and more remain, arc splits it.
  Each must-land-together component contracts to one node over the
  members' `blocked_by`; a cycle among the nodes makes the landing
  unsplittable, and arc says so. The nodes' dependency order is cut into a
  prefix child and a suffix child. Each is a new attempt whose intent and
  `landing-prepared` event name its parent and its exact members, planned
  and gated afresh on the target as it then stands. The suffix runs only
  once every member of the prefix landed; otherwise it is reported
  blocked. A child whose gate fails splits the same way while the budget
  lasts. A failed attempt closes nothing, only the members of children
  that landed close, and arc reports every attempt with its parent,
  members and outcome. Finding every failing one of n components takes
  at most 2n-1 attempts. With a budget of 1, a failed landing names the
  option and that bound.

  `arc land --recover <attempt>` finishes an interrupted attempt. It
  publishes a saved `authorized` completion whose applied ref exists, after
  bringing a target checkout still at the old tree to the new one; it
  abandons an attempt whose applied ref is absent and whose target never
  moved; anything else it reports as movement arc did not authorize, and
  closes nothing. Run again, it changes nothing. `arc land --abandon
  <attempt> --reason <why>` abandons an attempt whose target arc did not
  move. Once the attempt is finished, either command removes its detached
  disposable worktree after the owning process exits. A checkout preserved
  for inspection after preparation changes source stays in place. Either
  command frees each slot leased to the attempt, leaving the checkout
  detached where it stands, and touches no other lease. A slot still in use
  or left dirty keeps its lease, and arc prints the `arc slots release` to
  run once it is resolved.

  For cross-repository `lands-with`, `<project>::<change>` landings, and
  commit correspondence, see `arc guide change-landing-cross-repo`.
