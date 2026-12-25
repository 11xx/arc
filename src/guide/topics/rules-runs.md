  - `arc run dispatch` names exactly one subject: `--change <id>`, `--fork
    <slug>`, `--range <base>..<head>`, or `--journal <file>`. A round is its
    ordinal within that subject, so the loop of bounded rounds records on a
    fork, a bare commit range, or a journal artifact as readily as on a ledger
    change. A journal subject resolves as `begin --from-journal` resolves it
    and is recorded as given, with the digest of the body read then; after a
    kind transition its `supersedes` chain leads from either name to the
    other, and `run list` names the newest.
  - `arc run dispatch --intent` declares advisory work for one round until
    its recorded end. Repeat the declaration on a new round to revise it.
    `arc coordinate --overlap` compares declarations, proposals, recorded
    edits and resource demand. See `arc coordinate --help` for the format.
  - `arc run list --json` emits an `arc-run-list/1` object with `schema` and
    `runs`, an array in most-recent-dispatch order. Each row carries its
    subject, round, binding and terminal outcome; journal subjects carry
    `journal` and, when their journal resolves, `journal_lineage`. An empty
    list carries `runs: []`.
  - A lead can cite one operator ruling when revising a brief. Use
    `--caused-by operator:OLD_EVENT:FILE:QUESTION:sha256:HEX` with the exact
    previous brief event and the digest of the standing answer in
    `arc journal events`. FILE names a local discussion. The person question
    needs an explicit operator answer (actor operator or `--on-behalf-of
    operator`) and a recorded actor. Suggestions and prompts settle nothing.
    A changed or withdrawn answer needs a fresh settlement. Archived
    discussions retain their identities. A newer brief supersedes that
    correction. Imported records and historical reads preserve attribution
    without establishing a current local ruling.
  - `arc status CHANGE --get operator_corrections` shows each source,
    brief and assignment. Inspect `arc run list` or `arc coordinate` for
    individual dispatches. Name the exact change and brief event at
    dispatch. Missing or conflicting bindings and unmatched briefs leave
    receipt unknown. A resumed executor has a separate dispatch. Its
    recorded intent belongs to that round even after a correction.
  - `arc run correction` records a declared lead's evidence ID against
    the exact current brief, dispatch and binding. Record delivered for
    a reported send (unconfirmed), acknowledged for reported receipt,
    and result with the completed ending ID for separate evidence that
    the result used this brief. Reports of delivery or acknowledgement
    require an open dispatch. An ending on the prior assignment stays
    stale without result evidence. Even a current assignment leaves the
    result brief unconfirmed until reported. Arc sends nothing, infers no
    compliance and grants no permission. See `arc run correction --help`.
  - `arc run bind <dispatch> --executor-harness <h> --executor-session <id>
    [--handle <handle>] [--forked-from <session>]` records which backend
    session executed a dispatch, at any time after it, its ending included.
    The global `--session` names
    the caller; the binding names the executor. A dispatch has one binding:
    the same values again record nothing and print the event already held,
    and different values refuse. An empty value, a placeholder, whitespace, a
    harness carrying `:`, and a session id given as the harness refuse. A
    follow-up or resume is its own dispatch with its own binding, so two
    dispatches bound to one executor session are two spans of one
    measurement scope. `run list` shows each binding, or `unbound`. Distinct
    complete tuples arriving by import remain a binding conflict, with each
    tuple visible in text and in `binding.conflicts` in JSON. Equal imported
    tuples are harmless duplicate observations. Rebinding a conflicted
    dispatch refuses; no tuple establishes an exclusive assignment.
    Binding identities carry no `/`, `\` or `~` (except canonical
    `t3-thread://v2/<env>/<child>` links held in `handle`); a refusal names
    the field and a fixed reason without echoing a private locator. A held
    locator refuses binding retries and run listings with a fixed diagnostic.
    Cost reads qualify the affected assignment and preserve readable session
    figures. Imports and exports refuse nonportable bindings while
    preserving ledger events.
    `--forked-from` names the session in the executor's harness whose
    history it began as a copy of, and follows the validation and retry
    rules of `--executor-session`. Fork origins participate in binding tuples.
  - `arc run bind <dispatch> --t3 <link>` resolves `executor_harness`,
    `executor_session`, and canonical `t3-thread://v2/<env>/<child>` `handle`
    from the local T3 projection (`T3CODE_HOME` or `~/.t3`) using a single
    read-only SQLite query and writes an ordinary `RunBound` event without
    writing `RunDispatched` or auto-binding. `<link>` accepts
    `t3-thread://v2/<env>/<child>` or `t3:<child>` and conflicts with
    `--executor-harness`, `--executor-session`, and `--handle`. It populates
    `parent_session` only for same-harness `provider_native` children and
    `forked_from` when recorded in the projection, and refuses cleanly when
    no T3 store exists, `sqlite3` is missing, the environment ID mismatches,
    the child thread is absent, the native session is unprojected or
    unsupported, or multiple distinct native sessions match. When a local T3
    store exists, `arc run list` and `arc progress` surface non-authoritative
    (`authoritative: false`, `basis: "t3-projection"`) advisory delegate
    entries with exact `arc run bind` hints; outside T3 they stay silent.
  - A lead that spawns a native child, a Claude Agent-tool subagent or a
    Codex `thread_spawn` thread, records it by hand as a run: `arc run
    dispatch --change <id> --route <route> --worktree <path>` before it
    spawns the child, `arc run bind <dispatch> --executor-harness <h>
    --executor-session <child> --parent-session <parent> [--executor-role
    reviewer]` once the child's id is known, and `arc run end` when it
    returns. A Claude subagent is named by the agent id the Agent tool's
    result names; tapes reads its recording, held under the parent's, as
    `<parent>::<agent>`. A Codex child is named by its own thread id, and its
    recording must name the parent as `parent_thread_id`. The pinned reader
    must find exactly one recording naming both, or the binding refuses with
    a fixed reason that echoes neither: the parent does not resolve, the
    parent records no such child, the child's recording is not in the store,
    or it names another parent or none. A child is
    never named `<parent>::<agent>` in `--executor-session`.
    `--executor-role` is `implementer`, the default, or `reviewer`, on any
    binding. `run list` shows `parent=` and `role=`, and JSON rows carry
    `binding.parent_session` and `binding.role`. A resumed child is a further
    dispatch bound to the same child, so its runs are its spans. Binding
    still attributes by the ledger alone, never by timestamp proximity.
