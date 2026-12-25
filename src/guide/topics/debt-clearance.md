REVIEW CLEARANCE
  Without `[policy] review_clearance = "assessed"`, identity and independence decide.

  Under assessed policy, integration answers to the destination's committed
  policy and authorizing ladder. That source is the target head while open,
  and the target revision recorded by closure once closed. A candidate's
  own ladder never supplies the judgment that approves it. The accepted
  registry is the recorded destination branch's current head. It judges
  audits and other reads recorded after integration, ordered by event id.
  If the change's shipped or landed range touches `.arc/review-ladder.toml`,
  the authorizing registry judges every read of that change, including its
  debt's audits after integration. It stays at closure's `target_before`.
  Under assessed clearance, an integrated change without that revision
  is not established and names `target_before`. An unread range
  cannot establish that the change left the ladder untouched. Candidate and
  dirty checkout files supply neither source. A foreign closure supplies no
  local ladder authority for other changes: the receiver judges their reads
  with its accepted registry at their basis times.

  Read-time debt projections (`show`, `status`, `catchup`, `list --debt`
  and the inbox) use assessed clearance when either the invoking checkout's
  policy or the applicable target registry requires it. A target registry
  under legacy policy cannot loosen an assessed checkout. Integration uses
  the destination's committed policy.

  Without an applicable ladder, an agent's read records findings only.
  A person can clear by identity under the independence rules below.

  With an applicable ladder, arc owns capability. At the read's basis time,
  it selects the latest version whose `effective_from` is at or before that
  instant. Each verdict and audit records `basis_time`, `basis_source` and
  the recorder's `basis_version` when its applicable ladder has one. Receipt
  items may declare `judged_at` as an RFC 3339 instant within the inclusive
  `issued_at`..ingestion window; an invalid or out-of-window declaration
  refuses that item, even if a matching reply exists.

  A receipt's basis is the earliest already-existing visible assistant reply
  in the reviewer's exact session that names the item's key and its verdict,
  within that same window. Arc streams the whole recording through tapes;
  a reply before the ordinary transcript tail remains evidence. Echo `<key>: <verdict>` on its own line, or return
  a JSON item (or receipt with `items`) containing that exact `key` and
  `verdict`. Operator prompts, reasoning, tool calls, a different item or
  verdict, and replies outside the window supply no basis. Without a match,
  an active session falls back immediately to `judged_at` (`declared`), else
  to event `created_at` (`recorded`). A matched reply is `session-reply`.
  Direct reads use `created_at` (`recorded`). Coordinate admission and dated
  tie-break election use recording time, independent of this judgment basis.

  Export and import preserve the recorded fields. A receiver selects its own
  applicable ladder version at the recorded basis time; the recorder's
  version remains provenance, not authority. A read without recorded basis
  time uses `created_at`, shown as `inferred`. The judgment reports the basis
  time, source and locally selected version. A gap
  names `ladder-gap`; a missing version, reviewer model, model identity,
  effort or author coordinate gives `not-established` and names the missing
  piece. Retired rows remain usable. Each model row's efforts list is its
  complete effort set; an effort outside it is unknown.

  Findings eligibility requires the reader rank to meet every agent author's
  floor. Reading the same canonical model at a lower named effort is never
  findings-eligible, even if the numbers meet the floor. Standard efforts
  order as none, minimal, low, medium, high, xhigh, max; different unknown
  effort labels on the same model leave their ordering not established.
  Model aliases resolve through the selected version. With no recorded
  effort, a reader uses its minimum row rank and an author its maximum row
  floor. `conservative_bounds` names those missing efforts and distinguishes
  conservative evidence from a known weak coordinate.

  A findings-eligible agent clears only when its family differs from every
  agent author's, unless the dated tie-break election in `arc guide
  debt-review` applies. A tie-break replaces only this family test: its rank
  must meet every agent author's floor, and same-model effort ordering still
  applies. An author set resolving entirely to the reader's canonical model
  cannot use the family exception. Otherwise a two-lab author set needs a third-lab reader or a person;
  several whole-change reads from the authors' labs do not combine. Both
  recorded and disagreeing observed reviewer models must satisfy the bar.
  Actor and model independence, receiver
  review authority and required extent coverage remain independent bars.
  No ladder answer grants an imported read authority or covers an unread
  extent. A reader matching an author identity does not clear.

  Persons are exempt from model-coordinate enforcement and capability floors;
  their identities must remain independent of the complete author set.
  No read before the debt declaration or without required coverage
  discharges it. An approval that only finds cannot gate integration;
  `arc land --debt` derives `ineligible-review` naming that read.
  Changes-requested findings, failed gates and other refusals remain binding.

  `[policy] review_clearance_since = "<RFC 3339>"` sets an inclusive recording
  cutoff. At or after it, new agent reads under assessed ladder policy must
  record a model with effort. Earlier reads may record incomplete coordinates
  and are judged from their evidence. Without the cutoff, coordinates are
  required from enablement onward. An assessed layer without a cutoff cannot
  be relaxed by another layer's later cutoff; otherwise the earliest declared
  cutoff wins. Person reads are exempt. Coordinate admission does not require
  the model or effort to be known: unknown coordinates remain not established
  rather than clearing. No ladder or no assessed policy adds no admission bar.

  `review_context.judgments`, keyed by read event, reports findings eligibility,
  capability clearance, reasons, missing pieces, basis and conservative bounds.
  State, status, review and check projections share the same clearance path.
  Debt is rejudged by the receiver's registry; a recorded integration's
  authorization remains its recorded fact.

  LADDER REGISTRY. `arc rounds ladder import <file>` validates
  `arc-review-ladder/1` JSON or TOML and writes TOML at
  `.arc/review-ladder.toml` in the current open change's checkout. It never
  redirects a write into the target or another change's checkout; a linked
  `.arc` directory refuses. A refused input leaves the previous file intact.
  The table has dated versions with unique ids, RFC 3339 `effective_from`
  strictly increasing by instant, a nonempty source, and either a nonempty
  model table or `gap = true`.
  Each model row's efforts list declares its complete effort set for that
  version.
  Gaps omit the model table. Each model names its canonical id, identities,
  family, superseded flag, and a nonempty list of unique effort rows with
  positive integer rank and floor. Identities, including canonical model ids,
  resolve to one model in each version. Every floor must be met by a rank in
  another family in that version. Corrections refuse as
  `corrections-unsupported`.

  A table with two families, in either encoding under the same keys:

    schema = "arc-review-ladder/1"
    [[version]]
    id = "v2026-10-07"
    effective_from = "2026-10-07T00:00:00Z"
    source = "Capability judgment"
    gap = false
    [[version.model]]
    model = "model-a"
    identities = ["model-a"]
    family = "lab-a"
    superseded = false
    efforts = [{ effort = "high", rank = 1, floor = 1 }]
    [[version.model]]
    model = "model-b"
    identities = ["model-b"]
    family = "lab-b"
    superseded = false
    efforts = [{ effort = "high", rank = 1, floor = 1 }]

  `arc rounds ladder show [--json]` prints the accepted registry from the
  target branch's current committed head. `--change` selects a change's
  target, including after closure; an integrated change uses its recorded
  integration destination. Otherwise its branch identifies the current
  change, or the repository default identifies the target. A missing
  target, ambiguous change, invalid registry, or absent file refuses with a
  diagnostic. Candidate and dirty checkout files supply no accepted table.
  State, status, review and check JSON expose `review_context` only when
  an authorizing or accepted source has a registry file. A missing target
  alone adds no context. Its `authorizing` and `accepted` readings name the
  target, revision and version ids, or an `unavailable` diagnostic. The authorization reading shares policy's
  closure basis and explicit projected destination revision; the accepted
  reading follows the recorded integration destination's current head.
  Candidate and dirty checkout files do not supply either reading.

  `review_context.authors` is keyed by patchset. Each set is the union of
  its recorded contributors, else its effective author; the subject's
  production implementer; and every `Implemented-by` coordinate in its
  range. Production is included even outside the contributor declaration.
  `landed_authors` reads a replayed member's landed range, excluding earlier
  composed members. Each set names its `base`, `revision`, identities and
  deduplicated agent `models`. Persons remain identities without adding
  model coordinates. A missing or malformed agent model or unreadable range
  gives `status: not-established` and names the missing evidence. `recorded`
  means the coordinates are present; capability and clearance still require
  their own judgment. Carried replay coordinates retain their recorded models.

  Import reports the authorizing registry read at the destination revision
  that also governs policy. Table publication and inspection confer no
  clearance; CLEARANCE defines the review requirements. Repositories that
  govern ladder changes through independent review declare
  `.arc/review-ladder.toml` in `[danger] paths`.
