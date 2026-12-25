JOURNAL DIRECTORY RESOLUTION
  Read a known artifact with `arc journal show <file.md>`; use `arc journal
  dir` only when a filesystem path is required. `arc journal dir --explain`
  reports the source and stable anchor; `--archive` selects the cold sibling.

  Resolution takes the first source that answers:
  1. ARC_JOURNAL_DIR, an explicit directory override.
  2. The longest [journals.dirs] path-prefix matching the repository root,
     or the current directory outside a repository.
  3. <ai-home>/journals/<repo-path-slug> for a Git repository.
  4. A default-root journal whose bindings.jsonl records this directory,
     or the journal named by this directory's slug.
  A prefix covering repositories shadows their Git journals.

  `arc journal bind [<dir>]` creates the default-root slug journal for an
  existing directory outside Git and records its binding. With no argument
  it binds the current directory. The printed path resolves durably without
  configuration. Git repositories, including unborn ones, already imply a
  journal; a first journal write records their binding. Binding refuses an
  existing binding or configured scope, arc's home, and journal directories
  and their descendants. An unanchored refusal names `arc journal bind`, the
  candidate slug journal path and whether it exists, without creating it.
  ARC_JOURNAL_DIR is a per-invocation override that records no anchor; unset it
  and use bind for a durable project. Bound directories without Git appear
  in workspace backlog, report and pins with their journal holdings and no
  ledger. Workspace list and inbox aggregate ledgers only.
  `arc catchup` reads a journal project outside Git with ledger, replica and
  worktrees null in its JSON view. It creates no ledger or Git repository.

  `arc journal rebind <journal-dir>` adopts an existing journal and records
  the move to this project's anchor. It refuses when both journals hold
  content. Read `arc journal rebind --help` for its input contract.

  Renaming or moving a repository:
  - Symlink canonicalization: arc canonicalizes `cwd`, Git's
    `--git-common-dir`, and `[journals.dirs]` prefixes through symlinks before
    deriving `<repo-path-slug>` or matching configured directories. Commands
    run through a compatibility symlink (`/old` -> `/new`) resolve to the
    canonical repository's journal (`/new`) instead of creating a split-brain
    journal.
  - What `arc journal rebind <journal-dir>` does on disk: it appends a
    `rebound` record to `<source>/bindings.jsonl`, renames `<source>-archive`
    to `<target>-archive` when present, clears an empty binding-only
    destination, and moves `<source>` to `<target>`. The workspace registry is
    derived from journal directories and `bindings.jsonl` on read, so there is
    no separate registry file to edit. Compatibility symlinks pointing to the
    new canonical repository are recognized as the same repository.
  - `.git/arc` and `~/.worktrees`: standard `.git/arc` ledgers live inside the
    repository's Git common directory and move automatically with the
    repository. Existing Git linked worktrees under `~/.worktrees` store
    absolute paths in their `.git` pointers; run `git worktree repair` after
    moving a repository that has active linked worktrees.
  - Historical artifacts: pre-rename memories, open questions, and closed-change
    debt surfaces preserve their historical wording and paths; `arc catchup`
    flags debt surfaces absent at `HEAD`.
