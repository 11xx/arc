BASE PASSES
  `[selection] base_passes = true` in committed .arc/gates.toml opts a project
  into cross-change path selection. The destination must already declare it;
  a change cannot enable it for itself. Without an eligible baseline, gates run.
  An opted-in documentation change can integrate with zero executions on its
  final content. This relies on the declared coverage being correct. Status,
  check, show and explain name each base pass, baseline, original execution
  time, changed paths, declaration and environment assumptions. `verify --rerun`
  executes every selected gate. `arc gates` counts base passes beside executions.

  After authoritative integration applies, a gate-baseline-recorded completion
  snapshot retains the project/replica, successful completion ID/digest, target,
  installed revision/tree, actual profile and each eligible execution's facts. Publication stays
  inside the destination transition guard; competing integrations serialize.
  Missing snapshots after interruption are cache misses. Only clean, stable,
  locally executed integration passes at the installed tree enter a baseline.
  Each entry retains its full structural declaration and complete coverage
  context, execution/run IDs and digests, coordinates, command, timeout,
  environment identity, binding and timing. Output tails and artifacts stay in
  the original execution ledger.
  Reused, bypassed, attested, untimed, excused, over-budget and dirty-waived evidence
  cannot establish an entry. An empty baseline establishes no gate pass.

  Each gate's first observation may use the newest retained eligible local
  baseline containing an entry for that gate, in both the actual target's and
  evaluated head's first-parent history. Different gates may cite different
  baselines; an empty snapshot does not obscure an older execution. Other gates' observations do not consume that eligibility. Any earlier
  observation of the same gate, at any head, prevents a baseline answer, including
  a pass, failure, not-admitted attempt or budget refusal. Concurrent verifiers
  recheck the gate under its change transition lock before publishing an answer.
  Selection considers at most eight retained baselines for the target/profile,
  newest first, and stops at the first eligible baseline holding the gate's
  entry. That entry must match the declaration, environment and coverage and
  fit the budget in force. Otherwise the gate executes; an older matching or
  faster entry is never sought. A gate with no retained entry executes.
  Each witness proves the complete diff from its chosen baseline to the
  evaluated tree. Paths and Git validation are shared only for the same subject.
  Later failures, not-admitted attempts and budget refusals cannot be rescued
  by a baseline. Rewrites do not advance baseline coordinates. Missing objects,
  nonancestor or force-moved history, changed declaration/coverage context,
  different actual profiles/events or mismatching/failed environment probes
  prevent reuse. Commit-bound gates execute at their required commit.
  Ancestry walks stop beyond the candidate's parents and at 256 first-parent
  commits; an inconclusive walk is a cache miss. Verified immutable ancestry
  facts are shared within the command. Each target/profile retains eight newest
  baseline ref sets. Older baselines lose their refs and cannot be selected,
  even while another branch keeps their objects reachable. Existing reuse
  receipts retain their proof objects independently of this cache. One ref
  retains the target and each distinct execution revision needs at most one more.

  Coverage is the destination's complete gate map and dangerous patterns.
  Endpoint-tree diffs disable rename detection and retain NUL-delimited names,
  including deletions, both rename endpoints, modes, types, symlinks and gitlinks.
  Unreadable, invalidly encoded or oversized deltas run the gates. Dangerous and
  unnamed paths affect every gate. In opted-in projects .arc/ is protected even
  under inert patterns. Declaration and selection-input edits cannot waive their
  own checks. A declared selector does not grant cross-change reuse.

  A verification-base-reused witness cites a baseline event ID and digest and
  carries its gate, destination revision/tree, target revision, merge target,
  complete paths and algorithm version. Replay resolves the ledger's immutable
  baseline, checks its digest and integration authority, then checks direct clean
  execution provenance, source/destination coordinates, actual profile/event,
  declarations, environment and coverage classification. Retained Git objects prove
  the complete diff, committed adoption and first-parent ancestry. Hashes and
  asserted path lists alone are insufficient. Replay reads neither current
  budgets nor the source change's ledger; current acceptance judges original
  command timing against the budget in force. Export and retention include the
  cited objects. Standalone transport includes only the cited compact baseline
  records beside the change history; it embeds no execution output. Imported
  facts cannot seed local baseline authority; imported
  reuse requires admitted integration authority for its recorded baseline.
  Witnesses are bounded to 1 MiB. Store format 10 is stamped before baseline or
  reuse publication and import; executables supporting formats through 9 refuse
  reads and writes, including writers opened before adoption. Bundles advertise
  the writer's store format; an importer with a lower maximum refuses them.

  Stack and composed land may consume base passes against the complete final
  content and combined obligations. They record one baseline for the installed
  final revision, never for a member's intermediate revision. Candidate checks
  and promotion consume no base pass and create no target baseline. Provisional
  integration may consume canonical evidence while owing staging declarations;
  it creates no canonical baseline. Accept forces executions. Publication
  creates no integration baseline.

  Publication executes in full every gate that participated in a base pass in
  integrations since the last successful publication of this target/profile,
  including integration-only gates. Integration completion IDs delimit this
  obligation, so evidence recorded before publication and integrated afterwards
  remains owed. Participant discovery shares the states already read for
  publication authority and inspects integrations since the previous audit;
  it does not reduce change ledgers again. Per-change base-pass receipts name
  the source declarations, including gates absent from the publication tier.
  A missing post-integration cache snapshot does not erase the audit obligation.
  `--skip-green` cannot reuse those gates' publication receipts. Publication
  holds the destination guard through its check and confirms the target and
  declarations before recording success. Full runs can discover dependencies
  omitted from coverage; path declarations themselves do not prove completeness.
