  - `arc run cost evidence <change|journal-file>... | --all` writes the evidence
    `cost show` divides its sessions by to standard output, as a
    `tapes-attribution-evidence/1` file (UTF-8 JSON Lines) that `tapes usage
    SESSION --evidence FILE` reads, or with `--output-dir DIR` into a
    directory of such files that `tapes usage SESSION --evidence DIR` reads,
    so tapes gives arc's figure wherever arc's ledger exists. It takes `cost
    show`'s selection, read the same way.
    Export `--all` for exact figures: a participant's division rests on every
    piece of work it took part in, not only the selected one. The first line
    is the header, with producer `arc/<version>`. A session `cost show` gives
    a figure writes the evidence that decides it, every record at tier
    `bound`: an executor the ledger gives one run, one `binding` with no
    span, the whole session; an executor with several runs, one `binding` per
    run with a `span` from the dispatch to its recorded `run end`, or to the
    header's `written_at` while the run has none, and the run's role; a
    participant divided by its own events, one `event` per event with the
    role its kind gives it; a participant acting on one piece of work, one
    `binding` with no span, with its role when its events give it exactly
    one. A participant the ledger does not divide, because an event recorded
    on its behalf names an item, or because a ledger record could not be
    read, writes nothing, as does a session `cost show` names without a
    figure; standard error counts both. Each record's work is `label`, the
    change id or journal artifact as `cost show` names it (a dispatch for an
    unselected journal artifact carries its portable bare filename when
    available, never a local path, falling back to its dispatch identity
    otherwise); `commits`, the
    commits the change made itself by the shared own-commit rule (`arc guide
    cost-commits`), in full, left out for a change that has none and for an
    artifact; and `repository`, the `origin` remote URL
    without its user information, query or fragment, left out when there is
    none or it names a place on this machine. Where a dispatch records
    both the session that made it and the executor it bound, one `lineage`
    record per distinct pair is written at the earliest such dispatch, with
    the binding's handle as `label` and the work as `subject`; a native child
    is linked by its recording and writes none. The `lineage` lines come
    first, by time, parent and child, then each session's bindings and events,
    by session, time and work. Two exports of an unchanged ledger differ only
    in `written_at`, which also ends each span of a run still open. Evidence
    tapes would stop reading before its end is refused and nothing is
    written. Standard output carries one file, of at most 10,000 records
    after the header; a longer export is refused naming `--output-dir`.
    `--output-dir DIR` takes an absent or empty directory, checked before the
    ledger is read, writes `evidence-0001.jsonl`, `evidence-0002.jsonl`, ...
    into it in name order, and leaves standard output empty: each file is the
    header, one `written_at` for all, followed by at most 10,000 records,
    which keep the export's order and are never split. Evidence that would
    need more than the 1,000 files tapes reads from a directory, or that holds
    a line longer than 256 KiB, which no file holds whole, is refused either
    way. The files are written beside DIR and moved into place together, so a
    failure leaves DIR as it was. Standard error summarizes the sessions
    written, the records by kind, the commits that still appear under several
    labels, the sessions without a figure, the sessions the ledger does not
    divide, the runs still open, changes with missing commit history when any
    exist (beside per-change warnings), and with `--output-dir` the files
    written.
    Every session is measured as `cost show` measures it, and the command
    records no ledger event.
