CROSS-REPOSITORY LANDINGS AND CORRESPONDENCE
  Cross-repository relations use `<project>::<change>`, resolving `<project>`
  through the workspace registry (honoring `ARC_SANDBOX`). `arc metadata
  <local> --lands-with <project>::<partner>` verifies both changes are open,
  locks both repositories in `repository_id` order, and writes symmetric
  `cross-repo-lands-with-declared` events (stamping store format 15 only on
  ledgers carrying cross-repo landing constraints). Naming the current
  repository with a prefix is refused. `--remove-lands-with
  <project>::<partner> --reason <why>` withdraws both sides when reachable,
  and still withdraws the local side by recorded project or `repository_id`
  when the partner repository is retired, unregistered, or unreachable.
  `status`, `check`, `land`, provisional integration, `close
  --assert-integrated`, and single-repo `land --together` evaluate cross-repo partners:
  an `integrated` partner satisfies the edge; an `open` partner blocks solo
  integration (exit 19) naming `arc land --together <local> <project>::<partner>`; an
  `abandoned`, `superseded`, `missing`, or unreachable partner fails closed
  (exit 19) naming `--remove-lands-with`.

  `arc land --together <local> <project>::<partner>...` coordinates 2+ repositories in
  two phases. Changes for each repository are grouped contiguously, and the
  set must close under all open same-repo and cross-repo `lands-with` edges.
  Phase 1 preflights every repository read-only (integration authority,
  openness, cleanliness, rebase/target readiness, gates, probes, and approval
  or `--debt`), ignoring only mutual cross-repo links inside the landing; any
  failure refuses with zero writes in any repository. `--dry-run [--json]`
  prints the ordered plan (`arc-multi-repo-landing-plan/1`) with no writes.
  Phase 2 integrates each repository in declared command order, bypassing
  only not-yet-landed cross-repo partners while earlier repositories become
  naturally `integrated`. If a later repository fails at install time, arc
  prints a partial-landing recovery report naming already-landed commits, the
  failing repository and reason, and recovery commands (`arc rebase` / `arc
  land`).

  A member exported alone carries every finished landing's events: a
  completion and the gate evidence it names reproduce the member's closure
  via the landing wherever it is imported, with its own range. Admitting a
  completion needs the capabilities `arc guide replicas` lists. Import
  refuses a completion naming a member at a patchset, or a source head, that
  the member's ledger there does not hold, naming the member and the
  patchset, and writes nothing: the change the bundle carries is checked
  against every completion naming it, and each other member already held
  against a completion the bundle brings. Both follow the same combined
  repository history, including admitted rewrites arriving with that completion; a
  signature-only successor needs no newer partner patchset. A member
  exported at a later patchset is imported before a partner whose bundle carries the
  completion. Gate evidence
  recorded at a composed head is pinned by
  `refs/arc/tree/<change>/landing-<commit>` until the member closes, so a
  failed attempt's evidence still names content both stores can hold; no
  rewrite map ever names a trial commit, on either side.

  A change whose commits reached its target as other commits that arc did
  not produce (a cherry-pick, a rebase elsewhere, or a squash merge) closes
  with `arc close <change> --assert-integrated <rev> --target-before <before>`
  plus `--derive-correspondence` (when commits match unambiguously by stable
  Git patch ids or tree equivalence) or `--correspondence <file>`. The file
  (`arc-correspondence/1`, shape in `arc close --help`) stands in for the
  asserted revision containing the source head, and for nothing else. It names
  the change, the closed patchset and its head, `<before>` and `<rev>`, each
  of which must match, and maps every commit of the patchset, oldest first, to
  commits in `<before>..<rev>`: one to one in commit order (`mode: "commit"`,
  the default) with equal stable Git patch ids or parent/result trees, or all
  to one non-merge landed commit matching the combined diff or tree of
  `base..head` (`mode: "squash"`). A merge or an empty commit has no ordinary
  patch identity and refuses. Each refusal names the commit and the rule it
  broke. The closure stays asserted, never via a landing, carries no gate
  evidence, and records the pairs, which `status`, `show`, `explain` and an
  export carry.
