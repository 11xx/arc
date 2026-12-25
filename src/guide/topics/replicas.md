PAIR REPLICA STORES
  A change built on a paired worker moves in four steps: `arc snapshot` then
  `arc replica bundle export` (adding `--git-bundle` for `refs/arc/*` objects) on the worker;
  carry the bundle and Git objects; `arc replica accept` on the authority (`arc guide
  delivery`); then review and `arc land` there. Return the signed closure
  via authority `arc replica bundle export <change>` -> worker `arc replica bundle import --publisher <auth>
  --received-sha256 <sha>` (enrolling `<auth>` for `facts, rewrite,
  review-input, debt-input, integration` with explicit `actors`;
  `--provenance-only` if skipping objects), not `close --assert-integrated`.

  A rebase on the worker requires a patchset before export. On the publishing
  replica, record the branch head with
  `arc snapshot <change> --contributors <the implementing actor>` when the
  publisher only rebased, keeping the implementer as the contributor. For
  multiple implementers, supply their comma-separated actors. Export again,
  then accept the new bundle on the receiver. Acceptance requires the branch
  head to match the delivered latest patchset head or its admitted
  signature-only successor.

  Import reads received bytes once and checks a supplied --received-sha256
  before parsing. Object availability and publishing authorization are checked
  before publication. Either refusal leaves events, receipts, configuration,
  format stamps and refs unchanged. --provenance-only permits missing listed
  Git objects; publishing authorization still applies. Git checks do not fetch
  from promisor remotes. A candidate's optional original evidence-request
  digest binds its received document and declarant before publication. Records
  without that intent remain readable and importable without establishing a
  registration retry.
  Pairing grants project membership, never publishing capabilities. A paired
  receiver requires --publisher PRINCIPAL and --received-sha256 SHA256 on both
  import commands. Enroll publishing principals only in operator-policy.toml:

    [replica]
    trusted_review_replicas = []
    [[replica.publishers]]
    principal = "worker-channel"
    source_replica_id = "worker-store-id"
    [[replica.publishers.origins]]
    replica_id = "worker-store-id"
    roles = ["facts", "review-input", "debt-input", "rewrite", "provisional-integration"]
    actors = []

  The receiving caller obtains the principal from authenticated transport and
  computes the exact received file's SHA256 independently of bundle contents.
  Arc checks the assertion against local enrollment and binds the exact bytes
  to the supplied digest. Arc does not authenticate a flag or actor string;
  integrity against a supplied checksum establishes no identity or independence.
  A caller able to edit policy or assert arbitrary principals controls admission.

  source_replica_id identifies the exporting store; repository_id identifies
  each event's recording origin and the change's original store. Relay export
  preserves all recorded identities. A publisher needs explicit per-origin
  capabilities to introduce relayed events. Identical held events need no grant.
  Enrollment and review trust are operator-only; project policy cannot grant
  them. Unpaired receivers without enrollment retain legacy file imports.
  Each imported rewrite and each withdrawal requires its own admission
  for the rewrite role to affect resolution. Legacy file imports preserve
  the events without granting that role. Ordinary change delivery stays scoped
  to its verified dependency closure (`--scope change-closure`) so unrelated
  rewrites never enter delivery; `--scope full-repository` and `arc replica
  export` remain explicit separate scopes. Admission stays strict and atomic
  without partial admission: an authorization refusal names the blocking event,
  origin, missing capability, whether the change's closure needs it, and the
  remedy (re-export scoped when outside; explicit grant or authority-native
  replacement when inside, never withdrawing published events to ship).
  Enrolling a publisher later or sending an identical held event again grants
  it nothing. See `arc guide rewrites-evidence` for resolution and diagnostics.
  Admission receipts bind each permission to its scope, recorded origin and
  full canonical event content digest. An event ID cannot transfer permission
  to another record. Conflicting event identities refuse the entire import.
  Operator policy replacement and admission share a publication lock. Admission
  revalidates enrollment after acquiring the format and publication locks;
  revocation before that boundary refuses without publishing or changing format.
  A published batch advances store format 7. An unpublished failure leaves its
  format stamp unchanged. A failure after publication reports publication state.
  Finding release, waiver, debt discharge and provisional corroboration use
  eligible graphs. Provisional obligations use the same local-first verdict
  history as approval: an eligible foreign claim creates no obligation beside
  an authoritative local judgment. Debt discharge retains its exact witness
  event for explain and every receiver projection.
  No foreign replica supplies review authority by default. A foreign verdict
  needs both admitted review-authority and current trusted_review_replicas
  membership to gate. Contributor and assumed-identity checks still apply.
  Recorded supersession history remains visible; foreign edges cannot replace
  a local refusal or settle a contested local graph. Review-input audits cannot
  discharge debt or corroborate provisional approval; debt-input cannot waive
  approval. A landing completion needs integration, and debt-input or waiver
  as well when it carries a member's debt; it never grants rewrite, so a
  replayed member's commits map to nothing without a rewrite event of their
  own. Status and check separate head coverage from gating permission.
  Historical closures remain facts; legacy events have legacy-unknown admission
  provenance, with no transport authentication invented for their claims.

  A store keeps its own repository ID as event provenance. `replica init`
  records the first replica and logical project ID. `replica pair` records an
  operator-named peer by its repository ID; that peer adopts the project only
  by importing the exported pairing event. Replica files contain identities
  and authority events, while checkout paths remain local to their store.

  The first replica holds integration authority. `authority offer` relinquishes
  it when the offer is recorded; the named replica acquires it when it imports
  the offer file. Export the recipient's replica events back to the offering
  store to report the acquisition there. Reclaim requests return from the
  recipient and leaves the origin blocked. The recipient imports the request,
  records `authority confirm-return`, and exports that confirmation. The
  origin reacquires authority only after importing it. A recipient that has
  forwarded authority cannot confirm its return.

  For provisional preparation, staging recovery, and authority settlement,
  see `arc guide replica-provisional`. For journal artifact bundles, see
  `arc guide journal-exchange`.
