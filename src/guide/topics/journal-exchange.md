JOURNAL EXCHANGE BUNDLES
  Journal artifacts travel between paired replicas as a versioned bundle:
  each body, the events recorded about it, its digest, the exporting replica,
  and every artifact the selection references by filename. An import is
  all-or-nothing within each artifact: bundle integrity is validated before
  anything is written. Journal bundle checksums retain event field order and
  opaque payload tokens, excluding formatting whitespace.
  Import refuses duplicate events within a bundle before writing anything.
  See `arc journal import --help` for how events are compared.
  An artifact with an unsupported event is held back in full, naming the event
  kind and its journal-events schema. Artifacts that
  reference a held-back artifact are held back too, retaining the reference
  closure. Other artifacts are admitted. A receipt covers only admitted
  artifacts; every import retries the held-back artifacts.
  Deduplication includes understood physical log records rejected by state
  replay.
  Storage tiers must agree for a held artifact. Appended sections are keyed
  by their recorded event identities. Each answer append has its own identity,
  including answers to reopened questions that repeat a choice. A prefix
  revision retains the longer body; concurrent appends merge as a union ordered
  by event timestamp, then
  event ID. The base and shared blocks must match byte for byte; divergence
  refuses the whole bundle, naming both digests and the first differing block.
  An absent artifact lands in the storage the bundle records. Events and
  appended blocks keep their recorded provenance. A live claim arriving on
  an artifact a live local claim holds is reported as a contest naming both
  replicas, and nothing on either claim's behalf is recorded. Importing the
  same completely admitted bundle twice changes nothing; the receipt names
  the source replica and bundle digest. An interrupted write retains a prepared transaction with
  the bodies, event log, and receipt. Every journal write, including provenance
  repair and spool promotion, refuses a pending import and names its bundle
  digest and the remedy: `arc journal import <bundle>`, or `arc journal
  --global import <bundle>` when the global journal holds it, including a
  global write or promotion run from a project checkout. Reads stay allowed.
  Import completes the transaction before comparing revisions. Recovery refuses
  to overwrite unexpected body or event-log changes after preparation.
  A dry-run requires the pending exchange to be completed first.
