  `snapshot` and `land` refuse a patchset containing a commit whose raw
  author or committer address uses .invalid, .example, .test, .localhost,
  example.com, example.org or example.net, including subdomains. A snapshot
  base override cannot hide introduced commits. Integration, provisional
  preparation and multi-change landings check the recorded patchset that
  ships, the newest, over its `base..head` and the target's `..head`; earlier
  patchsets are not read. The refusal names the commit and explains how to
  re-author it with a real identity before taking a fresh snapshot; it is a
  history refusal, exit 1. Readiness reads the same: `check` and `status`
  list `reserved-identity` (check exits 21) with the refusal's own words, and
  the next step names the re-authoring and `arc snapshot`. A project's
  identity-health exception does not permit reserved commit addresses.

  `arc rebase` replays onto the target when the selected integration shape
  requires it. Where Git can, arc runs `git replay` in a temporary bare
  repository sharing the object store without project configuration (no hooks,
  merge drivers, or filters), moves the branch via compare-and-swap, and
  updates the worktree without discarding local edits. Replayed commits carry
  no signature regardless of repository config; use `arc history rewrite sign` to sign
  them. A clean replay retains the matching patchset's author coordinates, or
  completed bound-run attribution from before replay when no matching patchset
  exists (`arc guide debt-review`), keeping every contributor's model so the
  replaying session is not credited as implementer. Hooks, reflog entries,
  merge drivers, or `GIT_REFLOG_ACTION` cannot forge replay provenance.
  `--contributors` and `--solo` set the contributor list (carried members keep
  recorded coordinates; others use declared values). Without `git replay`, or
  on refusal/conflict, arc falls back to `git rebase`; approval carry follows
  `arc guide repair`. On conflict, the partial resolution stays in progress
  with conflicting files and next steps: resolve, `git rebase --continue`, then
  `arc snapshot --verify`. Over another actor's live claim, an unattributed
  rebase refuses before moving the branch, staying locked until recorded. Owed
  gates are named afterward (evaluation failure warns only). `--parent <change>`
  (with `--continue`/`--abort`) replays onto an open parent while keeping the
  target unchanged (`arc rebase --help`).

  `land --shape ff-only|no-ff` selects the local integration shape.
  Without a flag, operator defaults, target project defaults, user config,
  and built-in ff-only apply in that order. Resolution and history validation
  run under the target and change locks against the policy consumed by
  authorization, retaining the original flags. Each authorization reading
  validates its shape constraints, history and declared actor requirement;
  configuration disagreement refuses before merging. Destination declarations
  are pinned to the transition's observed revision; their actor requirement
  and agreement with the authorization readings are required for integration.
  Under ff-only, the observed target must be an ancestor of the
  approved head, or already contain it. A fast-forward updates the target
  ref only if it still equals the observed revision, then updates the index
  and checkout with Git read-tree. Inherited merge settings cannot alter the
  operation. A checkout update failure attempts a guarded ref rollback that
  refuses to overwrite a competing move. Failed transition checks report the
  ref, HEAD, index and checkout state for recovery, without a reset. This
  includes target checkout takeover and every failure after Git mutation.
  Fast-forwards changing initialized submodules refuse before takeover or
  ref advancement regardless of Git submodule ignore settings; use
  --shape no-ff or a manual integration with submodule updates. Recovery
  checkout restoration includes --recurse-submodules.
  Closure publication failure reports whether the exact event is published,
  absent, or unreadable. A published event requires durability recovery and
  inspection, not another integration; an unreadable ledger must be inspected
  before retrying. An absent event can be retried after ledger repair and
  checkout reconciliation.
  Divergence observed under the target and change locks exits 11 before debt
  is declared and names `arc rebase <change> --verify`. External Git does not
  honor arc locks: if it diverges after that observation but before the fresh
  decision, the refusal retains the declared debt, and records no integration.
  A replay without carried approval requires review or debt. Integration
  performs no automatic rebase under ff-only. With --into selecting another
  destination, arc rebase cannot select that destination: run git rebase
  <destination> in the change checkout, then arc snapshot <change> --verify
  and obtain fresh review or declared debt. `--shape no-ff` creates a merge
  commit with the observed target and approved head as its parents; branch
  merge options, merge.ff and squash defaults cannot change its shape.
  The selected destination supplies gate, actor, contribution and authorization
  policy declarations throughout preflight and execution. Destination names
  resolve through local branch refs; same-named tags do not select policy or
  history revisions.
  `--message` names that merge commit and requires a resolved no-ff shape.
  `--together` lands atomically (flag-only, never by count): `--into`,
  `--cleanup`, `--recover`/`--abandon`; exit 2 on bad flags or bare call.
  By default (`[trailers] auto = true`), fast-forward integration auto-stamps
  applicable missing projected role trailers (`Planned-by`, `Implemented-by`,
  `Reviewed-by`, `Orchestrated-by`) over `target..head` via a `role_additions`
  rewrite applied atomically with the target ref move (no-op when nothing is
  missing; respects `commit.gpgsign`; refuses commits reachable from another
  branch, tag, or stacked open change, naming `arc land --together` or `--no-trailers`,
  and moves only the source branch, target, and required `refs/arc/*` pins),
  while `--shape no-ff` appends applicable missing trailers directly onto the
  merge commit message without rewriting branch commits (omitting `Reviewed-by`
  when the merged tree differs from the approved tree). Pass `--no-trailers` or
  set `[trailers] auto = false` to skip auto-stamping. `--dry-run` (single and
  queued) previews which trailers would be stamped (as `auto_trailers` in
  `arc-integration-plan/1`) and enforces the same shared-history refusal
  without mutating Git state.

  Several changes, or `--tag`, make `land` a queue in dependency order.
  Dry-run prerequisites follow supersession successors through projected
  closures with the same missing-change and cycle safeguards as execution.
  Under ff-only it lands the stacked prefix and stops at the first member
  whose target is not an ancestor of its approved head. It never falls back
  to a merge commit. Under no-ff it can replay a branch whose target moved
  with conflicts. Both shapes can run gates that lack evidence for the tree
  to ship and stop at a red gate or missing verdict. The exit code is the
  stopped member's blocker; style or history refusals exit 1. The summary
  names landed revisions, the stopped member and reason, and members never
  attempted, including when style or history constraints refuse. `--dry-run` reports the
  plan without replaying, running gates, or integrating. With a resolved
  destination, known holds, review blockers and iteration stop projection
  before advancing the destination.
  Prerequisites planned earlier are treated as conditionally closed. Each
  member resolves style, history, approval, danger and provenance against its
  projected destination.
  A divergent merge or replay makes later destination ancestry, merged policy,
  style, history and authorization conditional; stale revisions cannot justify
  a refusal. Exact-patchset review vetoes stop projection even when the
  destination is unresolved. Review refusals name the next decision required
  from the local or external reviewer. Queue execution opens the landing store
  afresh for each member, so its append policy includes earlier landings.
  Invoking-store and destination actor requirements, known history, style,
  divergence and lifecycle constraints are checked before replay or gate
  preparation, and authorization is revalidated under the
  target and change locks. Future gates, replay and
  checkout guards remain conditional.
  `--into`, `--message`, and `--debt` are single-change options: each member
  lands into its recorded target, and a debt reason binds to one patchset.

  A merge runs where the target is checked out, and that checkout blocks it
  only where the merge could change or lose bytes there. Its tracked
  modifications refuse, staged or unstaged. Untracked or ignored paths the
  merge does not write are left in place and named in the report. A path the
  merge would write that already exists there without being tracked, ignored
  paths included, is refused by name.

  A head the target already contains, at its tip or behind it, has no merge
  to make: the guard still runs every check, closes the change at the target
  revision that already holds the head, and records that no merge was
  created. A successor behind such a change proceeds normally.

  A guarded integration records the shipped patchset and head, the target
  branch and its preceding revision, its shape (`fast-forward`, `merge`, or
  `already-contained`), and its authorization basis: the
  approving verdict and its provisional reason when present, an external
  approval when consumed, one passing verification event per required gate,
  each prerequisite's satisfying closure, the empty blocking-finding and hold
  vectors, the normalized gate and policy values consumed, and the danger
  determination. A debt declaration is recorded in the basis only when its
  waiver supplied the approval or let it stand. `land --dry-run` prints
  the basis it would record. Before merging, readiness is recomputed and the
  basis rebuilt; if readiness fails or the basis differs, nothing is written.
  A final-round change request ships with `reviewed_with_findings` in the
  basis. It names the request and the finding dispositions. The guarded
  closure derives the review debt in the same event. See `arc guide repair`.

  For asserted integration, closed-change judgment, open-only gate evidence,
  and target checkout takeover, see `arc guide change-replay`.
