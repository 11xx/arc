  Each acceptance probe declared on the patchset's brief blocks readiness
  until baseline evidence fails at that brief's base and final evidence passes
  at the patchset's head. Both runs must name that brief and probe; the newest
  run for each phase at its required revision decides. A brief with no base,
  or with a base equal to the patchset head, cannot discharge a probe. The pair
  proves discrimination, not relevance. Standing regression suites (`lint`,
  `make test`, full test suites) already pass at base and must not be bound as
  probes: declare them in `.arc/gates.toml` or run them via `arc verify
  --command <cmd>`. If a baseline probe passes at base, it cannot discriminate
  the change; withdraw it with `arc brief <change> --withdraw-probe <name>
  --cause-note <reason>`.

  Executed baseline probes run at the brief's recorded base. If the invoking
  checkout's HEAD differs, arc creates a detached scratch checkout under
  the configured worktrees directory (including ARC_WORKTREES_DIR). Relative
  directories resolve against the invoking checkout's root. Arc reports
  free space and the absolute path, runs the probe there, and force-removes
  it after the run. Evidence is recorded through the invoking checkout. At
  the base, the probe runs in place. Attested baseline evidence requires
  --tested-revision equal to the base and creates no checkout. A creation
  refusal prints the reason and commands to create, verify in, and remove
  a manual checkout. Failed creation removes the allocation owned by that
  attempt and only administrative entries whose gitdir names that path.
  Cleanup confirms that Git's worktree inventory contains no registration
  for the attempt's path before offering the manual recreation commands.
  Unrelated worktree registrations are preserved. Failed cleanup reports the
  retained path and its removal command instead of a command to recreate it.
  --waive-dirty refuses before recording when a baseline requires a scratch
  checkout: that checkout is clean, and the waiver would name a revision the
  probe does not test. At the base, a waiver binds to that checkout's HEAD.
  A removal failure warns with the path and cleanup
  command without changing the recorded result or exit code.

  A brief version keeps the preceding version's base unless `--base` names
  another revision; the first version defaults to HEAD. Recording prints the
  selected base, also carried as `base_revision` in JSON. Probes carry forward
  unless `--probes-json` supplies a replacement array. Repeatable
  `--probe NAME=COMMAND` adds or updates named probes; `--withdraw-probe NAME`
  removes named probes and keeps the others. Unknown withdrawals, duplicate
  declarations, and declaring and withdrawing the same name are refused.
  These flags are mutually exclusive with `--probes-json`.
  Probe edits without `--body`, `--body-file`, or `--scaffold` require a
  preceding brief and preserve its body, title, plan reference, slice, captured
  plan provenance, mandatory reads, scaffold metadata (`scaffold`,
  `required_sections`, `siblings_mode`), and parsed `siblings` entries. Explicit
  title, plan, or read inputs replace those fields. A body or scaffold records a
  replacement contract.

  A brief scaffold (`.arc/templates/<name>.md` or a built-in: `sol-low`,
  `sol-high`, `reviewer`, `bounded`, `discussion`, `feedback`) may open with
  leading TOML front-matter delimited by `+++` lines. Recognized keys are
  `required = [...]` (non-empty Markdown section names) and optional
  `siblings = "enforce" | "advisory"`; unclosed `+++`, invalid TOML, unknown
  keys, and empty `required` entries are refused. Front-matter and at most one
  following blank line are stripped before rendering so they never enter a
  brief or journal body. Required sections are validated against the caller's
  body (not the template preamble) before recording: ATX headings (`#`..`######`
  outside fenced code blocks, optional trailing `#` stripped) match
  case-insensitively, and each must contain at least one substantive
  non-whitespace line outside HTML comments before the next ATX heading at any
  level or EOF. Every missing or empty section is named in declared order and
  refused. Built-in `bounded` declares `required = ["Ledger", "Siblings",
  "Scope", "Out of scope", "Acceptance"]` and `siblings = "enforce"`, with a
  heading-free preamble naming what belongs in each section. `arc brief --json`,
  `arc show --json`, and `arc status` expose `scaffold`, `required_sections`,
  and `siblings_mode` when set; `arc brief` text reads print `scaffold: <name>`.
  `arc journal scaffolds --show <name>` prints declared `required` and
  `siblings` metadata before the body when present; `--json` and
  `--show <name> --json` (`arc-journal-scaffolds/2`) expose them in JSON.

  Checked `siblings` blocks declare peer sites in one fenced code block whose
  trimmed info string is `siblings` (backtick or tilde fences, following
  CommonMark closing-fence rules). At most one `siblings` block may appear in a
  brief body; multiple blocks, unclosed blocks, and empty blocks are refused.
  Scaffolds declaring `siblings = "enforce"` (such as built-in `bounded`)
  require a `siblings` block at brief write; undeclared or `siblings = "advisory"`
  briefs allow omitting it, and when present validate and evaluate it in
  advisory mode. Inside the block, blank lines are ignored and every other line
  must be one of:
    - `changed <PATH>`
    - `unaffected <PATH> -- <REASON>` (non-empty reason required)
    - `deferred <PATH> -> <[PROJECT::]SERIES:ITEM>` (validated at brief write
      against this project's or a registered foreign project's journal: must
      name a standing item in a non-retired progress series, refusing unknown
      projects, unknown or retired series, unknown items, and dropped, split,
      or transferred items)
  Paths must be repo-relative files or directory prefixes: empty paths, leading
  `/`, `.` or `..` segments, empty segments (`//`), glob metacharacters
  (`*`, `?`, `[`, `]`), backslashes, and whitespace are refused; a single
  trailing `/` is normalized. Declaring the same normalized path with two
  different directives (`changed` vs `unaffected`, `changed` vs `deferred`, or
  `unaffected` vs `deferred`) is refused at brief write, naming both
  conflicting lines.

  At readiness for an open change whose current patchset binds a brief carrying
  parsed `siblings` entries, arc evaluates the patchset's own diff
  (`merge_base(patchset.base, patchset.head)..patchset.head`) with
  `--no-renames`, so upstream commits absorbed by a rebase do not pollute
  sibling checks. Deleted paths count as touched; renamed paths count both old
  and new paths as touched (`--no-renames`, so moving an `unaffected` file
  touches it); a directory prefix `P` matches `P` or any path starting with
  `P/`. Each touched path is classified by its longest matching declared prefix
  (exact files beat parent directories; deeper directories beat shallower ones).
  `missing_changed` lists every declared `changed` path not matched by any
  touched path classified as `changed` (in declaration order, deduplicated).
  `excluded_touched` lists every touched path matched as `unaffected` or
  `deferred` (carrying `path`, `kind`, and `reason` or `target`). `undeclared_scope`
  lists every touched path matched by no declared entry (sorted, deduplicated)
  and is always advisory. Already-recorded legacy briefs holding an exact-path
  contradiction resolve that path as `changed` (never failing evaluation) and
  report `conflicts` plus a `siblings-conflict` advisory. When `siblings = "enforce"`
  and `missing_changed` is non-empty (or the enforced block, merge base, or git
  diff cannot be evaluated), `arc check` and `arc land` block with exit 22
  (`siblings-unchanged`), between 12 (`acceptance-probes-not-green`) and 24
  (`siblings-excluded`). When the effective enforced contract has any
  `excluded_touched` path, `arc check` and `arc land` block with exit 24
  (`siblings-excluded`), between 22 (`siblings-unchanged`) and 23
  (`items-unproved`). In advisory mode, untouched `changed` paths emit a
  `siblings-unchanged` advisory and touched excluded paths emit an
  `excluded-scope-touched` advisory without blocking. `arc brief --json`,
  `arc show --json`, `arc status`, and `arc check --json` expose `siblings`
  when declared and omit it for briefs with no `siblings` block (unless an
  earlier unwaived enforced exclusion is hit or cannot be diffed). Historical
  and as-of readiness reads skip the siblings check when no checkout is
  available to diff against. Enforcement belongs to each brief version, and from
  v2 onward must record its cause (`--caused-by` or `--cause-note`); however, an
  earlier brief's `unaffected` or `deferred` exclusion remains in force across a
  later brief that drops `enforce` or removes/relaxes that exclusion unless the
  later brief holds waiver authority (local briefs always satisfy it; imported
  briefs require `Role::Waiver`).

  Probe cost bounds are opt-in and separate from `[budget] total`. An optional
  `[probes]` table in `.arc/gates.toml` or operator policy declares default
  `budget` (positive ms, s, m, or h duration) and `timeout` (positive s, m, or h
  duration). On a brief, repeatable `--probe-budget NAME=DURATION` and
  `--probe-timeout NAME=DURATION` (or bare `DURATION` when one `--probe` is
  passed in the same call) set per-probe bounds; both conflict with
  `--probes-json`, refuse unknown names, duplicates, and non-positive durations,
  and trigger probe-only edits without `--body-file` or `--scaffold` (requiring
  a cause from v2). `--probes-json` entries accept optional `budget` /
  `budget_ms` and `timeout` / `timeout_seconds` fields.

  The effective probe budget is the minimum across project `.arc/gates.toml`
  (destination and change head), operator policy, and the brief (`brief`);
  effective timeout is the minimum across `[probes].timeout` and the brief's
  `timeout_seconds`. Absence never loosens a bound. Without a timeout, a
  budgeted probe uses a ten-times-budget execution limit; a timed-out baseline
  or final probe exits 1 and never discharges, and a recorded run exceeding or
  unmeasured under the live effective timeout does not discharge until rerun
  within it. When neither `[probes]` nor the brief declares a budget or
  timeout, no bound applies.

  Both baseline and final runs are judged under the single gate budget judge
  and busy-host rule (`arc guide gate-costs`); unmeasured runs, including
  attested evidence, do not satisfy a declared budget. An over-budget or
  unmeasured baseline or final run does not discharge the probe: `arc verify`
  exits 1 (baseline exits 0 only on Fail within budget, final only on Pass
  within budget), `arc check` exits 12, `arc status` sets
  `discriminating_at_head: false` with `budget_ms`, `budget_sources`,
  `timeout_seconds`, `baseline_run_ms`, `baseline_budget`, `final_run_ms`, and
  `final_budget`, and `arc show` (plus `probe_status` in `arc show --json`)
  displays them.

  Probe-to-item binding links a probe to standing progress-series items in this
  project's journal so it can discharge opt-in `proof = required` enforcement
  (`arc guide progress`). On `arc brief`, repeatable
  `--for [PROBE=]SERIES:ITEM` binds `SERIES:ITEM` to named probe `PROBE` (or
  bare `SERIES:ITEM` when exactly one `--probe` is passed in the same call);
  it conflicts with `--probes-json`, triggers a probe-only edit without
  `--body-file` or `--scaffold` (requiring a cause from v2), and merges cleanly
  onto existing probes without duplicating entries. `--probes-json` entries
  accept optional `"items": ["<series>:<item>", ...]` and replace the full
  probe array. Every reference is validated at brief write against this
  project's journal (refusing unknown or retired series, unknown or
  non-standing items, and cross-project `::` references because proof checking
  is local-journal-only) and stored canonically as `<series-file>:<item>`.
  Bindings carry forward on `--probe` updates and undischargeable-probe
  redeclarations, and render as `for <topic>:<item>` on `arc brief`, `arc show`,
  and `arc catchup --session` reads.

  Baseline test-file overlays let a new test written on the change branch run
  against the brief's base revision. On `arc brief`, repeatable
  `--probe-overlay [PROBE=]PATH` (omitting `PROBE=` when exactly one `--probe`
  is passed in the same call) or optional `overlay_paths` in `--probes-json`
  declares normalized repo-relative file paths (no `..`, no leading `/`, no
  empty entries, no duplicates); declarations carry forward across `--probe`
  updates and undischargeable-probe redeclarations. Project or operator
  `.arc/gates.toml` may also declare `[probes] test_paths = [...]` globs; when
  a probe declares no explicit `overlay_paths`, changed paths between base and
  HEAD matching `test_paths` are overlaid automatically. During an executed
  baseline run in a detached scratch checkout, arc reads each active path's
  blob from HEAD, writes it into the scratch checkout without escaping it,
  records `overlaid_paths` on the verification (surfaced as
  `baseline_overlaid_paths` in `arc status`), and removes the scratch checkout
  after the run; missing explicit paths at HEAD and running an overlay probe
  when HEAD equals base are refused.

  Baseline runs inspect combined stdout and stderr for non-discriminating
  outcomes: runner zero-test markers without positive executed-test evidence
  classify as `zero-tests`, and compile or import errors under an active
  overlay without a failing test assertion classify as `base-compile-error`.
  Custom shell probes without runner markers and genuine failing test
  assertions still record `fail` and discharge when head passes. An
  inconclusive baseline is recorded fail-closed with `inconclusive_reason`,
  exits 1 from `arc verify`, reports `baseline_result: "inconclusive"`,
  `baseline_inconclusive_reason`, and `discriminating_at_head: false` in
  `arc status`, blocks `arc check` (exit 12), and prints the reason and remedy
  in `arc verify`, `arc check`, and `arc show`.

  An undischargeable probe is recovered by a later brief version with
  `--base` at the revision the work started from and a cause; `arc snapshot`
  then binds the patchset to that version, declaring
  the patchset's contributors, which a live claim held by another actor
  requires. `check` prints both with the change, probes, and contributors
  filled in, and only the snapshot once a later version the probe can
  discharge at exists. Each contributor is its own `--contributors=`
  argument; one the flag cannot spell exactly, because it holds a comma or
  edge whitespace, is left as a placeholder the line names.
  For how probes, checked siblings, and per-item proof combine in bounded plans,
  see `arc guide bounded-plans`.
