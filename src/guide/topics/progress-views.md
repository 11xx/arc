PROGRESS VIEWS AND RELATED SERIES
  One report prints in three forms. The default is a view for a person. A
  series is its title, a bar of twenty cells shared in proportion between
  the complete, in-flight and remaining items, and one line per item: a
  mark, the id and title, then the stage and beside it the change, or the
  revision and age of the integration; a change of another project prints
  as `<project>::<change>`, and a dispatch as `dispatched to <subject>
  <age>`, `unbound` when no session is bound. The marks are `✓` complete,
  `○` open, a circle that fills from `opened` to `reviewed`, `×` dropped or
  closed, `÷` split and `?` unknown. An open item that waits reads
  `waiting` with a `?`; any other item that waits keeps its stage with
  `waiting` beside it. The question's heading takes a faint line under the
  title, and the bar counts the waiting items. The view names a series by its topic
  and gives a past time as an age; the title of an item past `open`
  continues on the next line when wider than the column before its stage,
  and nothing is cut. It is painted only when standard output is a terminal,
  `NO_COLOR` is unset or empty and `TERM` is not `dumb`; its words are the
  same unpainted. `--plain` prints every recorded fact as line-oriented text
  that is never painted, with filenames, change ids and full times, each
  series under a `==` header line. `--json` prints the versioned shape. A
  reader that acts on the report takes `--plain` or `--json`.

  See `arc guide settlement`.

  A report reads one event log per journal it shows and reduces only the linked
  changes; finding a stage starts no Git process of its own. So what it
  reads follows its series, linked items and related series. Git runs to
  locate a project and open its ledger, and wherever reducing a linked
  change does, as when the ledger checks a reused base pass. Opening a
  ledger, which happens only for a project with a linked item, pays the
  store's shared cost once: its repository-wide records, the import batches
  among them, which grow with the ledger. Dispatches are read from those
  records. Each other project an item links into or a related series lives
  in opens its ledger at most once per report, and the registry is read
  once, only when an item or relation names another project. A ledger of
  this project that cannot be read fails the report, puts its project among
  `arc workspace progress`'s failures, and makes a related series
  unavailable.

  Related series. `arc progress relate <series> <project>::<series>` records,
  in this journal only, that a series relates to one in another registered
  project, named by slug or label as other cross-project journal references
  are; `unrelate` with the same arguments removes it here. The same call in
  the other project makes it mutual; until then the block names the relation
  directly under its header as `one-sided`. Each related series then prints
  after the local ones in compact form, in `--plain` under a `--` header
  line: its counts, last integration and in-flight items, read from that
  project's journal events and ledger, and the ledger of each project its
  items link into. A related journal that cannot be read prints one line and
  fails nothing. Relations share no items and roll up no percentage.

  `arc progress retire <series> --by <conclusion>` records the series as
  `consumed`, outcome `superseded`, naming the conclusion as what resolved
  it, and the journal's inventories show the conclusion as its successor.
  `--by` and `--follows` take a bare filename of this journal; a path,
  another journal's reference or a symbolic link is refused. A retired series
  leaves the default listing, stays readable by name, and refuses every
  `arc progress` edit. As for every consumed artifact, the journal's
  amendments still apply: `arc journal correct` replaces its recorded title,
  which the report then shows, and `arc journal retract` withdraws evidence
  or a position filed on it. `arc workspace progress` prints every registered
  project's active series in the same three forms, and says whether a
  relation is mutual from the series it read itself: absent only when the
  related series was not read by that command. `--json` prints
  `arc-progress/1` and `arc-workspace-progress/1`. `arc workspace report`
  and `arc workspace watch`, given `--progress`, carry the same series per
  project as `projects[].progress`, for a page that draws the workspace,
  each project read alone, so no relation's `mutual` is filled there; a
  series that cannot be read is a failed `progress` component there.
