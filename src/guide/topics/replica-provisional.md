PROVISIONAL PREPARATION AND SETTLEMENT
  arc land CHANGE --provisional [--into STAGING-BRANCH]
      [--for-replica NAME | --for-forge REFERENCE] [--message TEXT]
      [--debt REASON [--kind KIND]] [--dry-run] [--json] [--expect-basis FILE]
  arc check CHANGE --provisional [--into STAGING-BRANCH] [--explain | --json]
  arc replica provisional resolve CHANGE --integration EVENT-ID
      [--provisional EVENT-ID ...] --because REASON

  Explicit provisional preparation is available on paired replicas without
  authority. Plain `arc land` refuses there with exit 17. Preparation creates
  an unsigned no-ff merge through plumbing and updates only an unchecked
  staging ref and refs/arc/provisional/<change>/<event>. The default staging
  ref is refs/heads/arc/provisional/<local-replica>/<recorded-target>. Supplied
  destinations stay in that namespace; canonical targets, source branches,
  the primary checkout branch and replica.protected_targets are protected.
  Queues, --tag, --shape ff-only and --cleanup conflict with provisional mode.
  Publication history shape constraints apply to canonical publication;
  canonical review, actor and gate rules and additional staging/head gates
  still govern preparation. A staging policy cannot weaken them.

  [replica] provisional_enabled defaults to enabled for paired workers;
  an explicit project or operator false disables it. protected_targets is
  the union of explicit project/operator declarations and protected branches.
  Recipient routing defaults to the known authority holder. An authority
  offer in flight requires --for-replica or --for-forge.
  Check reports an executable `land --provisional --dry-run` command with
  explicit recipient routing and the selected staging destination when authority
  is in flight.
  A forge reference is opaque: preparation performs no transport and grants no authority.
  An intent binds the exact event and guarded ref transition before visibility;
  publication failure reports the merge, observed staging and retention refs,
  event state, retained intent and exact recovery command. Execution --json
  emits `arc-provisional-transition/2`. Execution JSON includes the debt
  declared before any subsequent refusal, including a failed ledger reread,
  naming its written or reused event,
  bound patchset, reason and declaration details. Its `publication` states what
  was observed of the event: `durable` once the file and its directory entry
  are synced; `visible-unconfirmed` when the event is readable but the sync
  failed, so a retry that answers with it confirms it; `absent`; or `unknown`
  when the ledger could not be read. A declaration that fails after the
  attempt still reports the debt, with disposition `attempted`, beside
  `transition: null` and the error, and `publication_error` naming the failure.
  Text output ends a refusal after a declaration with `debt event <id>
  <written|reused> publication=<state>`; a declaration that failed to publish
  names the same event and state in its error.
  Doctor, status and workspace report expose unfinished intents separately
  from published obligations and review debt.
  Recovery of an applied transition precedes new-preparation eligibility checks,
  including changed authority or provisional_enabled declarations, and retains
  its exact event and authorization. Later preparations may advance the same
  staging branch: the exact retention pin and containment in its staging history
  prove the applied transition, whose recovery publishes its event without
  resetting the later staging head. Divergent refs preserve the intent and refuse.
  An unapplied retry rereads lifecycle and every readiness guard under its
  transition lock. A refusal retains the saved event and authorization; an
  eligible retry must still match that basis and ref transition exactly.
  Explicit destination or recipient changes refuse before any mutation and
  name the exact saved retry parameters.
  A retry finishes that transition or preserves competing refs, and a completed
  matching preparation reuses its merge and event. Its dry-run plan names
  reuse_event_id and reuse_commit and declares that it creates no merge.

  Authority verdicts retain their observed grant and holder. A verified refusal
  remains attached across authority transfer until an explicit superseding
  judgment disposes of it or an accepting integration settles the delivery.
  An approval disposes of a refusal through a recorded supersession relation
  on the delivered patchset, with its publication grant verified. Event-ID order
  and wall clock never establish that observation; a late earlier-grant approval
  without the relation leaves the refusal attached.
  Review eligibility follows the shared admission, trust and independence rules.

  Every delivery is retained across snapshots and closure. Status lists its
  recipient, recording replica, merge and disposition. Catchup and workspace
  report list unresolved deliveries in separate provisional-integration
  sections, including age and refusal/reconciliation evidence. They are not
  review debt; `arc list --provisional` selects provisional review approvals.
  Changes requested, abandonment and supersession leave publication owed.
  Local preparation may consume an applicable local provisional prerequisite
  held in the selected staging history without an authority rejection; its
  authorization records provisional_prerequisites apart from canonical closures.
  Imported preparation never satisfies a canonical dependency.

  arc begin dependent --target MAIN --base STAGING-BRANCH --blocked-by PREREQUISITE

  Publish prerequisites canonically before dependents. A dependent containing
  provisional ancestry requires replay onto accepted authority history,
  a new patchset and fresh review or explicit debt. Substituting an authority
  merge for a provisional merge is a content rewrite, not signature-only.
  Authority integration atomically records closure and accepted deliveries,
  distinguishing same-head from revised-head acceptance. Review eligibility
  is the shared admission/trust policy, including independence requirements.
  Worker debt imported without waiver authority remains an obligation input.
  Late delivery requires explicit authority-owned reconciliation naming the
  valid accepting integration and reason. Forge settlement requires asserted
  integration with matching external-reference evidence and is labeled
  resolved by assertion. Conflicting or missing references refuse.

  Imports have a dry-run preview, are idempotent, and record a receipt with the
  source replica and bundle digest. A paired replica without authority is
  refused by `land`.

  For journal artifact bundles and exchange recovery, see `arc guide journal-exchange`.
