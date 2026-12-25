  A debt is declared with `arc debt <change> --reason <why>`, or at the merge
  with `arc land <change> --debt "<why>"`. An equivalent declaration
  reuses the obligation by syncing its exact backing publication, whether a
  loose event file or an import batch, without copying an imported event.
  Equivalence compares extents at their signature-only or role-addition
  successors; durability confirmation syncs the unchanged backing publication.
  When debt satisfies the review requirement, status flags the waiver,
  check drops the review-queue advisory and the inbox keeps one lead row.
  Debt can supply missing review or rescue a self-approval rejected by
  repository policy. It binds to the exact patchset head declared. New work
  needs a fresh snapshot and declaration. A waiver
  follows the rewrites an approval follows: signature-only and role-addition
  ones (`arc guide rewrites-evidence`). Any other message or content rewrite
  leaves the waiver stale even when the patchset's mapped head matches the
  branch; a fresh snapshot and declaration are required for that head. A refused
  `arc land --debt` keeps the debt it declared; declaring it again with
  the same reason, kind, and declarer against the same patchset and coverage
  records nothing and prints the debt already in force.

  `arc land --debt ... --dry-run` plans the integration as it reads once
  the debt is declared, and writes no event. The plan says `would declare
  debt` with its kind, reason, bound patchset and, for `ineligible-review`, the
  named read and qualifiers. A debt the change already
  carries reads `debt already declared` with its event. A declaration the
  execution would refuse is refused by the plan with the same message and
  exit code for an unknown qualifier, missing read, clearing ladder judgment
  or read flag on another kind. The plan never invents an approval, and a
  changes-requested verdict on the exact head still refuses it. `--json`
  carries the debt as `debt` in `arc-integration-plan/1`, with
  `disposition` `would-declare` or `already-declared`; a plan that would
  declare names no debt event in `authorization`. Handed to `--expect-basis`,
  the event the execution itself writes is not a move; a debt another actor
  declared meanwhile, or an existing declaration the execution reuses, is.
  `--provisional --dry-run` plans the same way.

  A debt is a record, not a count. It carries what kind of deficit it is,
  what review the work did have and at what coordinates, and who planned and
  who implemented it:

    nothing-read             no verdict on any patchset of the change
    merge-resolution-unread  approved, then a resolution nobody read
    repair-unread            approved, then authored work nobody read
    replayed-unread          approved, replayed onto a different parent
                             with explicit `arc land --together --debt`
    contributor-only         verdicts on the shipped patchset, all its own
    ineligible-review        a read happened without supplying clearance
    independent-review       a read by somebody independent, unsupplied
    findings-deferred        final-round change request shipped after triage

  arc derives the kind from the ledger; `--kind <k>` on `arc debt` and on
  `arc land --debt` declares one instead, and a declared kind wins. Only
  the caller can say a resolution was what went unread, because the ledger
  sees a repair and a merge resolution the same way.

  `findings-deferred` is derived from a guarded integration's basis, never
  declared. An eligible audit of what shipped can discharge the review
  obligation. The finding and its named home remain tracked separately.

  `replayed-unread` is derived. Import refuses a ledger declaring it.
  `arc land --together --debt` records it when an eligible approval covers the
  original patchset and replay succeeds on a different parent, even for
  an identical edit. Without `--debt`, an eligible approval can carry as
  `replayed-identical` (`arc guide change-landing`). The debt names the
  approval, recorded base and landed parent (`replayed` beside the debt).
  Only an audit of the integrated revision covers that context and
  discharges the debt. A verdict on the original patchset leaves it owed.
  An uncovered member carries the ordinary debt kind. Queues order by effective
  importance first (`arc guide debt-recovery`), then work through the list
  above in order, then by age; summary rows split counts by kind and
  importance rather than reporting one total.

  An `ineligible-review` declaration names a read that does not count as
  independent. Under assessed clearance a findings approval also derives this
  kind (`arc guide debt-clearance`).

  `arc land --debt <why> --kind ineligible-review` (and `arc debt`)
  records beside the debt:

    read         the verdict or audit event of that read: `--read <event>`,
                 else the latest verdict on the patchset the debt covers, else
                 once integrated its latest audit. Refused when there is none
    qualifiers   why it does not count, from the closed set same-model,
                 same-family, below-floor, floor-unknown, reviewer-unseated
                 (a reviewer holding no seated review tier), below-clearance
                 (a tier below the clearance floor)

  Supply at least one `--qualifier` for an explicit declaration. Under
  assessed policy, arc refuses a declaration if the named read clears the
  declared scope under the destination's policy. An unestablished judgment
  leaves the obligation intact. Within the kind,
  `arc list --debt`, the inbox, catchup and the workspace backlog put a
  `below-floor` read first.

  A later independent verdict on the shipped patchset or audit of its
  revision can discharge this debt. The clearance and coverage rules in
  `arc guide debt-clearance` apply.

  `arc list --debt`, `arc catchup --all`, the workspace backlog, the
  debt advisory, `arc show` and `arc explain` show the qualifiers, the read's
  reviewer and model as recorded, and the later reads that left it open.

  Production names who set the contract, who implemented it, and the
  orchestrator and integrator when the ledger records them. The planner is the
  plan the work was opened from, else an asserted `Planned-by`, else the
  brief's recorder. The implementer is the identity of the patchset's recorded
  contributor set when nonempty, else its effective author; the
  orchestrator is the invoker recorded beside an `--on-behalf-of` subject, and
  the integrator is the actor of `arc land`.

  Production also names the `Implemented-by` values of the commits in the
  patchset's range, read when the debt is declared and kept verbatim, without
  repeats, as `trailer_implementers`: a projection kept for comparison, never
  the source of a role. A range whose commits carry none records an empty list,
  which readers show as "no Implemented-by trailers"; a record kept before
  the range was read, or whose range could not be read then, has no list and
  says nothing of it: the two read alike, and an audit reads the range again.
  `arc catchup --all`, the
  workspace backlog, `arc explain` and `arc show` show the list wherever it
  is empty or disagrees with the ledger's implementer.

  Coverage names each verdict's reviewer, the model string it was cast under
  kept whole and the effort its trailing `#suffix` names.
  Production names who set the contract, who implemented it, and
  the orchestrator and integrator the ledger records. Arc records
  coordinates; `arc guide boundaries` says what it never judges of them.

  A verdict can also be owed corroboration rather than absent. `arc review
  --verdict approved --provisional "<why>"` records one that gates like any
  other: independence and staleness are unchanged, because an unproven
  reviewer is still not the author: while saying it should not be relied on
  yet. Use it when the reviewer's judgment has not been validated: a model
  nobody has measured, a pass made under time pressure, a reviewer outside
  what they know. arc never infers this; deciding which reviewers are proven
  would be a routing opinion, and arc holds none. Without the flag nothing
  changes.

  A verdict states its relation to standing eligible tips: `supersedes` (default)
  replaces them, recording empty `observed` on a first judgment; `corroborates`
  supports them without becoming a second authority and refuses if none stand.
  Independent first verdicts or forks replacing one tip stay competing tips until
  a verdict supersedes all of them; `arc check` reports the contest rather than
  no review. Any standing eligible change request on the current patchset blocks
  ordinary debt (even if declared) and external approvals; competing approvals
  alone leave ordinary debt available. Historical closures and open same-origin
  pre-relation (`schema_version <= 3`) relationless records keep sequential
  fallback; distinct-origin or later relationless records stay competing tips.

  EXTENTS. A debt and an audit may name an extent: what the owed review
  must cover, and what the auditor read. `--extent whole` names the whole
  subject; `--extent-paths <glob>...`, with `--extent-exclude <glob>...`,
  names the entries the globs match. The subject is the patchset the debt
  binds to, or once the change closed what it shipped, in the domain
  `--extent-domain` names: `diff` (the default), the change from its base
  to its head, or `tree`, the candidate tree at its head. What a member
  landed by replay shipped is the range it landed as, from the composed
  parent to the integrated revision: the commits its target holds, and the
  context a `replayed-unread` debt owes a read of. A debt declared on such
  a member and every audit of it resolve against that range, whatever the
  debt's kind; a stack member's landed range is its patchset's. Globs resolve before anything is
  written, to each matching path with its blob at the head and, in a diff,
  each deletion with its blob at the base; a glob matching nothing, or
  exclusions leaving nothing, is refused, and no glob is stored. The extent
  is kept as `domain`, `revision`, and `base` (diff) or `tree` (tree), with
  `scope.entries` and `scope.exclusions` when scoped. An event carrying one
  stamps store format 7.

  A read covers an obligation only at the same domain, the same base and
  the same revision, or a signature-only or role-addition successor of it
  (`arc guide rewrites-evidence`); then:

    whole read     covers the whole subject and any scope of it
    scoped read    covers a scoped obligation when it lists every one of
                   its entries at the same blob, deletions included, and
                   excludes none; never a whole one
    no extent      covers no obligation that names one; beside one that
                   names none, the rule without extents decides, shown as
                   `extent: not established`

  A tree read never covers a diff obligation, nor the reverse. An obligation
  naming no extent is covered by a whole read of what shipped, never by a
  scoped one. Scoped reads never combine: each is judged alone. `arc guide
  debt-recovery` says how coverage enters discharge.

  Debt and a provisional verdict are the same obligation at two distances:
  debt says no review happened, provisional says one happened and is not yet
  trusted. Corroboration is a second judgment, not one particular command: an
  independent approval of the same patchset discharges it before the merge,
  an audit after. Neither the reviewer being corroborated nor the change's
  own author can supply it.
