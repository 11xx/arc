SCHEMAS
  Every structured surface carries a `schema` string `<name>/<n>`. A shape
  change takes one new version per release, counted from the last release:
  adding a field as much as removing, renaming, or redefining one. A surface
  already bumped for the unreleased version keeps that number for further
  shape changes. A commitment is a shape callers outside arc read, and its
  version is a promise. An internal shape is arc's own on-disk bookkeeping;
  parsing one means tracking arc's implementation.

  An input format, stored or supplied, is versioned from the reader's side:
  its version marks what a reader must accept, so a new optional field that
  leaves every older file valid keeps the version, and removing a field or
  making one required takes the next. `journal-events/2` and
  `arc-trailer-edits/1` are two.

  Commitments, derived views:
    `arc-forge-view/1` arc forge show --json; forge reconstruction
    `arc-state/3` arc show --json
    `arc-trailers/1` arc trailers --json
    `arc-roles/1` arc roles --show --json
    `arc-status/27` arc status (review_guards, see repair)
    `arc-debt-list/1` arc list --debt --json
    `arc-audit-packet/1` arc list --debt --packet
    `arc-check/4` arc check --json
    `arc-inbox/11` arc catchup --json
    `arc-catchup/12` arc catchup --json; git_health, opt. t3_delegates;
      `worktrees.changes[]` opt. `dirty_files`, `untracked_files`
    `arc-journal-catchup/9` arc catchup --journal --json
    `arc-resume/8` arc catchup <change> --json
    `arc-startup/1` + `arc-observation/1` arc catchup --startup --json
    `arc-explain/2` arc explain --json
    `arc-watch/1` arc watch --json, stdin of arc watch --exec
    `arc-event/1` arc events --id <ID>
    `arc-ledger-status/1` arc ledger status --json
    `arc-config/1` arc config
    `arc-accept/1` arc replica accept --json
    `arc-export/1` arc replica bundle export --json
    `arc-import/1` arc replica bundle import --json
    `arc-integration-plan/1` arc land --dry-run --json
    `arc-landing-plan/1` arc land --together --dry-run --json
    `arc-composition-preview/1` arc land --together --preview --json
    `arc-composition-diagnosis/1` arc land --together --preview --diagnose --json
    `arc-multi-repo-landing-plan/1` arc land --together <local> <proj>::<chg> --dry-run --json
    `arc-verify-preview/1` arc verify --dry-run --json
    `arc-check-timings/1` optional gate timings file; guide gate-costs
    `arc-gate-delta/1` gate selector stdin
    `arc-gate-selection/1` gate selector stdout
    `arc-provisional-transition/2` arc land --provisional --json
    `arc-brief/2` arc brief --json
    `arc-journal-artifact/3` arc journal show --json
    `arc-journal-entry/1` arc journal show <entry address> --json
    `arc-journal-open/1` arc journal open --json
    `arc-feedback/1` arc feedback <project> --json
    `arc-feedback-list/1` arc feedback <project> --list --json
    `arc-journal-pins/1` arc journal pins --json
    `arc-journal-workbenches/1` arc journal workbench list --json
    `arc-journal-workbench-show/1` arc journal workbench show --json
    `arc-journal-render/1` arc journal render --json
    `arc-journal-inventory/6` arc journal list --inventory --json
    `arc-rescue/5` arc catchup --session --json (opt. `t3_delegates`)
    `arc-review/5` arc review --json
    `arc-receipt-result/1` arc review|audit --receipt --json (optional item `dropped_causes`, `warnings`)
    `arc-findings/3` arc findings --format json
    `arc-blocker-status/1` arc is-blocked --json
    `arc-metadata/1` arc metadata --json
    `arc-chain/5` arc chain --json
    `arc-candidate/1` arc candidate show|list --json
    `arc-gates/1` arc gates --json
    `arc-gate-admission/1` arc gates admission [cancel] --json
    `arc-gate-paths/1` arc gates paths --json
    `arc-gate-comparison/1` arc gates compare --json
    `arc-gate-pair/1` arc gates pair --json
    `arc-checks/1`  private runner manifest
    `arc-workspace-gates/1`          arc workspace gates --json
    `arc-stats/2`                    arc stats --json (optional `window` with `--since`/`--until`)
    `arc-stats-by-model/2`           arc stats --by-model --json (optional `window` with `--since`/`--until`)
    `arc-stats-reviews/1`            arc stats --reviews --json (lexical `(reviewer, author)` pairs + subtotals, `window`)
    `arc-stats-provenance/1`         arc stats --provenance --json
    `arc-stats-round-trip/1`         arc stats --round-trip --json
    `arc-cost/1`                     arc run cost show --json
    `arc-cost-commit/1`              arc run cost show --commit --json
    `arc-changelog/1`                arc changelog --json
    `arc-changelog-render-request/1` stdin of a command changelog renderer
    `arc-forks/3`                    arc fork list --json
    `arc-run-list/1`                 arc run list --json (operator_corrections, rules-runs)
    `arc-doctor/6`                   arc doctor --json
    `arc-slots/1`                    arc slots status --json
    `arc-perf/1`                     ARC_TRACE=1, one line on stderr at exit
    `arc-workspace/2`                arc workspace list|inbox --json
    `arc-workspace-backlog/19` arc workspace backlog --json
    `arc-workspace-report/3`         arc workspace report|watch; projects[].git_health; optional library, progress, milestones
    `arc-workspace-inventory/2` arc workspace inventory --json
    `arc-workspace-reconcile/1` arc workspace reconcile --here --json
    `arc-workspace-pins/1` arc workspace pins --json
    `arc-coordination/1`             arc coordinate --json
    `arc-overlap/1`  coordinate --overlap --json
    `arc-progress/1`         arc progress --json
    `arc-milestone/1`        arc milestone --json
    `arc-settlement/1`       arc progress, arc milestone --settlement --json
    `arc-workspace-progress/1`       arc workspace progress --json
    `arc-workspace-milestones/1`     arc workspace milestones --json
    `arc-workspace-retirement/1`     arc workspace retire|restore --json
    `arc-writability/1`              arc config --check-writable --json
    `arc-sandbox-clone/2`            arc sandbox clone --json
    `arc-sandbox-diff/2`             arc sandbox diff --json
    `arc-replica-id/1`               arc replica id --json
    `arc-replica/2`                  arc replica status --json
    `arc-journal-questions/4`        arc journal questions --json; optional handle/slot/status/answer/suggestion_summary/waited_by
    `journal-discussion/5`           arc journal discussion --json; convergence & decision_basis
    `journal-source/2`               arc journal source --json
    `arc-journal-disposition/1` arc journal consume --disposition
    `arc-journal-filed/1` arc journal list --filed --json
    `arc-journal-reconcile/1`        arc journal reconcile --json
    `arc-journal-latest/1` arc journal show --latest --json
    `arc-journal-scaffolds/2` arc journal scaffolds --json
    `arc-checkpoint/1`               arc checkpoint show --json
    `arc-checkpoint-list/1`          arc checkpoint list --json

  Commitments, files:
    `arc-bundle/6` arc replica bundle export/import
    `arc-bundle-objects/1` arc replica bundle export --objects-json
    `arc-custody-bundle/1` arc replica bundle export/import --custody-dir
    `arc-forge-delivery/1`           arc message --delivery-file
    `arc-disclosure/1`               arc context declare --disclosure-file
    `arc-forge-observation/1`        arc forge observe --file; arc forge ingest
    `arc-forge-receipt/1`            arc forge observe|ingest|link|checks|pr-state --json
    `arc-review-receipt/1`           arc receipt template; arc review|audit --receipt
    `arc-received-evidence/1`        arc candidate register --evidence-file
    `arc-replica-bundle/3`           arc replica export / import
    `arc-replica-event/3`            one event inside an arc-replica-bundle
    `arc-journal-bundle/2` arc journal export / import
    `journal-events/2`               events.jsonl, streamed by arc journal events
    `arc-workspace-feed/1`           <ai-home>/arc/feed/events.jsonl (arc guide workspace)
    `arc-journal-spool/2`            .arc/outbox/<ts>-<kind>-<topic>.json
    `arc-work-intent/1`  coordinate --help
    `arc-trailer-edits/1`            arc history rewrite trailers --edits
    `arc-workspace-watch-request/1`  arc workspace watch, one per stdin line
    `arc-correspondence/1`           arc close --correspondence
    `arc-review-ladder/1`            .arc/review-ladder.toml; rounds ladder import|show --json
    `arc-gate-trailers/1`            Witness: and Change-size: commit trailers (arc guide contributions)

  `arc run cost evidence` writes `tapes-attribution-evidence/1`, a format tapes
  owns and versions; this rule counts the shapes arc defines, so that file
  takes no arc schema string.

  Imports also accept `arc-bundle/5`, `arc-replica-bundle/2` and
  `arc-journal-bundle/1`. Absent model provenance stays absent.
  Ledger events and `arc-state/3` may carry `recorder_model`.

  Optional fields in `journal-events/2` preserve older inputs:
  - `note` or `handoff-linked`: `handoff_link` (see ending).
  - `pinned` `guide`; `consumed` `promoted_to_global`; `reopened` `reopens`;
    `parked` `park_id`; `unparked` `unparks`; `position` `accepts`,
    `accepts_revision`; `note`/`consumed` `decision_basis`.
  - `note`/`evidence` `feedback_key`, `feedback_route`; `evidence` `relation`,
    `relation_scope`, `evidence_payload_digest`, `digest`.
  - Writes/appends `attachments` (`path`, `sha256`, `media_type`, `bytes`),
    carried in `arc-journal-bundle/2` and `arc-journal-spool/2`.

  `journal-events/2` omits unestablished harness or session keys.
  Owned claim and lane events need complete identities. An incomplete
  event is unsupported and cannot change ownership. Other kinds include
  `evidence`, `reopened`, `parked`, `unparked`, `relocated`, `redacted`,
  `pinned`, `unpinned` and `published`. The `workbench-opened`, `-adopted`, `-linked`, `-closed`,
  `-archived` and `-unarchived` events name a workbench without a `file`.
  Readers also accept `journal-events/1` with both keys. Either key set
  to `unknown` reads as absent. Journal bundles and spools (including
  `arc-journal-spool/1`) carry either event version. Readers skip unknown
  events. `journal doctor` reports `unknown-jsonl-event`. Import withholds
  affected artifacts and their dependents but admits unrelated known ones.

  Private successor preparation uses complete Markdown at
  `.transitions/<successor>`, retained until source retirement. These files
  are recovery evidence, separate from versioned journal events.

  `debt-importance-declared` is an optional append-only change event that
  stamps no store format and authorizes nothing. Import requires `debt-input`
  or `waiver` authority and a matching earlier debt in the change's combined
  history, including local events and completed landings. Derived `debt.importance`
  objects (`rank`, `source`, optional `declared` and `danger`) appear on
  `arc-state/3` (with `debt_importance_history`), `arc-status/27`, `arc-check/4`
  (`debt_importance`), and `arc-explain/2`; flat importance fields and count
  splits appear on `arc-inbox/11`, `arc-catchup/12`, `arc-workspace-backlog/19`,
  `arc-workspace-report/3`, and `arc-integration-plan/1` (`debt.importance`).

  Each `debt-owed` row of `arc-inbox/11` carries the `arc-status/27` `debt`
  object (`importance`, optional `production`); same in `arc-catchup/12`,
  `arc-workspace/2` and `arc-workspace-backlog/19`. Flat `debt_*` fields stay.

  `role-correction-recorded` and `role-correction-withdrawn` are optional
  post-integration events (`Facts`, no store format bump, no authority);
  `arc-state/3`, `arc-trailers/1`, and `arc-roles/1` project them alongside
  immutable `contribution_roles`.

  `change-opened` carries opt. `branch_created` (`arc-state/3`);
  `change-opened`/`change-checkout-bound` carry opt. `checkout_host`
  (`arc-state/3`, `arc-status/27`; provenance only).
  `danger` on `arc-status/27` and `arc-check/4` carries optional
  `opening_range` and `effective_range` when `effective_base != state.base`
  (`arc guide debt-policy`).

  For internal format versions and optional view/event field details,
  see `arc guide schemas-internal`.
