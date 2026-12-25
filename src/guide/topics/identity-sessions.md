  Claude Code's Remote Control supplies `CLAUDE_CODE_BRIDGE_SESSION_ID` to
  connected tool shells. For a resolved session, `arc env` also reads
  `T3CODE_THREAD_ID` verbatim (never percent-decoded) together with
  `<t3_home>/userdata/environment-id` (`T3CODE_HOME`, active `ARC_SANDBOX`
  `/.t3`, or `$HOME/.t3`) using plain file I/O with zero database queries to
  derive `ARC_SESSION_LINK=t3-thread://v2/<env>/<thread>`. Thread and
  environment identifiers must be non-empty and free of `/`, whitespace,
  control characters, `<`, `>`, `'`, and `"`. When `T3CODE_THREAD_ID` is
  valid but `userdata/environment-id` is missing, unreadable, or invalid,
  `arc env` reports that the environment is unknown and never emits an
  env-less `t3-thread://v1/...` link, because env-less links resolve against
  the wrong machine's store after replica sync. A resolved T3 link takes
  precedence over Claude's Remote Control link; when both exist on `claude`,
  `arc env` exports the T3 link and prints the Claude Remote Control URL as
  a comment. When no T3 link resolves (either absent or unknown environment),
  a resolved Claude harness exports its Remote Control link when present, and
  otherwise `arc env` unsets `ARC_SESSION_LINK`. A derived `session_link`
  stays in ledger and journal custody (including signed operator replicas);
  Arc never projects it into Git commits, contribution trailers, changelogs,
  or forge text. `PatchsetAdded.thread` remains declared-only and is never
  populated from `T3CODE_THREAD_ID` or `ARC_SESSION_LINK`.

  `arc env` detects a harness by the session variable it exports; not every
  harness exports one. Antigravity tool shells export the native conversation
  in `ANTIGRAVITY_CONVERSATION_ID`. Its T3 recording store follows
  `T3CODE_HOME` (default `~/.t3`). When an Antigravity recording carries effort
  as a trailing `-low`, `-medium`, `-high`, `-xhigh`, or `-max` suffix on the
  model id with no separate variant, arc splits it into `<model>#<effort>`. A harness exports its session id into the processes it
  starts, so when several harnesses' variables are present it is the nearest
  ancestor that exported one that owns this process: a pi run inside a Claude
  Code tool shell reports pi, not the shell's claude. Where the ancestry names
  no single owner the ambiguity is reported and no harness, session, or model
  is set, rather than choosing by variable order; an ancestry that cannot be
  read, or that shows no exporter, says why beside the ambiguity. It reads that harness's own
  session store for the model, honouring the store's own override:
  `CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `PI_CODING_AGENT_SESSION_DIR`,
  `PI_CODING_AGENT_DIR`: before the default under `$HOME`, and reports
  whether the store corroborates the exact canonical session id. An id the
  store does not hold is uncorroborated. An ambiguous or unreadable lookup,
  one that resolves to a recording under another id, a recording file named
  for one session that records another, and an unread subagent lineage are
  unresolved and name their reason, both ids included: a failed lookup is
  never reported as absence, nor as the absence of subagents. An unreadable
  Claude subagent directory or child ending leaves the model unresolved and
  reports the read failure in `arc env` and events such as `arc begin`.
  Recordings and child metadata must be regular files; a FIFO is refused
  without waiting for a writer. A plugin child's ending must name the
  parent's native session; a foreign or absent identity leaves lineage
  unresolved and reports the identity failure.
  Every ledger, journal, and replica event naming a harness and session records
  the store's verdict (`session_resolution`, with bounded
  `session_resolution_reason` unless corroborated), kept separate from `model`
  and `model_unavailable`, whether detection supplied that identity or the
  caller declared it; `arc journal show --json` surfaces it under `recorded_by`,
  and journal and replica exports/imports preserve it while leaving older events
  without one unknown. An unreadable arc configuration leaves ambient detection off
  and says why on stderr. It exports the
  harness, session, and session link it establishes and explicitly unsets
  each it does not; the model is a comment and ARC_MODEL is always unset. Pi re-sets its
  live recording file, model, and reasoning level for each tool call, so those
  answer while `PI_SESSION_ID` is the acting session, and a Claude subagent
  shares its parent's session id. An unfinished child recording leaves the
  invoking shell's owner ambiguous even if the parent's recording is newer or
  `ARC_ROLE=lead` is set, so no model is named, and no other model stands in
  for it; the reason names each blocking child by the agent id and role its
  store records (three at most and then a count), names which stop evidence is
  missing (no completion timestamp, truncated parent notification history,
  or unreadable child metadata), and gives the explicit declaration route
  (`--model` or `ARC_MODEL` and `--actor`, recorded strictly as declared rather
  than observed). Claude Code exposes no evidence that distinguishes a
  subagent's tool shell from its parent's. Parent attribution is permitted only
  when every resolved child carries an authoritative stop event bound to the
  exact parent and child (a parent result, a matching task notification
  including killed tasks, or finished metadata with a usable timestamped
  ending). Writes emit this diagnostic once on stderr when model attribution is
  withheld, and `arc catchup --transcript` reports it under `Subagents:` and
  `transcript.lineage_diagnostic`. For a corroborated Claude recording without a
  model selection, `arc env` and write-time model resolution re-read every
  50 ms for up to 1 second to allow the model-bearing record to reach disk.
  Other store answers return immediately. A missing recording and a
  recording still without a model after the wait each receive an explicit
  diagnostic in `arc env` and on writes (`model_unavailable` on ledger,
  journal, and replica events plus a once-per-invocation stderr warning for
  store-backed or live lookup failures). A subsequent write once a model is
  available records the model cleanly with no `model_unavailable` field. A recorded model that is a placeholder or a session id names no
  model: the diagnostic names the value and no write records it, and a live
  Pi value of that kind leaves the recording to answer. A live Pi variable
  that is set but not valid Unicode is unreadable, not absent: no model is
  named, since the recording may predate the turn in flight, and the
  diagnostic names the variable. Lookup reasons carry tapes' structured
  failure causes directly under the one-line, 240-character bound (omitting
  tapes' debug-quoted native-query failure prefix when present), and `arc env`
  reports structured store coverage separately (`# lookup coverage:`) when an
  unresolved lookup carries it.
  Launch configuration does not establish an observed acting model.
  OpenCode v2 (`opencode2`) is recognized without one: by
  `OPENCODE_TERMINAL` or its process ancestry: and prints the harness
  export, unsets the session and model, and leaves the session as a comment to
  set by hand. With nothing to
  detect at all it exits non-zero and prints the export template, which is
  the normal path for setting identity manually, not a failure.
  `[policy] require_declared_actor` makes an undeclared identity a refusal
  instead of a record.
