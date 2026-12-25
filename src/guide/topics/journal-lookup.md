  Shelve a discussion with journal archive FILE --unresolved --note REASON.
  Use journal position FILE --archived to argue there, and journal unarchive
  FILE to restore storage. Terminal resolution remains terminal unless
  explicitly reversed:
    arc journal consume FILE... [--kind KIND] [--outcome done|discarded|superseded]
        [--note TEXT] [--decision FILE] [--drop-questions]
        [--acknowledge-claim ID]... [--dry-run]
                         Consume one or more artifacts so they leave `open`.
                         More than one file requires `--kind`; every selected
                         artifact is validated (kind, existence, consumption,
                         questions, claims) before any event is written.
                         `--dry-run` previews exact files, kinds, and outcome
                         without writing.
    arc journal reopen FILE... --reason TEXT [--dry-run]
    arc journal reopen --session ID --since TIME [--until TIME]
        --reason TEXT [--dry-run]
    arc journal reopen FILE --consumption ID --reason TEXT [--dry-run]
                         Reversal preserves both events. Structural handoffs
                         (transition, begin --from-journal, global promotion)
                         stay protected. Explicit filenames reverse all active
                         consumptions, or one exact ID on one local project file.
                         The session form skips files with active consumptions
                         outside that session or inclusive window (RFC 3339 or
                         journal stamp). Preview with --dry-run. Ordinary file
                         and session selectors also support --global.
    arc journal consume --kind KIND --disposition FILE --dry-run
                         Preview an exact local selection. See journal consume
                         --help for evidence, claims and explicit --apply.
    arc journal park FILE [--reason TEXT] [--dry-run]
    arc journal unpark FILE [--reason TEXT] [--park-id ID] [--dry-run]
                         Move any live actionable artifact to the later tier and
                         back without changing its file, kind, IDs, claims, or
                         history. `later` filings start parked and unpark to
                         primary. Consumed items are refused; `--park-id` rejects
                         stale concurrent transitions. Supports `--global`.
  Pending
  storage moves appear in journal doctor and must be retried before other
  writes; the retry validates the operation's paths and body digest.
  Archiving keeps every byte readable. To take content out of reach:
    arc journal relocate FILE... --to DIR --reason TEXT [--dry-run]
                         Move whole artifacts to a directory outside arc. The
                         body leaves the hot directory, the cold archive, and
                         any prepared transition copy; a `relocated`
                         tombstone keeps the file, destination, reason, and
                         digest, and readers report that fate. Open claims,
                         unfinished transitions or storage moves, and
                         unanswered questions refuse until acknowledged.
                         Exchange neither carries nor restores the artifact.
    arc journal redact FILE (--replace OLD --with NEW)... | --body-file F
        --reason TEXT [--dry-run]
                         Rewrite passages of a hot or archived body in place,
                         keeping its entries. The `redacted` event records
                         digests and the reason, never the removed text, and
                         exchange keeps the redacted revision on both sides.
  The event log keeps what events recorded, such as topics and titles; both
  commands change bodies, not the log.
  arc journal dir        The authoritative journal location for the project
                         you are standing in, honoring ARC_JOURNAL_DIR and
                         [journals.dirs]; the default path is only a default.
                         Read-only journal commands also resolve from the
                         journal directory itself; a write refuses there and
                         names the checkout it needs.
  Find a journal artifact from the project checkout, never by searching the
  filesystem: a filename belongs to its owning project's journal, and
  `--global` is a separate operator scope.
    known filename   `arc journal show <file.md>` reads hot then cold;
                     `arc journal discussion <file.md>` reads its tally
                     (`<topic>` creates one). Discovery rows print filenames.
    known entry      `arc journal show <entry-id>` prints one entry, its
                     artifact on stderr; `<file.md>#<entry-id>` checks it.
    another project  `<project>::<entry-id>` or `<project>::<file.md>` reads
                     by slug or label; `<journal-dir>::` names the directory.
    known topic      `arc journal show --latest <topic> [--kind <k>]`; bare
                     `show <topic>` reads newest live.
    no filename      `arc journal list [--kind <k>] [--active] [--archived]
                     [--filed [--session ID] [--stale N]]
                     [--inventory [--file F]]` covers `memories` (`--kind
                     memory --active`), `filed`, and `inventory`. `open` lists
                     actionable items; `questions` lists open questions.
    a path           `arc journal dir` (`--explain` names the source) only
                     when a path is required.
  arc claim <file.md>    Claim a journal artifact, the way a change is
                         claimed: a lease with a TTL, renewed by working it,
                         released with `arc claim <file.md> --release --outcome
                         paused|abandoned|expired`. `arc stage <file.md>
                         <stage>` records typed progress against it.
                         For claim, stage, and watch, a
                         bare .md filename held only by another known journal
                         is refused with its owning journal and project.
                         Artifact claims require a declared actor, harness,
                         and session. Renewal with --ttl replaces the lease
                         duration, measured from the renewal timestamp;
                         omission retains its current duration.
  arc journal checkpoint <file.md> --body-file -
                         Where the work stands and what a successor should
                         read, appended to the artifact and recorded with a
                         digest of the block. `--next`, `--gate`, and
                         `--blocker` carry the structured half; `--supersedes
                         <checkpoint-id>` corrects an earlier one without
                         hiding it.
  arc journal evidence <file.md> --body-file -
                         Add a finding, an option, or a revised section to a
                         live item of any kind instead of filing a successor:
                         an append-only block under a heading naming its id,
                         writer, and time, recorded as an `evidence` event.
                         `arc journal show` prints it, `arc journal list --filed`
                         counts it per item, and it is recorded activity, so
                         it keeps an open item from going stale. It states no
                         stance and never enters a stance tally; argue a
                         discussion with `journal position`, and replace a
                         recorded field with `journal correct`. A consumed
                         item is closed: file a successor.
                         Use `--source <spec> --item-key <key>` to bind a
                         finding to its origin. A retry returns the original
                         artifact, disposition and evidence ID, even on
                         another target or after archive. Changed payloads
                         refuse. A prior filing answers for itself. See
                         `arc journal evidence --help` for payload rules.
                         Inspect `--relation` with `arc journal reconcile FILE --history`.
                         Structural position headings in evidence refuse;
                         fenced and indented examples are prose. Evidence and
                         position check target availability before reading the
                         body and again under the transition lock. Question,
                         answer, suggestion, retraction, and checkpoint writes
                         use the same two-stage target preflight.
                         Evidence cannot be appended in cold storage; use
                         `journal unarchive` before appending. `--title`
                         names the block after the heading's writer and
                         time, and `journal append` is the same command
                         (arc guide journal-references).
  arc journal verified <file> [--note <text>]
                         Record a source check at the head of the checkout it
                         was made in: the project anchor, or a fork's own
                         head recorded with the fork as its scope.

  For `arc explain`, `arc catchup`, `arc workspace backlog`, `arc stats`,
  and project queue semantics, see `arc guide journal-queues`.
