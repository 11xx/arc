REVIEW AND REPAIR
  finding and review accept repeatable --forge-source OBS:GENERATION. Exact
  references must name a usable recorded observation and one of its generations;
  canonical observation event IDs and generation IDs remain immutable. Inline
  findings accept forge_sources as an array of OBS:GENERATION strings and
  inherit the review's sources. A local verdict retains the forge frontier
  present when recorded. Later observations expose drift without superseding
  or invalidating that verdict. A verdict without a recorded frontier has
  unknown drift. A received public review creates no local
  verdict; only an explicit local judgment does. Integration authority remains
  governed by local verdicts, findings and gates.
  Before a repair path is chosen, a finding carries the trigger and the wrong
  observable behavior, the violated contract and its source, the constraints
  a correction must preserve, and discriminating acceptance evidence in the
  existing finding or brief shape. Its probe must fail against the affected
  revision for the predicted reason; a structural finding carries the
  counterexample and the check that separates compliance.

  A stable, nontrivial finding goes to an executor, who owns the edit and may
  dispute the diagnosis, refuse ambiguous correctness, or show the probe
  passing before any fix. Where plausible fixes imply different contracts,
  name them and the observation that separates them.

  A bounded local repair needs governing instructions that allow it and a
  recorded reason its handoff would cost more; name the local scope and the
  handoff avoided, and let stricter instructions control.

  Record who authored a correction and who examined the behavior it produced:
  an author cannot independently assess their own correction, while a lead
  that did not author it can. Delegating the edit discharges no review; a
  further independent pass answers to policy, a request, or the cost of a
  wrong approval: an escalation, not the default.

  A round is bounded on purpose: its brief carries the findings that matter
  now, because the implementation's shape decides what the next review can
  see and a repair raises findings no earlier pass could name. What it leaves
  is recorded before it closes: as debt or a journal deferral.

  An executor arguing back is the point: a brief says a disputed finding is
  worth arguing, not complying with. The executor holds the code, and the
  best returns are a finding shown worse than stated, or a fix shown the
  weaker of two options: neither reachable by a reader who has not written
  the diff.

FINAL REVIEW ROUND
  Set `[review] rounds = N` in destination policy, use a plan policy block
  (a fenced `arc-policy` block containing `[review]` with `rounds = N`,
  `final_round_max_lines = N`, or both after the plan title), or pass
  `--review-rounds N` at `milestone start` or `begin`. N is positive. An
  explicit change value wins, then the plan captured by the reviewed
  patchset's brief, the matching local milestone default captured at opening,
  and the repository policy; imported openings and briefs require `Role::Waiver`
  to override destination policy. Without a declaration the ordinary review
  route applies for integration authorization (`reviewed_with_findings` stays
  opt-in), while `arc status` and `arc catchup` apply a built-in 2-round
  read-side routing loop brake (`routing_review_rounds = 2`) that hands open
  changes to `lead` after two distinct change-request patchsets rather than
  auto-dispatching another reviewer or implementer round. Override any cap
  for one change without editing config files via `arc begin --review-rounds
  <N|unlimited>` or mid-change via `arc rounds limit <change> <N|unlimited>
  [--reason TEXT]` (lead-only, requires `Role::Waiver` on import). A mid-change
  count adjusts both limits if an explicit count applies from opening, plan,
  milestone or repository policy. Otherwise it changes only routing.
  `unlimited` disables both limits. Arc counts distinct patchsets with
  eligible change requests. A later verdict can still supersede a request.

  At either the declared or built-in routing limit, a current change request
  goes to the lead for triage (`next_action = triage_round_limit`) with or
  without open blocking findings. This takes precedence over
  `triage_scope_growth` when both apply. Earlier prerequisites such as a
  missing snapshot keep their priority. `arc show` and `arc catchup` give
  the lead the next step. Triage leaves the verdict and blockers intact.

  `arc status CHANGE --get review_guards` shows both guards and their
  triggers. Supply each pending guard’s full token and the event ID of
  an `arc keep` rationale. Decide `round-limit` and `scope-growth` separately.
    arc rounds guard CHANGE scope-growth narrow-repair --basis TOKEN --rationale-event ID
  Also under `arc rounds`: limit, ladder, guard, external, finding, comment, reply, pass.

  Arc rechecks the token under lock. Changes to the opening, brief,
  reviewed or current snapshot, eligible refusals, verdict, findings,
  override or policy invalidate intent. Contested or incomplete evidence
  withholds the token. Only local decisions identify the current lead.
  Imported decisions and conflicts remain historical.
  Status, catchup, and show distinguish intent from later briefs,
  deferrals, overrides and reviews. A smaller diff cannot prove a repair.
  Decisions leave routing, findings, review credit, debt and permissions intact.

  Optional `[review] final_round_max_lines = N` (positive integer, no default,
  no new-file cap; layered minimum-wins across project and operator policy)
  caps changed lines in an unreviewed final-round fix range. It accepts the
  same four sources and precedence (`begin --final-round-max-lines N`, plan
  `arc-policy`, `milestone start --final-round-max-lines N`, destination
  policy) with the same lead-only CLI and `Role::Waiver` import rules.
  Undeclared projects are unaffected.

  At or beyond the declared final round, the current authoritative local
  change request must meet the review policy and name at least one blocking
  finding on its patchset.
  Every blocker must be resolved or validly deferred. A newer snapshot
  must keep the same base and brief and add only single-parent commits
  recorded as fixes for blocking findings. The merge must preserve every
  path edited by the latest patchset. Arc recomputes the
  unreviewed fix range (`reviewed.head..latest.head`) directly from Git
  (`--no-renames`, never from recorded footprints) and disqualifies
  `reviewed_with_findings` if the fix range cannot be diffed, touches any
  brief-excluded path (`unaffected` or `deferred` under any `siblings` mode,
  honoring waiver-guarded exclusion persistence across briefs), touches any
  newly entered declared `[danger]` path absent from the reviewed patchset's own
  diff (`merge_base(reviewed.base, reviewed.head)..reviewed.head`), or exceeds
  an effective `final_round_max_lines` limit (`insertions + deletions` from
  `git diff --numstat --no-renames`; binary files contribute 0 lines and remain
  guarded by brief exclusions and `[danger]`, failing closed on Git error). When
  disqualified, the `review-round-limit` advisory names the disqualifying paths
  or line count and limit and both exits: revert or shrink the edit or defer
  the finding to a live home, or take an ordinary review pass. At or past the
  declared round limit, `arc status` reports `review_rounds_completed` (and
  `next_action = triage_round_limit` when disqualified without another blocker)
  and `arc catchup` suppresses `needs-review` once `reviewed_with_findings` is
  integrate-ready or routes remaining `needs-review` and `changes-requested`
  rows to `lead` rather than `reviewer` or `implementer`. A contested judgment
  or any other integration blocker still requires action. The request
  retains its verdict. Integration on the `reviewed_with_findings` basis
  records the review and triage and derives `findings-deferred` debt even
  when every blocker was resolved. The external refusal rules below apply
  to both the reviewed and repaired revisions.

  The lead records a deferral with `arc resolve --status deferred --to HOME`.
  HOME names an available `[project::]series:item`, a hot open todo or
  feature request, or another open change. Deferral is an explicit release
  of a blocker and requires waiver authority on import. A review or receipt
  can tag a finding `data-safety`, covering loss, leaks and the wrong
  principal (`arc rounds finding --tag data-safety` or `tags: ["data-safety"]`).
  The lead must also pass `--override-data-safety REASON` to defer it.
  Arc records the reason beside the home. `check`, `status`, and `catchup`
  show the handoff. A later disposition can record the follow-up
  after integration without changing the recorded shipping disposition.
  Run-end deferrals can also name work outside change findings.

  Commit-bound resolutions (`resolve --status resolved --commit`) use one
  survival check across `status`, `check`, `show`, and `findings` (text, JSON,
  and SARIF). A cited commit survives across `git rebase` and `arc rebase` when
  it is an ancestor of head or matches a non-merge commit in `base..head` by
  exact Git patch-id and its fix still holds at head. Later edits are tracked
  at the fixing site: restoring the old text or file state reopens the finding
  and names the reverting commit; an ambiguous rewrite reopens it as unverified
  and names the rewriting commit; a dropped or altered patch reopens it as not
  in head. Git evidence describes content; a behavioral claim needs its own
  check.

  For scope-drift telemetry, identical replay, external refusals, and
  read-only review receipts, see `arc guide repair-receipts`.
