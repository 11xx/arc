ASSERTED INTEGRATION AND CLOSED-CHANGE EVIDENCE
  `close --assert-integrated <rev> --target-before <base>` records the
  caller's base as asserted when it is an ancestor of the revision, regardless
  of the revision's parent count. A non-ancestor is refused without recording
  events. Without the flag, a merge head supplies its first parent; other
  heads record no base. A merge's first parent describes the prior target
  when that merge performed the integration. For a fast-forward onto a
  merge head, name the prior target with `--target-before`. On a bare
  repository whose target branch has no worktree in Git's inventory, guarded
  integration accepts an explicit bare checkout (`GIT_DIR` + `GIT_WORK_TREE`)
  whose `HEAD` is on the target branch with no tracked modifications; otherwise
  `begin` and `land` name that route alongside manual integration plus
  `close --assert-integrated`.

  A closed change is judged at the head its closure recorded, or at its
  newest patchset's when the closure recorded none. Head drift compares with
  the closure's source patchset when recorded, otherwise with the newest
  snapshot. Status names that patchset in `comparison_patchset` and reports
  `head_matches_comparison_patchset`; `head_matches_latest_patchset` remains
  a literal comparison with the newest snapshot. Show names the shipped
  patchset when the closure records one. `status`, `show`, and
  `check` read neither its branch nor its target, so deleting the branch or
  moving the target after closure leaves the head its verdict and gate
  evidence are read against where it was. A replay with `--at` to the
  closure or any later event judges the same head. Its gate and policy
  declarations are the target's at the revision the closure recorded as
  where the target stood, plus the gates its judged head adds, so a gate
  the target declares later is not owed and declarations the target breaks
  later do not fail its report. A closure that recorded no target revision
  (an abandoned or superseded change, a legacy closure, or an asserted
  fast-forward given no `--target-before`) reads the target's current
  declarations instead. The operator's own gate and policy files are read as
  they stand now.

  Gate evidence is open-only, so a check that finishes after its change
  integrated is no gate evidence. `verify <c> --attest --after-integration`
  with `--gate` or `--command`, `--result`, `--tested-revision`,
  `--execution-host`, and `--runner` retains it as a receipt instead. The
  tested revision's tree must equal the integrated commit's; a receipt for
  other content is refused, so none reads as verification of what shipped.
  It records the tested revision and tree, the integrated commit, the command
  and the gate's declared timeout, the result, host, runner, producer, and
  when it was recorded. `show` lists it under `Verification after
  integration`; `show --json` and `status --json` carry it in
  `post_integration_verifications` with `after_integration: true`; `explain`
  lists it as later knowledge, `declared` because arc ran nothing. It names
  the integrated commit as the integration recorded it, and views follow that
  through rewrite maps, so a withdrawal strands none. An earlier release's
  receipt recorded after a rewrite names the successor instead; if that map
  is withdrawn, the receipt is set aside until the map is recorded again. It
  changes no authorization basis, discharges no debt, and satisfies no gate.
  On an open change the form is refused, naming the ordinary attestation; plain
  `--attest` on an integrated change is refused, naming this form.

  The decision is one function of facts observed under the target and change
  locks: a plan naming the target revision, the approved head, the tree the
  merge must ship, and the basis to record, or a refusal. The merge runs from
  the plan and is confirmed against it. `land --dry-run --json` prints
  that plan, decided the same way, as `arc-integration-plan/1`. Handing it
  back with `land --expect-basis <file>` never changes the decision; it
  names what moved since: the approved head, the target revision, the gate
  or policy declarations, the approval, or provisional routing and
  prerequisites: in one line beside a refusal, or as a warning when the
  integration still proceeds. A gate's declaration in
  the basis carries `binds: "commit"` when it binds to a commit and omits the
  key when it binds to a tree, so a binding changed since the plan is a move.
  Both readings of readiness must have read the target revision the decision
  observes and, unless a contribution declaration hands the change to a
  receiver, the merge tree it observes. A disagreement there, or gate, policy
  or budget declarations differing from the basis, refuses with exit 1 and
  "integration target, merge tree, gate or policy configuration changed while
  preparing the merge; nothing was written; re-run once the worktree has
  settled", and writes nothing.

  When no checkout holds the target, `land` takes over the change's own
  checkout only if it still holds the change branch and is a non-symlink
  worktree arc created whose owner marker matches, a non-symlink slot checkout
  whose on-disk lease token and pool ownership registration still match this
  change, or the primary checkout moved in place by `begin --no-worktree` (in
  a bare repository, an explicit bare checkout). It checks the target out
  there, merges, and leaves the checkout on the target. The dry run says it
  would. Any other shape, including a linked worktree arc did not create or
  whose owner marker or slot lease registration is absent or mismatched, keeps
  the refusal naming the missing target checkout. Slot use and release follow
  `arc guide slots`.
