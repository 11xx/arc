KEEP WHAT THE WORK DISCOVERS (mid-change, before it is lost)
  arc keep --kind rejected   --body "<why it failed>" --evidence "<what showed it>"
  arc keep --kind verified   --body "<the premise checked>"
  arc keep --kind constraint --body "<what must be respected>"
  arc keep --kind hypothesis --body "<believed, not established>"
  arc keep --kind verified   --body "<premise>" --cites <event> (repeatable)

  Compaction is lossy compression chosen by something that does not know what
  will be needed. The session doing the work does. A fact filed here is in the
  ledger, so there is nothing for it to survive: `arc catchup` hands it back to
  a compacted or cold successor.

  File the moment a premise is checked or an approach is abandoned. A rejected
  approach is the highest-value kind and the least likely to be re-derived:
  a cold session will cheerfully try it again. Keep the kinds honest: a
  hypothesis recorded as verified is worse than not recording it.

  `--cites` names a verification, verdict, finding, disposition, or earlier
  kept fact on this change that the fact rests on. It is checked when the
  fact is kept: an id naming nothing on this change, or another kind of
  event, is refused. `--evidence` stays free text and a claim either way.

  Selectivity is the point. Filing everything rebuilds the transcript this
  exists to replace, at higher cost and in an append-only record.

  Tool and workflow friction discovered during work is filed where it happens
  into the owning project's journal, from any directory (including outside Git):
    arc feedback <project> --body-file - [--key <slug>] [--title TEXT]
                           [--route local|upstream|operator|delegate]
    arc feedback <project> --list [--json]
  `<project>` resolves through the workspace registry; an unknown name refuses
  and lists registered projects. Reports use the `feedback` journal kind with
  the default `feedback` scaffold unless `--no-scaffold` is given, remain
  private, and travel through journal exchange. When `--key <slug>` matches an
  open `feedback` item in `<project>`'s journal, an evidence block is appended
  instead of filing a duplicate. `--route` records where the finding belongs
  (`local` default on creation, `upstream`, `operator`, or `delegate`).
  `arc journal open` lists `feedback` apart from open work and unbuilt
  proposals; triage with `arc journal transition` into `feature-request` or
  `todo`, or `arc journal consume --outcome discarded`.
