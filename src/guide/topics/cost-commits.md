  - `arc run cost show --commit <rev> [--json]` answers for a commit, which has
    no cost of its own. Git resolves the revision (or, when the revision is
    missing from Git, the admitted history rewrite map follows it to its
    surviving commit), and the commit maps to the one change that owns it by
    the shared own-commit rule used by `cost show --commit`, `cost note` and
    `cost evidence`. A change's own commits are those of its current patchset
    range (or its landed range when closed by a landing, `arc guide
    change-landing`), plus its integration commit, less the commits of every
    standing (open or integrated) change below it in a stack. A change is
    below another when it is open or integrated, does not share the upper
    change's head, and its standing head, integration commit, rewritten head,
    or anchored earlier head/base lies strictly inside the upper range; a
    change closed without integration is below nothing, and changes sharing
    one head or overlapping without stacking exclude nothing from each other.
    Lookup checks own current commits first, then own replayed landing commits
    (`replayed`, under the same stack exclusion), then admitted history
    rewrites (`rewritten`, naming `successor`), then earlier replaced
    patchsets (`earlier-patchset`). A commit that several changes still own is
    refused, naming them. The view embeds the change's `arc-cost/1` document
    unchanged, adds the commit, its position ("2 of 3 commits") and its
    sibling commits (the change's own commits), and states that the change's
    figures are shared by those commits and that none is per commit. Each role
    trailer on the
    commit lists the sessions recorded for that role. `Implemented-by` lists
    the sessions bound as implementer to the change's runs whose route
    model, effort and a prefix naming the executor's harness dropped, equals
    the trailer's model. `Reviewed-by` lists
    the sessions bound as reviewer on the same terms, and the sessions,
    bound or not, whose events give them the reviewer role, and `Planned-by`
    and `Orchestrated-by` those whose events give them the orchestrator
    role, whose own model equals the trailer's: the models the session's
    own events, or a subject recorded on its behalf, declared in that role,
    else the one model its recording says served it, effort dropped, never
    the invoker's model on an event recorded on its behalf. Each session
    matched by its events names its `model_source` (`events` or
    `recording`). A session in that role of the trailer's harness that no
    source gives a model is listed in `unestablished` as unmatched, `no
    model of its own is established`, rather than matched by a guess. A
    matching session's figure is its whole figure, shared exactly as the
    change view shares it, with the change's share beside it when the view
    divides the session, and its `status` is the word the change's table
    gives its row (`complete`, `subtotal`, `split ×N`, `unmeasured`, ...);
    `measurement` keeps whether the reader's counters cover its recording.
    A trailer no recorded session answers, such as a
    person's or another model's, reads `no session recorded` when no
    session is unmatched, never zero. A commit no change records answers
    `no change records this commit`, shows no figure and succeeds. The lookup
    reads every change's state and follows the aggregate read rule: each
    change whose state cannot be read or whose recorded commit history is
    missing from this repository is named with its cause on stderr, and the
    command still succeeds. Such a change might record the commit, so a lookup
    that skipped one never answers a plain no-match: it names the unreadable
    changes or changes with missing commit history, with `lookup.status`
    `unresolved`. A match found beside one is still shown, with
    `lookup.status` `may-not-be-unique` and a line saying so.
    `lookup.unreadable` lists unreadable changes, `lookup.missing_history`
    lists changes with missing commit history when any exist, and a lookup
    that read every change and history carries no `lookup`. `--json`
    emits `arc-cost-commit/1`, wrapping the embedded `arc-cost/1`. A price
    never enters a commit message: a figure is incomplete while a session
    runs, and no session's spend has a per-commit split.
  - `arc run cost note <change|commit> [--all]` writes that commit view as a Git
    note on each own commit of the change, under `refs/notes/arc-cost`, so
    `git log --notes=arc-cost` shows cost beside history. A note is a cache
    of one read, never a source: the ledger and its retained facts stay the
    truth. It opens with the time it was read and the reader revision, keeps
    every figure with its quantity kind, accounting basis, status and
    reasons, labels a dollar figure a harness-calculated estimate on the
    basis shown beside it, and says the figures are shared by the change's
    commits. It carries no commit subject or change title. For unmeasured
    T3 delegates it gives only the advisory count across associated threads,
    without a bind command or thread link. A line containing a path separator,
    tilde or control character fails the portability check for retained cost
    facts. The refusal names the section and line number without quoting the
    line. Rerunning replaces each note with a newer
    read, so a figure written while a session was still running completes on
    refresh. `--all` refreshes every commit that already holds an arc-cost
    note, wherever a newer read changes its text beyond the opening time,
    and leaves the others as they are; a noted commit no change records
    keeps its note. Within a refresh, changes with identical session spans
    and events can share one measurement of an unchanged recording. Each
    change still checks its own retained evidence, liveness and prices.
    A commit target or a noted commit is located as `cost show --commit`
    locates it: a target whose change has missing commit history is refused, a
    commit target no readable change with complete history records is refused
    naming the gaps, a noted one is left as it is with them named, and a note
    written from a match found beside an unreadable or missing-history change
    carries the same `may not be unique` line. The notes ref is local: arc
    never configures it for push, never adds it to a refspec and never pushes
    it. The command records no ledger event.
