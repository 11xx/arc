SAY WHO YOU ARE (before the first write)
  eval "$(arc env)"                    Detect harness, session, model, and session link.
  export ARC_ACTOR=<name> ARC_HARNESS=<antigravity|claude|codex|opencode|pi> \
         ARC_SESSION=<id> ARC_SESSION_LINK=<url>

  `arc env` prints a build comment naming the compiled commit and whether
  tracked files differed at build time (clean or dirty). Builds outside Git
  and Arc's reusable invariant builds report unknown. `arc --version`
  prints the release version alone on its first line and either
  `build: <commit> (clean|dirty)` or `build: unknown` on its second.
  `-V` prints the release line alone.

  `arc env` unsets ARC_MODEL and leaves ARC_ACTOR untouched. Each write
  resolves the acting session's model. By default an inferred session
  cannot silently satisfy declared-actor or independent-review policies; set
  `export ARC_ACTOR=<name>` or pass `--actor <name>` when acting as a declared
  author or reviewer. For direct audits under an assumed identity see
  `arc audit --help`. Declare a model with `--model` or export ARC_MODEL; the
  declaration is recorded with any observed disagreement. When a write's model
  lookup cannot identify a model and none is declared, the event records a
  bounded typed `model_unavailable` object (`kind`, `source`, `reason`, and
  optional `harness` and `lookup_coverage`), kept separate from session
  corroboration, the recording actor, and any represented subject; store-backed
  and live lookup failures also explain the cause once on stderr while keeping
  stdout clean. `arc show --json`, `arc log`, and `arc journal show --json`
  surface the model evidence. See `arc guide identity-options` for
  delegated writes.

  A Codex model selection outside the transcript tail is sought through at
  most sixteen 1 MiB metadata pages per invocation, in addition to the normal
  store and transcript reads. Private checkpoints under
  `<ai-home>/arc/cache/model-lookups` retain the selection or backward cursor
  bound to the recording's session, source and stat revision. An unchanged
  recording resumes; changed recordings restart. Rerun `arc env` after a
  bounded lookup to continue. Missing selections, skipped records and source
  changes remain explicit rather than attributing an older cached model.

  Omit a value nobody established; never declare a placeholder. A write
  refuses a harness, session, actor or on-behalf-of subject that is one
  (unknown, unset, none, null, n/a, na, tbd, undefined, ?, -, <synthetic>,
  synthetic), an actor of the form harness:model carrying one, and a model
  that is one or is a session id. Reads and Git hooks never refuse.
  Agent harness, model and supplied effort segments must be nonempty.
  An actor written as harness:session requires a nonempty session.

  Text views validate recorded producer models. A missing model, a placeholder
  or a session id prints as `<harness> (model not recorded)`, or
  `model not recorded` when no harness is established. Discussion position
  headings, `arc journal discussion`, and `arc journal render` keep the proven
  actor, represented subject, or harness/session visible alongside any bounded
  unavailable cause (`model_unavailable` or `session_resolution`) when no model
  was recorded, and never substitute a planned route for an observed executor.
  In `arc stats --by-model` text output, historical placeholder and
  non-coordinate colon-form labels are marked `(historical label)` (preserved
  under truncation) beside real coordinates while JSON preserves raw `identity`,
  `identity_kind`, and counts unchanged. Valid model and effort
  spellings retain their coordinates. JSON production identities, journal
  artifact and entry writers, filed and recent sessions, suggestions,
  verification stamps, review coverage, and audit and verdict details retain
  the raw model value with `model_recorded: false` when it names no model;
  valid models omit that flag.
  Workspace report debt rows retain the raw implementer value with the same
  optional flag. Review coverage retains the originating session and validates
  the model against it; coverage a debt declaration captured before it carried
  a session reads that session from the verdict it was captured from. Audit
  and verdict details validate models against their recorded sessions in text
  and JSON.
