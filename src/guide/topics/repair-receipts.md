SCOPE-DRIFT TELEMETRY
  Each recorded patchset stores its own diff footprint (`merge_base(base,
  head)..head` via `git diff --numstat --no-renames`): file count, insertions,
  deletions, and sorted repo-relative paths. Footprints are purely advisory
  telemetry: never an authorization input. Legacy patchsets without a recorded
  footprint fall back to a live Git diff on single-change views (`snapshot`,
  `review`, `show`, `status`, `stats`) when objects exist and omit drift
  cleanly otherwise.

  Post-review drift derives from two anchors and never treats `ps-01` as an
  anchor before an eligible `changes-requested` verdict:
  - Change anchor: earliest patchset on the change with an eligible
    `changes-requested` verdict; never resets when a brief is revised.
  - Brief anchor: earliest patchset with an eligible `changes-requested`
    verdict sharing the latest patchset's bound brief; reported separately
    whenever distinct from the change anchor.

  Each anchor reports baseline vs current files and lines, line delta, growth
  ratio (omitted when baseline lines are 0), newly touched paths, and newly
  entered declared `[danger]` paths (computed only when `[danger]` is
  declared), alongside brief version and patchsets since that brief. A derived
  `scope-expanded` marker (never persisted) is set when the bound brief
  changed after an earlier eligible `changes-requested` verdict with line or
  path expansion, or when an opt-in `[policy]` advisory threshold trips
  (`scope_growth_advisory_factor`, `scope_growth_advisory_lines`,
  `scope_new_files_advisory`, emitting `scope-growth` advisory; see `arc guide
  files`). When an advisory threshold trips relative to the earliest eligible
  `changes-requested` patchset under the latest patchset's current brief
  (`brief_advisory_triggers`), `arc status` routes non-approved open work to
  `next_action = triage_scope_growth` (with empty `review_options`) unless
  a higher-priority action or the round limit applies. `arc catchup`
  routes `needs-review` and `changes-requested` rows to `lead` rather
  than `reviewer` or `implementer`; recording a new brief version and snapshot
  re-bases routing while `change_anchor` and `scope-expanded` remain cumulative.
  Scope-growth routing never blocks integration authorization. `arc catchup`
  derives `scope-expanded` strictly from recorded footprints and ledger events
  without spawning per-change Git diffs.

IDENTICAL REPLAY
  `arc rebase` can carry an eligible, non-provisional local approval when
  the brief and authorship stay the same and the edit is identical. Both
  edits must change the same nonempty set of paths with identical old and
  new object IDs and modes on each path. A successful `git rebase` fallback
  in the same invocation must also reproduce each linear commit's edit in
  order. A changed edit, an attribution override or a continuation outside
  the invocation requires a fresh review or an applicable waiver.
  The basis records `replayed-identical`, the approving verdict and
  both bases. Required gates must cover the result under their destination
  bindings. For composed replay see `arc guide change-landing`.

EXTERNAL REFUSALS ON REPLAY AND REPAIR
  For a single open change, Arc checks the latest eligible external verdict
  on each revision. A refusal on the original revision alone prevents both
  carrying its local approval and relying on its local change request for
  final-round repair.
  Each replay step must pass this check. On a distinct final head, a
  separately eligible missing-review waiver (`arc land --debt`) can
  still apply under destination policy. A refusal on the final head alone
  or on both revisions blocks that head even with debt. Required gates
  and other integration checks still apply.

RECEIPTS
  A delegated reader that cannot write to the ledger returns its reading as
  an `arc-review-receipt/1` file. `arc receipt template --verdict <change>...`
  or `--audit <change>...` pins each item's subject and frontier before
  dispatch; the reader fills in its identity, verdict, findings,
  dispositions and, on an audit item, the `extent` it read, and copies each
  `key` and `subject` unchanged. `arc review
  --receipt` records verdict items and `arc audit --receipt` audit items, each
  as the read `--verdict` records: the reader is the represented subject, the
  invoker the writer, and the event names the receipt item and the digest
  and length of its file, whose bytes the ledger keeps in custody. An export's
  custody sidecar carries them as it carries other custody bytes, and `arc
  doctor` names a cited receipt the ledger does not hold. Independence,
  clearance and coverage judge an item exactly as they judge a
  hand-recorded read.

  A receipt-wide error refuses everything and writes nothing. The template's
  `vocabulary` lists the accepted closed-set values (`verdict`, `causes[]`,
  `findings[].severity`, `findings[].tags[]`, `dispositions[].disposition`;
  older templates listing only `findings[].severity` remain accepted). An item
  error refuses that item alone, naming the failing JSON field path (such as
  `items[0].causes[0]`), and the exit is 1 when any item was refused. An item
  is refused when its subject no longer matches, when a verdict, finding or
  disposition was recorded after the template, or when it contradicts itself;
  a contradiction is refused, never repaired by editing the report. When
  `causes` holds unrecognized free-text strings (such as finding titles) and
  the item has no contradiction or other invalid field, those strings are
  dropped while keeping the raw receipt bytes unmodified in custody, recording
  the verdict and findings (valid `ReviewCause` values still enforce their
  contradiction rules), and reporting the dropped strings as item warnings and
  `dropped_causes` in `arc-receipt-result/1`.
  A read that clears nothing is recorded and reports its bar. Dispositions
  publish inside the read's own event, which stamps store format 7. Rerunning
  a receipt prints the event of each identical item published by the same
  represented reviewer and model and writes nothing for it, so an interrupted
  batch resumes. Both the declared model and the binding model must match:
  the session store's observed model where present, otherwise the declared
  model. A retry with changed content, reviewer identity or either model is
  refused, naming the recorded and submitted coordinates. `arc receipt --help`
  holds the shape and the refusal codes.
