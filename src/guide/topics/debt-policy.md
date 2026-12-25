DANGER PATHS, POLICY LAYERING AND RECEIVER AUTHORITY
  Which changes need one is declared in `[danger] paths` in
  `.arc/policy.toml` or the operator policy at
  `<git-common-dir>/arc/operator-policy.toml`. Both path lists apply, so a
  path declared dangerous by either file is dangerous. Integration reads
  `.arc/policy.toml` from the change's target branch, wherever it is run.
  Under `forbid_self_approval`, a change touching a declared path needs a
  verdict from somebody other than its author. Elsewhere authorship refuses
  no approval, but assessed clearance gates only a clearing one, which an
  author's own read never is under a ladder (`arc guide debt-clearance`).
  `arc land --debt` still lands such a change and leaves its review
  owed. Declare no danger paths
  and every change is in scope. `arc begin --dangerous` raises a single change
  whatever it turns out to touch, and nothing lowers it afterwards: a project
  decides its own gate in advance, rather than a change deciding it under
  pressure to ship. `arc check` names the rule that fired, and `arc doctor`
  reports a declared literal that can never match: one that names nothing, or
  a directory, since declared paths are matched against changed files.
  Declaring `.arc/gates.toml` and `.arc/policy.toml` dangerous holds edits
  to these rules to that bar.

  Required booleans apply when either policy enables them, danger and safe
  declarations combine with danger taking priority, debt thresholds use the
  stricter value, and `per-actor` provenance applies when either file selects
  it. Project and operator gates combine by name: profiles combine and the
  shorter timeout applies when the command and environment probe agree. The
  same name with a different command or probe is a conflict: `arc doctor`
  names both declarations, while `arc
  check` and gate execution refuse it. `arc status`, `arc show`, and `arc policy
  show` name the file that declared each rule. The operator file is outside
  the work tree, so local policy does not add tracked files to a contribution.
  `arc doctor` diagnoses the invoking checkout's declarations and tracked
  files, including uncommitted local edits. The debt priority advisory also
  uses that checkout's thresholds because it summarizes repository-wide debt,
  not a particular change's readiness.
  `arc policy show` includes each gate's command, profiles, timeout, and
  environment probe.

  Clearance requirements and the dated registry: `arc guide debt-clearance`.

  Work sent to a repository you do not own is decided by its receiver.
  `arc rounds external verdict <change> --verdict <v> --decided-by <who>
  --reference <ref> --revision <rev>` records that decision beside, never as,
  a verdict arc witnessed: an approval gates only the revision it names and
  never alone on a dangerous path. An external approval never supersedes a
  local refusal. A change request carries findings, and a
  rejection of the head closes the change. A `[contribution] history =
  "squash"|"preserve"` declaration makes `land` record the change ready to
  send instead of merging it, refusing merge commits and, under squash, more
  than one commit. The event and projected state retain the effective
  destination branch, evaluated revision and authorization. Reuse requires
  matching patchset, destination branch and revision, contribution history
  and authorization. `arc snapshot <change> --squash -m <message>` makes that one commit as
  a new patchset with its own gates and verdict, attributed by `--contributors`
  or `--solo` as on `arc snapshot`. Over another actor's live claim an
  unattributed squash refuses before the branch moves, and the change stays
  locked from that check until the patchset is recorded. A failed squash commit, a
  changed commit tree, or tracked edits left by a hook restore the original
  head, index, and tracked files. Untracked files created by hooks are retained
  for inspection. Paths obstructing restoration are moved under
  `<git-common-dir>/arc/squash-recovery/`; the command prints the recovery
  directory before moving them.
