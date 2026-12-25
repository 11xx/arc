GATE EVENT SELECTION, PATH FILTERS AND SELECTORS
  `arc verify --all --event integration|publication` selects the event's
  gates. Evidence identifies its event, tree, command and environment;
  a publication pass does not satisfy an integration requirement.
  Historical verification evidence with no recorded event is integration
  evidence. An omitted event on a gate declaration applies to both events.
  `arc publication --target <branch> --profile <profile>` runs the complete
  publication tier at that branch's head. Fresh and cached publication receipts
  must satisfy current budgets; publication-only gates are outside the
  integration total. --skip-green keeps the newest structurally matching
  receipt and its command timing, refusing a budget failure without executing
  it again. Publication confirms effective budgets, total rules and sources
  after checking the content. Repository budgets come from a recorded integration
  destination or the associated open change's destination, plus the publication
  tree's additions and tightenings and current operator policy. --change selects
  the open change owning the publication branch; otherwise a unique matching
  change is inferred. Without a recorded destination or associated change,
  repository budget authority is unavailable; operator-only budgets still bind.
  Push and release tooling can use
  `--revision <full-commit-id>` to require the exact revision queued by the
  caller and use its exit status as a local guard. Arc makes no network
  request and installs no hook implicitly. A failed publication names the integrations since the
  most recent successful publication pass.

  `[selection] inert = ["**/*.md"]` declares paths that affect no gate.
  Patterns use `policy::glob_match`, as path policy does: `*` stays within a
  segment, `**` crosses segments, `**/` includes zero directories, and a
  trailing `/` includes everything beneath that directory. Patterns are
  case-sensitive and match repository-relative paths.

  A path affects gates whose `paths` match it. Inert paths affect none. A path
  no explicit gate pattern names affects every gate. Dangerous policy paths
  affect every gate, including those beneath inert exclusions. A gate without
  paths is affected by every non-inert path. Renames check both old and new
  paths. The inventory includes gates from every profile and event.

  Integration selection needs an earlier pass in the same change, with the
  same declaration and environment. Project adoption of base passes permits
  cross-change reuse under `arc guide base-passes`. Commit-bound gates do not select
  across trees. Arc emits `arc-gate-selection/1` as selector `arc:paths` when
  paths prove the gate unaffected. It asks a declared script only when the
  gate remains affected; unnamed and dangerous paths cannot be cleared by a
  script while path selection is declared. An uncertain delta runs the gate.
  An unreadable danger declaration affects every path; inspection remains
  available when append policy cannot be parsed.

  Paths and inert exclusions participate in evidence identity. The complete
  coverage map and dangerous patterns also participate because they determine
  unnamed-path fallback. Coverage and confinement require fresh identity;
  legacy evidence answers only unconfined, unscoped declarations. Target
  coverage stays in force until an edited declaration lands, as with selector
  changes. Project and operator inert lists combine; differing paths for the
  same gate conflict. Scoped run receipts retain identity, and delta receipts
  retain the acknowledged request, answer and its digest for replay.

  A gate's `selector` reads `arc-gate-delta/1` JSON: `source_tree`,
  `target_tree`, `paths` and `gates`. Its `arc-gate-selection/1` answer
  includes `complete: true`, `request` equal to the complete input object,
  and `gates` naming affected checks. A successful stdin write does not prove
  consumption. Missing, failed, malformed, incomplete, unknown or mismatched
  answers run the required checks. Selection applies to integration;
  publication checks every required gate on a changed tree. Reuse receipts
  retain the passing source tree, target tree, selector and declarations;
  they grant no result to another event or environment.
