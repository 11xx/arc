SETTLEMENT
  `arc progress <series> --settlement` (alias `arc series`) and
  `arc milestone <name> --settlement` trace the promises in one named
  scope. Use a topic or exact filename. A missing, ambiguous or unreadable
  root fails the read. Omit `--ready` and `--ignore-waves`. The default and
  `--plain` print one fact per line. `--json` prints `arc-settlement/1`.
  Success means the report was produced. Missing parts make the report
  `partial` and appear in `unknowns` with the affected reference and reason.
  A transfer destination must refer back to the exact origin.

  A series selects all its items. A milestone selects every critical track.
  Sideband tracks and related series supply context only. Explicit prerequisites,
  split parts and transfer destinations select just the named items and their
  own dependencies. Each project number identifies one journal in this report,
  with 0 for the root. Stored slugs resolve uniquely. An unqualified edge is
  relative to its owning journal and an omitted series to its owning series.
  Each item appears once by project, series filename and item ID. `in_root`
  distinguishes directly selected series from dependency items. Every link
  remains on its item even when several links share one repository and change.

  `unmapped` marks standing items with neither a change link nor a resolution
  citation. Inspect the recorded state alongside any linked change stage,
  source storage and consumption, waits, drop reasons and transfer references.
  A closed change can be abandoned or superseded. A transferred item leaves
  the progress count even when its destination is unavailable. A done item
  can still have an open filing. Retirement and milestone closure describe
  history. Use `conclusion.local` for the lead's answer and
  `conclusion.whole` for the entire selection. A complete progress
  bar supplies no coverage judgment. The report makes no decisions,
  grants no permissions and changes no state.

  Read `coverage_judgment` for the root and each project's `judgment`
  for that owner's share. Inspect `judgments` for the exact reference,
  author, represented subject, mandate, recording time and scope. A
  reference points to a decision or answer. Evidence alone cannot
  supply the choice. The identities are recorded claims. Arc authenticates
  neither a person nor a delegation.

  To cite an explicit judgment, read the named root with --settlement
  --json. Copy `conclusion.basis`, the deciding project number and only
  the approved `exception` IDs from that project's `obligations`. Record
  the following object as the entire body below a decision's H1, or as
  the exact single-line option chosen on a discussion question. Use
  lowercase sha256: digests and at most 65536 bytes of JSON.

    {"settlement":{"basis":"sha256:HEX","project":0,
                   "verdict":"accept","carry":[]}}

  `accept` covers this owner's selected items and declared requirements,
  subject to the listed exceptions. `acknowledge` accepts responsibility
  for the handoff only. `reject` records disagreement. Both require empty
  carry. For a decision use `arc journal decision` with --no-scaffold.
  The decision and its exact digest citation both need an explicit
  operator attribution (actor operator, or a named recorder acting
  --on-behalf-of operator). The creation event alone binds no body bytes.
  A person question needs a standing operator answer. Alternatively an
  operator-attributed question may name a lead with --settle-by delegate
  --delegate NAME. The answer must be by that actor directly and select
  an offered scope object. An unrestricted question supplies no mandate.

  In the deciding project's journal cite the decision or discussion
  from a live artifact, such as the series or a separate successor.
  Use a separate artifact from the judgment and from any plan, source
  or resolution whose exact body belongs to the basis. Use
  `arc journal evidence FILE --relation supports --ref TARGET
  --basis DIGEST --portion "arc-settlement/1 ROOT" --reason WHY
  --body-file -`. ROOT is the exact series or milestone filename,
  including for a foreign owner's reference. TARGET is a local decision
  filename. For an answer use DISCUSSION#QUESTION as TARGET and append
  a space and that answer event's block digest inside the portion
  quotes. Read the answer digest with `arc journal events`. DIGEST is the
  entire target artifact's body_digest from `arc journal reconcile`.
  Keep this reference unconditional and separate from any ledger link.
  The reference writer and the answer author are independent.

  Inspect every conflicting, invalid or unconfirmed citation. Revoke
  an obsolete reference with `arc journal retract` by its evidence ID.
  A withdrawn or corrected answer, changed target bytes, consumed
  judgment or unverifiable evidence requires a fresh reference. A new
  answer cannot inherit an old citation. Distinct standing judgments
  conflict even if one was recorded later. Stale scope judgments remain
  historical. Re-read after a change in intent, project selection, item
  state, linked subject, required targets or exceptions. Each project
  gives its observed journal revision. A changed log during the read
  leaves settlement open. There is no atomic cross-project snapshot.

  `ready` needs accepted coverage and the required evidence.
  `ready-with-carry` identifies explicitly permitted residual work.
  `open` means a required judgment, handoff or result is outstanding.
  To conclude locally while a partner is unfinished, carry that exact
  handoff and obtain the partner's acknowledgment or acceptance on the
  same basis. A measured local installation may also carry its exact
  compatibility obligation with a selected foreign partner. The whole
  still needs a witnessed transition and every owner's acceptance.
  `complete` also requires no carried work. A named drop is an exclusion
  only when explicitly permitted. Empty scope, missing required proof,
  unconfirmed delivery, unsettled waits and deployment gaps stay open.
  Unmapped optional probes can be carried, never counted as proved.
  Use `arc guide ending` for outstanding work.

  Inspect each obligation's subject, affected items and standing.
  Review debt, finding dispositions and worker deferrals have separate
  identities. A low importance rank, a handoff, a permitted exception
  and a guard decision leave debt standing unchanged. Discharge names
  the read that cleared the debt. A deferred finding retains its own
  home and remains visible after discharge. The recorded review waiver
  identifies the debt used at integration, when recorded. A worker
  deferral stays open until collected on its own subject. Active lane
  and source claims describe ownership only. Guard history and operator
  corrections describe the recorded scope. Neither settles it. Release
  debt checks and publication remain independent.

  Read each item's current `standing` and `proof_required` separately from
  its `proof`. A resolution citation may document a non-code outcome.
  `proved` concerns a named probe on the shipped source patchset only.
  Follow the item's probe names into its linked change, then the baseline and
  final event IDs into `observations`. A sibling needs its own binding to
  the same or another probe. A different journal or imported brief cannot
  establish that binding by matching names. Missing proof includes absent
  bindings, missing phases and negative results. Indeterminate proof leaves
  a required input uncertain. Neither changes the progress denominator.

  The latest exact phases on the bound brief before closure must distinguish
  a failing base from a passing head. `recorded_pair` describes those results.
  Inspect inconclusive reasons, overlays, attestations and tested trees.
  `live_bounds_satisfied` checks the effective probe budget and timeout at
  read time. Historical item enforcement is unknown. The result describes
  neither semantic coverage nor a separate execution on a replayed tree.

  Compare the candidate or shipped patchset with `integration`. An inferred
  legacy source cannot establish proof. A guarded merge, assertion and
  unclassified legacy closure carry different evidence. The member owns
  `range_base` through `integrated_commit` (base excluded). A landing also
  identifies the completion and its whole target tree. Recorded coordinates
  stay separate from the rewrite projection. `reachable` tests ancestry of
  the projected member on the current target. A missing object or target can
  leave this unknown. Provisional deliveries retain their own dispositions.

  `gate_basis` cites only the receipts the authorization counted. An empty
  basis required no gates. An unrecorded basis says nothing about checks.
  A lower member may cite an exact receipt on the landing's top change.
  `runs` describe selected gates. A missing terminal leaves execution
  unknown. A complete selection need not include every required check.
  Reuse points back to earlier evidence. Bypass records a judgment.
  Attestation reports another runner's result. After-integration observations
  and references set aside by withdrawn mappings cannot revise the basis.

  Read admission separately from local command start, exit, timeout and
  result. A command can decline admission after starting. `admission_ms`
  is the admission limit. `wait_ms`, `prepare_ms` and `run_ms` measure
  waiting, preparation and command execution separately. Missing timing
  or case counts stay unknown. Advisory check timings may cover a subset.
  A zero-test probe records zero even if its command ran. Worker outcomes
  and claims establish no verification. The reader runs no checks.

  Deployment is an observation at a stated time. Each item's
  `deployment_applicability` is unknown until evidence identifies targets.
  Read `deployments` by project, exact series filename, item, deliverable
  and destination. A named target has its own status and history. There
  is no inferred list of required destinations. A report without gaps
  cannot establish that every destination was declared.

  Use `arc journal evidence FILE --deployment JSON --body-file -` on a
  live local artifact. Declare an actor or harness and session. After
  consumption, submit new evidence on a live successor. The source can
  be the series itself. The ordinary evidence body and attachments stay
  with the artifact. Settlement reads only typed facts and references.
  Use private logical identifiers, never paths, commands or credentials.

  Supply one JSON object of at most 4096 bytes. Use the following fields.
    series        Exact local progress filename
    item          Item ID in that series
    deliverable   Logical component
    destination   Intended resolved executable or service identifier
    observer      Who declared the requirement or witnessed the result
    basis         Evidence reference for this declaration or observation
    at            RFC 3339 witness time through the recording second
    fact          One of the three forms below

  Logical identifiers and basis or witness references use 1–128 ASCII
  letters, digits, dots, underscores or hyphens with at least one letter
  or digit. A build is {"digest":"sha256:HEX"} with 64 lowercase hex
  digits, or {"git":{"repository":"ID","revision":"OID","tree":"OID",
  "clean":true}} with full lowercase object IDs of the same length.
  Record dirty builds with clean false. Only clean expectations are valid.

    "not-applicable"
      The basis identifies why this target needs no deployment.
    {"required":{"expected":BUILD,"restart":true}}
      Set restart false when installation suffices. Optional partner
      names the exact evd-ID of a second target's requirement.
    {"observed":{"file":"FILE","requirement":"evd-ID","outcome":"measured",
      "resolved":"ID","installed":BUILD,"running":{"instance":"ID",
      "build":BUILD}}}
      Name the declaration's artifact and evidence ID. Repeat its exact
      target. A measurement needs the resolved identity and installed
      build. Supply the post-restart instance and its live build when
      restart is required. A missing instance leaves a gap. A different
      live build stays stale even beside a matching executable.
      Other outcomes are reported, unavailable, unverifiable and
      rolled-back. None can confirm a target. An optional after_integration
      event ID cites a passing receipt on the item's linked change for
      the exact expected Git repository, revision and tree. An absent,
      failed or set-aside citation cannot support a measurement.
      For a required pair include an observed field
      "compatibility":{"observation":"evd-ID","witness":"ID"} naming
      the partner's current measurement and an explicit witness covering
      the transition. Both targets must be selected and observed by then.
      Compatibility has a separate status. No peer journal is opened
      solely because of a deployment reference.

  Arc compares supplied facts. Even measured identities rely on the
  observer. Arc authenticates no observer, installs nothing and never
  probes a host. Prose, version labels, command exits, Git ancestry and
  gate receipts alone establish no deployment or health.

  The latest declaration and latest observation use witness time,
  independent of append and exchange order. Equal times within either
  set leave a conflict. A fresh requirement needs its own measurement
  at or after declaration. Withdraw by evidence ID with `arc journal
  retract`, including after archival. Withdrawal or rollback preserves
  the history and cannot reinstate an older success. An unavailable
  or inconsistent evidence block leaves the target unverifiable.

  Keep --relation separate. The entire typed submission participates in
  source-key retry identity. Inspect the recorded writer, source and
  withdrawal separately with `arc journal show evd-ID --json`. Exporting
  the observation carries its local declaration and series. Foreign
  partner IDs and ledger receipts are references only.
