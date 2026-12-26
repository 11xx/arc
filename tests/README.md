# Tests

Integration runs the exact witnesses in `.arc/invariants.tsv`. Each row names its
invariant and caller-visible claim. The runner validates every full name against
libtest's inventory before dispatching it with `--exact`; missing, ignored and
unexecuted witnesses fail. It selects the spawned executable from Cargo's artifact
receipts and hands it to the harness as `ARC_TEST_BIN` with `ARC_TEST_BIN_RECEIPT`,
which names the build the selection was made for, the selected executable by
resolved path and identity, and whether it carries debug assertions. Only the
runner selects: a harness given `ARC_TEST_BIN` without a receipt for that file of
its own build refuses to start.

Cargo can report a fresh artifact for different sources when two checkouts of
the same package share build output. The runner, slot warm command and
path-stable preparation use the invoking checkout's `target/` for both final
and intermediate artifacts. This overrides `CARGO_TARGET_DIR`,
`CARGO_BUILD_TARGET_DIR`, `CARGO_BUILD_BUILD_DIR` and the corresponding Cargo
configuration. A symbolic link at the target or standard profile directories
is refused before building. The runner checks that every executable in the
receipts resolves beneath that target before listing or running any tests.

Keep each checkout's target private, including when invoking Cargo directly.
The runner cannot establish the origin of files copied into that directory or
written there by another build. Compiler caches such as a shared
`RUSTC_WRAPPER` remain available. To build without running tests, use
`python3 .arc/test-binary.py prepare`.

Development artifacts share one profile. The crate is unoptimized, so
an incremental rebuild after a source edit stays short, and dependencies are
optimized. Debug symbols are disabled; debug assertions and integer overflow
checks stay enabled. Preparation declared in `.arc/worktrees.toml` builds the
artifacts before a gate runs. The invariant gate's own build step then finds
them current.

Slot warming, preparation and both invariant commands omit the Git stamp.
Their development executable reports `build: unknown` because the same
artifacts can serve several revisions. Cargo tracks source, included files
and build inputs. Changing the witness list still changes test selection.
Use these artifacts only for tests. Direct Cargo builds and the area, sandbox
and release modes use ordinary Git metadata and preserve the watched index.
Running an ordinary build in the same target restores the revision stamp.
Switching back to preparation rebuilds the gate artifacts.

Run the invariant gate:

```sh
python3 .arc/test-binary.py invariants
```

Run an area suite on demand by its exact module path:

```sh
python3 .arc/test-binary.py area cli gate_raises
```

Use `area unit store::tests` for a unit module and `area cli ''` for root tests. The module argument names its
direct tests, not modules sharing a substring. Area suites belong to no
integration gate.
The runner's own acceptance checks are `python3 .arc/test_binary_test.py`.
`cargo test --locked` runs the whole remaining Rust tree with the development executable.

## Private check observations

An explicitly selected diagnostic command can run
`python3 .arc/test-binary.py invariants --checks target/checks.json` on a
clean checkout. Use a fresh private file for each attempt. The selection is
the exact invariant list validated against both Cargo harnesses. Each check
has its own process. Array position describes the inventory, never the
execution order. The ordinary invariant command writes only its usual timing
file. The diagnostic variant writes no timings and emits only
`arc-checks/1 <hex>\n`, where `<hex>` is the lowercase SHA-256 of the exact
file bytes. A wrapper adding output invalidates the commitment.

Supply the file to `arc gates compare` using
`--base-checks STORE:RUN:EVENT:PATH` or `--head-checks STORE:RUN:EVENT:PATH`.
Use the producing store, verification run start and direct terminal IDs from
the selected side. The reader requires a caller-owned regular file private
to its owner, disallows a final symlink, and checks the digest line against
the terminal's entire observed output by byte count and SHA-256. The selected
store must be local. The observation must fall within that run before the
terminal, on the tested tree, at most seven days ago. An independently
supplied observation stays attributed to the explicit file. No check
observation establishes cause, coverage outside its selection or clearance.

The private UTF-8 JSON object has schema `arc-checks/1` and a 1 MiB limit.

- `tested_tree` is a full Git object ID. `captured_ms` counts Unix milliseconds.
  `runner` is a `sha256:` digest of the runner source. `profile`, `scope`,
  `workers` and `order` identify the variant, selection, positive worker count
  and process isolation (`isolated` or `unknown`).
- `complete` describes inventory completeness. `inventory_count` counts all
  scoped `checks`, including exclusions, with a maximum of 512. An optional
  `interruption` names the failed `phase` (`build`, `setup`, `lock`, `timeout`,
  `resource` or `parser`) and any known `exit_code` or `signal`. Each row has
  a unique (`target`, `name`) pair, using `cli` or `unit` and the full libtest
  name. `requested` is false exactly for `excluded`. Optional `definition`
  is a `sha256:` test-definition digest when known. A compiled harness digest
  cannot identify a single test definition.
- `outcome` is `pass`, `fail`, `excluded`, `ignored`, `zero`, `unexecuted`,
  `aborted`, `build`, `setup`, `lock`, `timeout`, `resource` or `parser`.
  Only pass and fail count as terminal test results. Each terminal needs
  `observed_sha256` (hex digest of the complete combined check output) and
  either `exit_code` or `signal`. Every row records `truncated`.
- An optional private `diagnostic` records `kind` (`assertion` or `refusal`),
  `location`, `assertion`, `expected` and `actual` as nonempty strings of
  at most 4096 bytes each. The runner recognizes one scoped Rust assertion
  within a complete 64 KiB capture. It removes the known checkout prefix
  only from the source location. Other paths and assertion values remain
  significant. The report shows integers and a signature over the scoped
  diagnostic and process result. It omits private strings and raw output.

## Witnesses and publication

To add or replace a witness, name the invariant and rejected state in its doc
comment. First demonstrate failure for that state on the unfixed implementation
or a faulty variant; then demonstrate success. Add its full name and claim to
the list. Replacements must establish the same boundary before a witness leaves
it. A test's existence, cost or historical failure count does not make it required.

Run `make publication` from a clean checkout at the tip of local `master`.
It first runs `python3 .arc/test-binary.py sandbox` to verify that `arc gates pair`
gives project code read-only source, a private temporary directory and a clean
environment. This check runs outside the gates because their Landlock write
restrictions prevent Bubblewrap from setting up its user namespace.

Arc then runs the invariant gate, clippy, formatting, the five exact tests in module
`release` against the release-profile executable built from the checkout, and
`cargo test --locked`. `make publication SKIP_GREEN=1` allows Arc to reuse a
matching publication pass. The sandbox check always runs.
Run the release-artifact check alone with `python3 .arc/test-binary.py release`.
A publication failure in the remaining tree is fixed, or the test removed, before
the release.

Both harnesses enter through `src/harness_entry.rs` before their first test.
It guards against a test run reaching, by accident, what it did not create: an
inherited environment, a forgotten helper, a wrong path, or a test or the `arc`
under test naming the real repository. The kernel confines each harness, and
every process it starts, to writing beneath the build's target directory and the
system temporary directory, `/tmp`, through Landlock, with every file system
right the running kernel offers handled and device ioctls granted only on the
terminal. The environment never chooses a writable root: an inherited `TMPDIR`
naming anything but `/tmp` is replaced, for the harness and every process it
starts, by a directory the harness creates under `/tmp` and removes when it
exits. `/tmp` rather than the build directory keeps Unix socket paths beneath
it within their 108 bytes. A target directory that is, or contains, the
checkout, the home directory, the home's configuration or the directory holding
the checkout's shared Git directory, that lies inside that Git directory, in
the checkout other than within its `target`, or in the home's configuration, is
refused rather than granted. Each comparison is between fully resolved paths, every symbolic link
followed on both sides; a protected path that does not exist protects nothing
there, and one that cannot be resolved refuses the root. Descriptors inherited
above standard error are closed, one by one from `/proc/self/fd` where
`close_range` is refused, and standard input is made read-only, since a
descriptor opened before confinement keeps its access; only `EBADF` establishes
that a descriptor is absent. A kernel without the Landlock rights this needs, a
refused root, a descriptor the harness cannot close or replace, or any failed
call on the way to confinement leaves a plain `cargo test` unconfined with a
notice naming why; the runner sets `ARC_TEST_CONFINEMENT=required`, and the
harness then refuses to run. A machine prepared in advance to defeat the guard,
with a hard link or bind mount planted inside the build directory, is outside
it, and Landlock does not restrict metadata-only changes such as mode,
ownership, timestamps and extended attributes; `arc doctor` and `arc catchup`
still report a contaminated repository configuration.

Started with `GIT_DIR` or `GIT_WORK_TREE` set, as Git sets them for hooks and
`rebase --exec` steps, the harness and the runner refuse to start and name the
variable. The runner removes every other inherited `GIT_` variable before it
starts Cargo, and `build.rs` runs Git with a Git environment of its own. Every
other inherited `GIT_` variable is removed, and the harness sets the few it
needs: Git discovery never climbs into the checkout or `/tmp` from below, so
Git in a directory a test forgot to initialize finds no repository and a test
that means this checkout names it; `git init` copies no template; global
configuration is a file in a directory the harness process created, removed when
it exits; system configuration is not read. A helper's own settings for its command still apply. A child-mode switch,
a variable named `ARC_TEST_CHILD_*`, reaches a harness only from the harness
that started it, carrying that parent's token; the runner passes none.

CLI fixtures copy independent Git files with empty hooks and exclude locations,
disable automatic maintenance and retain explicit collection and pruning. Child
waits wake on process exit and kill and reap after a 120-second hang bound.
`RUST_TEST_THREADS` sets invariant concurrency; its default is four workers per
available logical CPU, capped at 64. Silent-write recovery probes use a short
debug-only clock, and their bounds follow the debug assertions of the executable
under test; a separate area check pins the thirty-second production default.

Gate coverage is declared in `.arc/gates.toml`; `arc gates paths` lists every
tracked path and its gates. People-only Markdown and the license are inert.
Markdown embedded in the executable is source and remains covered. `.arc/` is
protected by the selection contract. Cross-change base passes require committed
destination adoption and an eligible baseline; declaration changes require fresh
execution. See `arc guide gates` and `arc guide base-passes`.

Fixture identity exemptions require a debug executable, the explicit
`ARC_TEST_FIXTURE_IDENTITY=1` flag, and `arc-test-fixture` in that repository's
common Git directory. They permit fixture commit addresses and suppress only the
seeded local Tester identity in health reports. Release executables enforce the
ordinary identity rules. Git environment guard tests remove the flag to exercise
product refusals.

Git question costs are measured over a fixture lifecycle with one `true` gate,
a snapshot, approval and in-place checkout. Writer measurements on a project
with retained history use `arc sandbox clone`. `ARC_TRACE=1` supplies launches
by Git subcommand and elapsed milliseconds. The command ceilings below bound
launches on the small fixture; wall targets describe an unloaded development build on the retained
Arc history and are measured separately from acceptance tests.

| Command | Git launch ceiling | Wall target (s) |
| --- | ---: | ---: |
| begin | 24 | 10 |
| status | 16 | 3 |
| check | 20 | 3 |
| snapshot | 18 | 12 |
| verify | 110 | 5 |
| review | 90 | 4 |
| integrate | 250 | 10 |
| rebase | 95 | 5 |
| journal write | 3 | 0.5 |
| catchup | 60 | 15 |

Retained-history launch counts stay flat as distinct historical revisions grow:
revision, object, and committed-file probes batch through a write-invalidated
`cat-file --batch-command` reader per administrative directory rather than
spawning a subprocess per historical commit.

Launch guards pin the measured counts below the command ceilings. Lock
acquisition discards all held answers; authorization observations and deliberate
movement checks read mutable state afresh. The scaling fixtures add both
unrelated open changes, refs and worktrees at the same revision and closed
changes integrated at distinct historical commits without adding Git launches.

Arc declares project-command write confinement in `.arc/gates.toml`: `target`
and Cargo's registry, Git caches and cache lock files. The declaration does not
grant Cargo's optional usage database because SQLite journals need its parent directory.
Installed Cargo
executables and configuration remain read-only. `${CARGO_HOME:-~/.cargo}`
selects the configured or default cache home. Arc-owned preparation storage
and safe temporary directories are implicit writable roots. `arc guide gate-confinement` defines
the enforcement and its limits. Confinement tests put decoys beneath build
output, outside automatic temporary roots, and print a skip reason when the
host lacks Landlock ABI 3.

## Offline startup measurements

Run `python3 -B tests/startup_bench_test.py` for the driver controls.
The measurement driver needs Linux, Python 3.11+, Bubblewrap, Git with
Trace2 and `for-each-repo`, Bash and awk. It expects a merged `/usr`
layout with Python and Bubblewrap in `/usr/bin`. Use trusted release
executables. It pins private copies by SHA-256, constructs one synthetic
fixture with the base executable and restores it at identical paths before
each side. Bubblewrap isolates processes and networking and exposes the
system tools read-only, the driver, the two binaries and disposable storage.
Each run has its own HOME, XDG roots, Git identity and unavailable acting
recording. The default exercises ordinary discovery. Add `--sandbox` to
exercise Arc's serialized sandbox discovery separately.

Use fresh output names outside Git. Set `BASE` and `CANDIDATE` to the
executables under comparison. Omitting `--candidate` compares independent
copies of the same executable. No command installs software or starts a
resident service.

```bash
set -eu
root="${XDG_CACHE_HOME:-$HOME/.cache}/arc/startup"
mkdir -p "$root"
run=$(mktemp -d "$root/run.XXXXXXXX")
bench=(python3 -B tests/startup_bench.py --base "$BASE" --scratch "$run")
"${bench[@]}" --controls --output "$run/controls.jsonl"
"${bench[@]}" --warmups 1 --pairs 2 --output "$run/matched.jsonl"
compare=("${bench[@]}" --candidate "$CANDIDATE" --warmups 5 --pairs 30)
"${compare[@]}" --controls --output "$run/both-controls.jsonl"
"${compare[@]}" --output "$run/small.jsonl" --cells env text text0 json json0 \
  explicit inferred chain chain0 startup backlog report
"${compare[@]}" --output "$run/ledger.jsonl" --changes 800
"${compare[@]}" --output "$run/open.jsonl" --worktrees 32
"${compare[@]}" --output "$run/discovery.jsonl" --recordings 5030 --relevant 375
"${compare[@]}" --output "$run/workspace.jsonl" --projects 65 --cells backlog report
"${compare[@]}" --output "$run/journal.jsonl" --todos 4
"${compare[@]}" --output "$run/intake.jsonl" --intake-ms 250
```

One worktree holds uncommitted edits over its snapshot. Each open change
has a brief. `--changes` counts all changes including the open worktrees,
with the balance abandoned. Extra projects each have one journal item.
The intake is a deterministic local count. `--controls` uses one and four
open changes without briefs to isolate the Git batch from brief drift.
Text and JSON must add only three Git status children and zero direct
launches. The negative control repeats one checkout inside the batch and
suppresses its extra output. It must add exactly one status child while
leaving direct counts and the answer unchanged.

`chain` measures env, text catchup and inferred JSON resume together.
`chain0` uses JSON catchup with zero sessions and explicit JSON resume.
The suffix `0` disables session discovery. Only validated fixture identity
exports pass to the next step. `startup` reads inferred
`resume --startup --json`. An unsupported option has no timing. A candidate
alone supporting startup gets a separate unpaired summary. Other command
errors, partial responses, missing traces and different answers invalidate
the affected observation. Loss of support fails the comparison.

Read the JSON lines through the final `end` record. Missing termination
means an incomplete run. Trace records come from separate fresh reads,
with Arc phase and child counters and Git process counts including
descendants. Phase times can overlap. Unique ranges count full object ID
pairs visible in Git arguments. Output comparison preserves diagnostics,
normalizing build identity, report observation times, displayed free space
and elapsed journal item age. Trace2 arguments and response bodies stay
out of the result file.

The first untraced pair is separate from warmups and measured pairs.
Every sample starts a new process after fixture restoration. Filesystem
caches are uncontrolled. Pair order alternates. Primary runs use at least
five warmups and 30 measured pairs. Summaries use complete observations,
median, nearest-rank p95 and maximum. Inspect failures and valid pair
counts before comparing. Use `--load idle` or `--load contended` only for
known conditions. The default is uncertain. Host load is recorded for
each sample. There is no wall-time gate.

- `restore_ms` and fixture preparation are outside the measurement.
  `first_byte_ms` records stdout arrival. `action_ms` requires a decoded
  response with the expected selection, checkout, head, ownership,
  blocker and next action. A later error invalidates it. Inventory alone
  has no action time. `wall_ms` covers process completion and pipe drain,
  and `usable_ms` includes final validation. Chains include intervening
  validation and process launches.
- `cpu_ms` and `peak_kib` use Linux wait4 accounting, including waited
  children for CPU and the largest individual peak for RSS. `rchar`
  and `read_bytes` come from procfs before reaping and distinguish bytes
  returned by reads from storage I/O. Output byte counts cover both streams.
- The run header lists unsupported dimensions. Settled watch memory,
  concurrent starts, journal-only and independent event scaling, selected
  groups, cold disk, installation, restart and host delivery need separate
  evidence. CLI timings cover only the pinned executables in the fixture.
