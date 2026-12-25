GATE CONFINEMENT
  A project declares writable roots in .arc/gates.toml:

    [confine]
    writes = ["target", "${CARGO_HOME:-~/.cargo}/registry"]
    required = true                    default; false permits unavailable fallback

  Project commands run under the declaration in force, below: gates,
  selectors, environment probes, preparation, slot identity, invalidate and
  warm commands, changelog renderers, and commands in acceptance and
  publication scratch checkouts. Every launch needs
  an explicit destination scope; a missing scope refuses and names the site.
  A checkout's uncommitted table never applies. Without a
  table in force, an explicitly scoped command retains ordinary write authority; doctor
  advises `gates-unconfined` when gates have no confinement declaration.

  Operator [confine] roots supplement destination roots. For an open change,
  the declaration in force is the destination's combined with the operator's,
  and the change head's committed table counts only in two ways. When neither
  the destination nor the operator declares a table, the head's table governs,
  roots and `required` as written. Otherwise the head's roots are ignored,
  never refused, whether they widen or narrow, and `required = true` on any
  side requires enforcement, which `required = false` elsewhere cannot lift.
  Status and check note a difference between the destination's and the
  head's tables, naming both. The declaration in force, adopted or required
  by the head included, is what a gate's evidence identity and receipts carry
  before the change lands, so a pass under another declaration, including an
  unconfined pass, cannot silently remain green. For a closed change's
  declarations (`status`, `show`, `check`, `explain`), project `[confine]` is
  pinned to closure `target_before` (falling back to the destination branch's
  current head when closure recorded none), combined with the operator's
  current file and the closed head's adoption and `required` rules (`arc guide
  change-integration`). Checkout-scoped commands (`gates measure`, `gates
  init`, changelog renderers, slot commands) run from a checkout on a closed
  change's branch use the destination branch's current table combined with the
  operator's; on an open change's branch they use that change's declaration in
  force. A free checkout uses
  the one in force for the primary checkout's recorded owner. An unowned primary checkout uses its
  committed branch. Otherwise destination resolution refuses and asks for a
  run from the destination checkout or `arc verify <change>`.

  Relative roots must stay inside the evaluated checkout, through every
  symlink and parent component. Absolute roots name destination-authorized
  locations; an absolute path inside the checkout obeys the same containment
  rule. `~`, `$VAR` and `${VAR}` expand using arc's environment. `${VAR:-PATH}`
  uses PATH when VAR is unset or empty; its default can contain `~` and other
  expansions. No shell is run. An unset variable without a default refuses.
  An absent root is created as a directory only inside the checkout or owned
  build storage. When that creates an absent checkout-root Cargo `target`
  directory beside a root `Cargo.toml` without a `target-dir` override, Git
  ignores its tag, and `<git-common-dir>/arc` is withheld from the command's
  writable roots on the same mount as the checkout, arc stages the directory
  with a standard `CACHEDIR.TAG` there and atomically publishes it with
  `RENAME_NOREPLACE` (the marker never authorizes artifact cleanup on its own)
  so Cargo builds into it stay marked; otherwise the directory is created
  unmarked. External roots must exist; a file root grants file writes.

  A root cannot be the home directory, its immediate entries, or an ancestor
  of home or the checkout. The checkout itself is refused; declared checkout
  subdirectories remain usable. Git administration and everything beneath the
  shared Git directory are refused, except the build/cache storage Arc owns
  and configures for that command. A project's [prepare] directory is external
  storage: it must also be covered by destination writes and never becomes an
  implicit root merely because preparation names it. Installed executables
  and configuration directories should not be granted as package caches.
  Extracted sources in registry/src and git/checkouts can be compiled and run
  by later builds outside confinement; writing them stages future code even
  though the writes stay inside the roots. A project-specific CARGO_HOME in
  Arc-owned storage isolates those build inputs from the operator's caches.

  Arc-owned build/cache storage, /tmp and process devices /dev/null, /dev/zero,
  /dev/random, /dev/urandom and /dev/tty are implicit. TMPDIR is writable only
  when it does not overlap home, the checkout or Git administration; an unsafe
  TMPDIR refuses the command. /tmp remains writable even when it contains a
  repository: a repository kept under the temporary directory is not protected.
  A declared directory under /dev grants the same directory rights as another
  declared directory; individual device nodes receive file and device rights.

  Suites must declare their own package caches and other outputs. For shared
  memory, declare /dev/shm. For pseudo-terminals, declare /dev/ptmx and /dev/pts;
  device access can still be constrained by an enclosing policy or permissions.
  Declare the directory holding a Unix socket a test binds outside its other
  roots. Declare individual /dev/kvm or /dev/fuse nodes for those device ioctls.
  Setuid helpers such as fusermount3 and newuidmap cannot gain privileges under
  no_new_privs; a write declaration cannot enable them. A test committing in
  the checkout's own repository is denied because its Git directory is not
  writable; create an independent fixture repository under an allowed root.

  Arc queries Landlock's ABI and requires ABI 3 for truncation protection. It
  handles supported filesystem write rights, cross-directory rename and,
  from ABI 5, device ioctls, requesting no unsupported right. Unavailable
  Landlock or missing required rights refuse execution. Only required = false
  permits a labelled unconfined fallback. Installation failure before exec
  refuses execution. The child installs its restriction before exec; every
  descendant inherits it and cannot lift it. Nested restrictions intersect.

  Confinement applies to the commands a project declares to arc. Programs Git
  itself runs, hooks and what Git starts from configuration (filters, merge
  and diff drivers, textconv, credential helpers, core.sshCommand), are the
  operator's Git configuration and run with Git's authority, as they do when
  the operator runs Git; so does the post-checkout hook arc runs in Git's place
  when it populates a checkout. Arc keeps the authority its own Git operations
  need to populate checkouts and record evidence. Operator-supplied
  `watch --exec` and `events --exec` handlers are not project commands and
  retain operator authority, subject to inherited restrictions.

  Gate receipts include confinement: whether enforced, ABI, resolved writable
  roots and identity, a SHA-256 digest of those roots and ABI. An unavailable
  fallback records its reason. A failed confined command prints its writable
  roots once. Declaration identity binds declared paths and the required flag;
  receipt identity describes resolved execution, including automatic roots.

  Confinement guards against a command reaching what it should not by accident
  or by naming it outright. Reads and network access remain unrestricted. It
  does not defeat a machine prepared in advance with hard links, bind mounts
  or substituted configuration; metadata-only changes; already-open writable
  descriptors; or a service outside the process tree writing on the command's
  behalf. Existing build daemons, D-Bus, systemd, Docker and tmux can act for a
  process through sockets.
