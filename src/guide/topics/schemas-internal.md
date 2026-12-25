SCHEMAS (INTERNAL AND OPTIONAL FIELDS)
  Read views with `review_context` carry target revisions and author
  coordinates computed at projection time. Verdict and audit entries may carry
  `tiebreak_reviewer`, the dated policy entry elected when the read was recorded,
  and `tiebreak_target`, the destination whose policy elected it. An absent
  entry or destination grants no exception. Store format 7 accepts this optional read
  metadata alongside records without it. Verdict and audit entries also carry
  optional `basis_time`, `basis_source` (`session-reply`, `declared` or
  `recorded`) and `basis_version`, preserved in bundles and replica events.
  `basis_version` names the recorder's applicable version; `review_context`
  judgments name the receiver's version at that time. An absent basis time
  is legacy evidence, inferred from `created_at`. Receipt items accept optional
  RFC 3339 `judged_at`; its bounds and reply precedence are defined by
  `arc guide debt-clearance`. These optional input fields leave older records
  valid under store format 7.

  Each change or repository event carries optional `invocation_id` (`inv-`
  and a lowercase ULID, one per arc process), `invocation_elapsed_ms` (how
  long that process had run when it issued the event's identity) and
  `invocation_gated_ms` (the gate and preparation time it had recorded by
  then), written together when the identity is issued and never on import,
  replay or republishing. They stamp no store format: events with or
  without them are valid, an older reader ignores them, and export and
  import keep them as recorded. `arc guide gate-costs` reads them.

  Each `patchset-added` event may carry an optional `footprint` object
  (`files`, `insertions`, `deletions`, `paths`) derived from the patchset's
  own `merge_base(base, head)..head` diff at recording time for advisory
  scope-drift telemetry (`arc guide repair`). It stamps no store format, is
  ignored by older readers, and is preserved verbatim through export, import,
  and replay. Derived `scope_drift` objects appear on `arc-state/3`,
  `arc-status/27`, and `arc-review/5`; `arc-catchup/12` and `arc-inbox/11`
  carry derived `scope_expanded` on open-change rows; `arc-stats/2` carries
  retrospective post-review expansion fields (`first_reviewed_lines`,
  `final_lines`, `post_review_growth_factor`, `post_review_new_files`,
  `brief_updated_after_review`).

  Bypass fields in state, status, check and explain retain historical judgements,
  including check.bypassed; gate authorization uses eligible passes.

  Candidate evaluations and publication receipts carry optional command timing
  (preserved through replay and transport; absent stays absent). Current budget
  acceptance is judged separately from recorded outcomes and publication's
  historical `budget_accepted`; stored-input versions are unchanged.

  Internal:
    store format 9                   .git/arc/config.json and change ledger
    store format 10                  base-pass baselines and reuse evidence
    store format 11                  measured batches and authorization
    store format 12                  busy-host work references and excuses
    store format 13                  budget suspensions and suspended runs
    store format 14                  finding deferrals and final-round/replay
    store format 15                  cross-repo lands-with declarations/withdrawals
    store format 16                  `final_round_max_lines`, `review_rounds_unlimited`,
                                     `review-rounds-set` (incl. imports)
    store format 17                  `advisory`/`hard` budget modes, `advisory-overrun`
                                     receipts and `gate_budget_authorizations`
    `arc-accept-checkout/1`           local administrative allocation recovery
    `arc-landing-intent/1`            landing-intents/<attempt>.json recovery
    `arc-import-batch/1`             local atomic change import and authorization
    `arc-replica-import/3`           receipt of an imported replica bundle
    `arc-journal-exchange-import/1`  receipt of an imported journal bundle
    `arc-sandbox/2`                  .arc-sandbox.json
    `arc-slot-pool/1`, `arc-slot/1` slot pool.json, slot-NN.json
    `arc-exclusive-admission/1` exclusive receipts
    Codex model checkpoint format 1 <ai-home>/arc/cache/model-lookups/<key>.json
    `journal-binding/1` bindings.jsonl
