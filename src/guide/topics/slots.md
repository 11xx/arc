SLOTS
  `[slots]` in `.arc/worktrees.toml` declares a pool of fixed-path checkouts
  kept across changes, so a change starts from the previous change's build:

    [slots]
    size = 3                    # 1..=32, fixed once the pool exists
    root = "~/.worktrees/x"     # default <worktrees_dir>/<repo>-slots
    documentation = ["*.md"]    # paths ranking ignores (the default)
    identity = "rustc -vV"      # toolchain identity; its stdout is digested
    retain = ["target"]         # ignored paths a slot carries between changes
    invalidate = "<command>"    # discards outputs on an identity change
    default = true              # begin uses a slot for worktree checkouts
    warm = "<command>"          # what `arc slots warm` builds a slot with
    warm_after_integrate = true # land starts one warm (default false)

  A pattern without `/` matches a file name at any depth, one with `/`
  matches from the checkout root, and `*` and `?` stay within one path
  component. A project without `[slots]` sees no change; a malformed
  `[slots]` table refuses every command that reads it, as does
  `warm_after_integrate` without `warm`. The identity command is bounded at
  120 s and must exit 0; `invalidate` is bounded at 600 s.

  The root holds `pool.json` (the repository's canonical Git common
  directory and a random pool id), `pool.lock`, and per slot `slot-NN.json`
  (its state), `slot-NN.use.lock` and the checkout `slot-NN`. A root another
  repository owns refuses, as does a nonempty directory that is not a pool.
  The pool lock is innermost: held only around reading and writing slot
  state, with nothing acquired under it. A slot is reused only when its
  checkout is registered to this repository at that path with the
  administrative directory and owner record arc wrote when creating it;
  unknown ownership refuses reuse.

  `arc begin <slug> --slot`, or any worktree checkout without --worktree,
  --no-worktree or --adopt when `default = true`, leases the best-ranked free
  slot under the pool lock and releases the lock. Auto-adoption of a T3 linked
  worktree takes precedence over `default = true`, while explicit `--slot`
  still leases a slot. Ranking uses the slot's
  `built` record (revision and identity digest, set only by a successful
  preparation or warm in that slot, never by a gate) when its identity matches the
  identity command's digest in the checkout running begin: known distances
  first, by paths changed from the built revision to the target outside
  `documentation`; then built revisions that cannot be compared; then cold
  slots (no matching build, or no checkout). Ties keep slot order. A slot
  whose state cannot be read is never handed out, and a free slot still in
  use is skipped. Only when no slot is available and a warm is acquiring or
  holds exclusive use does begin wait. It watches pool changes without the
  pool lock for up to 3 s total, then ranks and checks availability again.
  Active changes and landing attempts never yield to begin. Exhaustion
  makes begin refuse with the slot table. Retry after a warm finishes or
  use --worktree. For the disposable gate checkout on pool exhaustion
  during `arc land --together`, see `arc guide change-landing`.

  Before creating the branch, a slot begin with a path-stable preparation
  command reserves its shared cache. This separate wait lasts up to 3 s,
  whoever holds the cache. A busy cache at the deadline, or a local target
  that moved during allocation when no --base was given, releases the
  untouched reservation and refuses. Retry begin without slot recovery.

  An absent checkout is created with `git worktree add`. A present one must
  be owned, clean, detached, hold no open change and carry no ignored path
  outside `retain`, as Git's status lists ignored paths (an emptied outbox
  is exempt). Otherwise begin refuses naming the slot and the path, and keeps
  the lease for inspection with the `arc slots recover` command to run once
  resolved. Begin then runs `git switch -c <branch> <target>` and the
  identity command in the slot. On a digest change it runs `invalidate` with
  the gate environment; without one it removes the `retain` paths and the
  arc-owned storage keyed by the checkout (source-bound builds and receipts,
  path-stable storage under the Git common directory). Path-stable storage in
  a project `directory` without `invalidate` refuses the change. Preparation
  follows. The change records the slot as its worktree, with a `slot-leased`
  event carrying the lease token. The slot state's phase (`leasing`,
  `switching`, `recorded`, `warming`, `detaching`, `releasing`) lets
  `recover` resume an interrupted operation.

  Gates, environment probes and preparation in a slot hold its use lock
  shared, waiting for an operation that changes the checkout. Begin's
  switch, warming, integration's target-checkout takeover and merge,
  land's and close's detach, release, recover,
  `rebase` replay and `rewrite` in a slot checkout hold it exclusively
  without waiting and refuse while it is held. One arc process holds a slot's lock once; nested
  work shares that hold. A command in a slot runs under an arc holder that
  leads its process group and inherits the lock. The holder is a child
  subreaper: it reports the command's exit and keeps the lock until `wait`
  reports no child left, so a descendant that detaches or closes its
  descriptors keeps the slot in use after the arc that launched it is
  killed. Arc's completion and timeout handling still stop the whole process
  group, holder included; an escaped descendant then holds the slot only
  while it keeps the inherited descriptor. Outside slots no holder runs.

  A slot checkout is never removed by `--cleanup` or `[integration] cleanup`.
  After recording an integration, arc detaches the clean slot at the landed
  commit, deletes the merged branch with `git branch -d`, records
  `slot-released` on the change and frees the lease. `close`, whatever its
  outcome, detaches a clean slot at its `HEAD`, keeps the branch, records
  `slot-released` and frees it. A slot in use, with uncommitted or untracked
  work, or failing ownership keeps its lease, and the command prints the
  release command to run once resolved. A provisional integration resolved
  by `arc replica provisional resolve` releases its slot the same way, at
  the accepting integration's commit when this repository holds it and at
  the slot's `HEAD` otherwise. A slot record naming a pool this repository
  does not own, as one imported from another replica does, is left alone.

  `arc slots warm [--target <rev>] [--limit <n>]` builds slots before a
  change needs them. Under the pool lock it ranks the free slots as begin
  does for the target (default: the primary checkout's branch head) and
  leases the best one that is not current: current means a `built` record
  at the target under the identity of the checkout running warm, so a cold
  slot whose `HEAD` already stands at the target is still warmed. It takes
  the slot's use lock exclusively for the whole operation, detaches the
  checkout at the target under begin's reuse rules (creating it when
  absent, invalidating on an identity change), and runs `warm` under the
  holder, which receives that exclusive descriptor and never acquires the
  lock itself. The command runs through the preparation and environment
  gates use (`ARC_WORKTREE_*`, path-stable storage), so it fills the storage
  gates consume, at `nice` 19 in the idle I/O class. Success that leaves the
  checkout detached at the target and reusable records `built` and frees the
  slot; anything else keeps the lease in phase `warming` and prints the
  `recover` command, which detaches the clean checkout where it stands and
  frees it. Begin can take the slot only after release. Warming takes one
  slot at a time; `--limit` (default 1) bounds how many. Without
  `warm`, it refuses naming the key.

  With `warm_after_integrate = true`, a successful `arc land` starts one
  detached `arc slots warm --limit 1`, its output in `warm.log` in the pool
  root, but only when the pool exists and no slot's use lock is held, so no
  gate or begin of this repository is running in a slot. It never blocks or
  fails the integration and says what it started or why it started none.

  `arc slots status [--json]` (`arc-slots/1`) shows each slot's phase, lease
  and token, the change holding the lease with its slug and state (`open`,
  its closure outcome, `absent`, or `unreadable`; for a lease a landing
  attempt took to gate in, the attempt with `landing-pending`,
  `landing-completed` or `landing-abandoned`), checkout `HEAD`, built
  revision and identity match, rank for the primary checkout's branch, and
  whether it is in use. Before the pool exists it reports the declared pool
  as not yet created (`created: false`) and succeeds. A change's slot also appears in
  `arc status` (`slot`), `arc show` and each `arc stats --round-trip`
  landing. `arc slots release
  <slot> --token <t>` frees a lease whose change is closed or absent, or
  whose landing attempt is finished; both it and `arc slots recover` refuse
  while the attempt is pending, naming `arc land --recover <attempt>`,
  which frees the slot itself.
  `arc slots recover <slot> --token <t>` resumes a phase: a begin whose
  change exists records the lease on it only when the owned, clean checkout
  still holds that change's branch at its recorded worktree path, including
  when the lease event already exists. It takes exclusive use before checking
  or recording the lease or phase. A begin that opened no change is undone,
  deleting its branch only while it still points at the target; later phases
  and warms finish the release. Both refuse an obsolete token, a busy slot,
  a dirty checkout and unknown ownership. Leases never expire; tokens appear only in
  status and recovery output. Compiler freshness after a switch stays with
  the project's build, as for path-stable storage.
