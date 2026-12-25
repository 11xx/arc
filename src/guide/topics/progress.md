PROGRESS
  `arc progress` (alias: `arc series`) answers "where does this series of work stand?" for whoever
  asks. `status`, `check`, advisories and hooks never print series
  summaries; `catchup` shows a compact active-series overview pointing to
  `arc progress`, and opt-in `proof = required` items in active local
  series surface in readiness as `items-unproved` until covered by a
  discriminating probe. The
  journal's own history, read by name (`arc catchup --journal` and
  `arc journal events`), lists item edits as the journal events they are.

  A series is a journal artifact of kind `progress`, written by
  `arc progress start <topic> --title T [--follows <plan>] [--proof required|none] [--item T]...`.
  It needs no plan; `--follows` records the one it follows. Its items are
  journal events on it, one per edit, each with its time; nothing is
  rewritten. Items have short ids (`i1`, `i2`, ...) that survive renames.
  Edits, each one call on `<series>`, named by filename or topic:
    add <title> [--before|--after <item>] [--from [<project>::]<file>] [--wave W] [--on REF]... [--proof required|none]
    add --from-tsv <file|-> [--dry-run]
    rename <item> <title>                   move <item> --before|--after <item>
    drop <item> --reason R                  done <item> [--by <artifact|cp>] [--note N]
    reopen <item> [--note N]                link <item> [--item <item|series:item>]... [<project>::]<change>
    unlink <item>                           proof [<item>] <required|none> [--item <item>]
    source <item> [<project>::]<file>       unsource <item>
    waves add|rename|move|remove ...        wave <item> <wave>
    unwave <item>                           depend <item> --on <ref>
    undepend <item> --on <ref>              wait <item> <discussion> --question Q
    unwait <item>                           split <item> --into T --into T... --reason R [--wave W]
    transfer|defer <item> --to [<project>::]<target> [--wave W] --reason R
  Items take no generic correction; each edit has its reversal. `reopen`
  undoes `drop` and `done` alike, for any item; a reopened linked item reads
  its derived stage again. A rename is undone by another rename, a move by
  another move, a link by `unlink`, a wait by `unwait`. A split or transfer
  is final: `split` replaces an item with new parts, and `transfer` (aliased
  as `defer`) moves it to another local or cross-project series while
  preserving title, `--from` source, active change link, and matching wave
  (reverse a transfer by transferring back). A dropped, split, or transferred
  item stays visible and leaves the count.

  `done` is for an item no change carries; a linked item's stage is the
  ledger's. Optional `--by <target>` on `done` cites the resolving bare
  `conclusion` or `decision` filename of this journal, or a recorded
  checkpoint name of this repository's ledger.

  Bulk import. `arc progress add <series> --from-tsv <file|-> [--dry-run]`
  adds items atomically from UTF-8 tab-separated rows (skipping blank lines
  and `#` comments; `-` reads stdin). Columns are `title`, `source`
  (`[project::]file`), `wave` (declared), `depends` (comma-separated
  existing, intra-file `i<N>`, `<series>:<item>`, or
  `<project>::<series>:<item>` refs), and `proof` (empty, `required`, or
  `none`); an optional header row maps columns by name (requiring `title`),
  and omitted trailing columns default to empty. Every row and dependency
  cycle is validated before writing; any error or empty file refuses the
  whole import naming each error. `--dry-run` validates without writing and
  prints prospective ids and attributes. Imports emit standard `item-added`
  and `item-depended` events.
  `source` (and `--from` on `add` or `start`) binds an item to its originating
  journal artifact (`todo`, `feature-request`, `plan`, or `handoff`), either a
  bare filename in this journal or `<project>::<file>` in another registered
  project; `unsource` removes it. The report derives whether that source is
  `open`, `consumed`, `archived`, `absent`, or `unknown` (unreadable foreign
  journal) and flags drift only when a `done` or `integrated` item's non-plan
  source filing remains live and `open`.
  `arc begin <slug> --item <series>:<item>` (repeatable across one or more
  series) links when the change opens, checking every item before anything is
  written and refusing duplicates or items linked to open/integrated changes;
  `start` ends by naming that call. When linked items carry open actionable
  `--from` sources pointing to one artifact, `begin` propagates it as
  `--from-journal` if none was passed; two or more distinct open actionable
  sources refuse naming them so the caller chooses via `--from-journal`. An
  explicit `--from-journal` must agree with the items' recorded sources.
  On an unlinked `open` item, the report surfaces live advisory pre-change
  ownership (`claimed`, with `◈` in the terminal view) when either a live
  `arc journal lane open --item <series>:<item>` targets the item or an active
  `arc claim` holds its `--from` source artifact; the `claimed` count overlaps
  `open`. `link` attaches one or more items of a series to a change of this
  project or `<project>::<change>` of another registered project (pass extra
  items with repeatable `--item <item>`; comma-separated lists are refused;
  every item validates before any event is written). Multiple items across one
  or more series may link to the same change, and each derives its stage from
  that ledger. An unregistered project, or a ledger of it
  that cannot be read, makes that item `unknown` and fails nothing. A link
  replaces an item's link only when that change closed without integrating,
  judged from the ledger holding it, and only while the link is still the
  one the command read.

  Opt-in per-item proof enforcement. A series defaults to `proof = none` and
  imposes no extra check unless opted in via `start --proof required`,
  `add --proof required`, or `proof <series> [<item>] required|none`.
  A standing item's effective mode is `item.proof.unwrap_or(series.proof)`:
  an item on a `required` series may opt out with `--proof none`, and one on
  a `none` series may opt in with `--proof required`. Proof checking is
  local-journal-only: readiness inspects only active, unretired progress
  series in this project's journal; items in other projects' series are never
  proof-checked. When no local journal directory or `events.jsonl` exists yet,
  no series exist and nothing changes; historical and as-of replays without a
  live checkout skip the local-journal check. When the local journal cannot be
  resolved or exists but cannot be read or parsed, readiness fails closed with
  exit 23 (`items-unproved`) and records the reason in `proof_check_error`.
  When an open change is linked to any standing local item
  requiring proof, readiness requires at least one discriminating acceptance
  probe on the current patchset's brief bound to that item (`arc brief --for`
  or `--probes-json` `items`; `arc guide probes`). Until covered and
  discharged, `arc check` and `arc land` refuse with exit 23
  (`items-unproved`, after exit 12 and before exit 4), and `status`, `check
  --json`, and `show --json` list `unproved_items`. After integration,
  `arc progress` and `arc milestone` report `proof` (`required` on the series),
  `proof_required`, `proved`, and `proved_by` in JSON, `[proof: required]` on
  headers/overrides, and `proved by <probes>` in terminal and `--plain` output.

  An item waits on a person through a journal question: pose it on a
  discussion (`arc journal question`), then tie it to the item with
  `wait <item> <discussion> --question <id>`. The discussion is a bare
  filename of this journal and must hold that question, still open for a
  person; both are checked before anything is written. The wait is derived,
  never cleared by hand: while the question is open the row carries it
  (file, id and heading) and the series counts it as waiting, and once the
  question is answered the row shows nothing of it. A wait leaves the stage
  as it is.

  Stages. Unlinked: `open`, `done`, `dropped`, `split`, `transferred`. Linked, as the
  change's own events in the ledger holding it record it: `opened`;
  `snapshotted` (a patchset is recorded); `verified` (at the newest
  patchset's head at least one gate has a recorded run and every gate's most
  recent run there is a pass; a run that was not admitted is passed over, and
  a failure recorded after a pass takes it back to `snapshotted`);
  `reviewed` (a verdict is recorded on the newest patchset, shown with the
  rounds that asked for changes); `integrated` (with its time and revision);
  `closed` (closed without integrating); `unknown` (no such change). A stage
  is what the ledger last recorded, never a live judgement, so it can lag
  the change but never run ahead of it; `arc status <change>` is the live
  reading. So work done outside the ledger shows only once it is recorded:
  a review round run outside arc shows when its verdict is recorded
  (`arc review <change> --verdict changes-requested --cause <cause>
  --on-behalf-of <reviewer>` per round), and an executor that commits
  without `arc snapshot` leaves its item at `opened`. The report also names who holds a live claim on the
  change, and, for a change in flight, the newest run the ledger records
  dispatched against it with no recorded end (`arc run dispatch`, `bind`,
  `end`): to whom (the represented subject, else the route), when, and
  whether a backend session is bound. That is the ledger's record of a
  dispatch, not a reading of whether the run is alive; no runner is asked.

  The share complete is a count: integrated and done items over the items that
  stand, printed as counts first and one percentage after. No estimate of
  time, no weighting. The report also says how many items were declared at
  the start and how many were added, dropped, split and transferred since. The waiting
  count overlaps the others: an item that waits is also counted under its
  stage.

  Waves, prerequisites and readiness. A series may declare ordered waves
  (`start --wave <id>[=<title>]`, `waves add|rename|move|remove`) and assign
  items (`add --wave`, `wave <item> <wave>`, `unwave <item>`; `split` inherits
  its item's wave unless given `--wave`). Waves are advisory by default unless
  declared `--gated` (or the series starts with `--gated-waves`): a gated wave
  blocks its open items until every standing item in earlier declared waves is
  `integrated` or `done`. Explicit prerequisites (`depend <item> --on <ref>`,
  `undepend`) accept `<item>`, `<series>:<item>`, or
  `<project>::<series>:<item>` and refuse cycles at write time; a split
  prerequisite expands to its standing parts, a transferred prerequisite follows
  `transferred_to` to its destination, a dropped prerequisite stays
  unsatisfied until removed, and an unreadable foreign journal degrades that
  prerequisite to `unknown` without failing the report. Each row derives
  `readiness` (`ready`, `claimed`, `blocked`, `waiting`, `in-flight`,
  `complete`, or `inactive`) and `blocked_by`. `arc progress [<series>] --ready`
  prints only currently ready items (excluding claimed, blocked and waiting
  items), and `arc watch <series> --until item-ready|wave-done [--wave W]`
  waits on the workspace feed until a ready item or completed wave appears.

  `arc progress` / `arc progress list` (`--plain`, `--json`, `--ready`,
  `--all`) expand incomplete series and collapse 100%-complete unretired
  ones (`--all` or `--plain` expands); `arc progress <series>` reads one
  (retired too). Open person questions follow.

  For terminal/plain/JSON rendering, reading costs, related series, and
  workspace rollups, see `arc guide progress-views` and `arc guide settlement`.
