use super::*;

#[derive(Serialize)]
pub(super) struct DoctorFinding {
    pub(super) code: &'static str,
    pub(super) detail: String,
}

#[derive(Serialize)]
pub(super) struct DoctorReport {
    dir: String,
    problems: Vec<DoctorFinding>,
    advice: Vec<DoctorFinding>,
}

pub(super) fn known_kind(kind: &str) -> bool {
    recognized_journal_kinds().any(|value| value == kind)
}

/// Whether a directory holds what a journal holds. A rebind moves whatever it
/// is given, so it should not be given an arbitrary directory.
pub(super) fn looks_like_a_journal(dir: &Path) -> Result<bool> {
    for entry in std::fs::read_dir(dir)? {
        let name = entry?.file_name().to_string_lossy().to_string();
        if name == "events.jsonl"
            || name == "bindings.jsonl"
            || parse_artifact_name(&name).is_some()
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Remove a target journal that holds only its binding and journal-lock
/// metadata, so the adopted journal can be renamed into its place.
pub(super) fn clear_bound_target(target: &Path) -> Result<()> {
    let lock_dir = target.join(JOURNAL_LOCK_DIR);
    if lock_dir.exists() && !holds_only_journal_locks(&lock_dir)? {
        bail!(
            "cannot replace internal lock dir {} because it holds unexpected content",
            lock_dir.display()
        );
    }
    for name in [JOURNAL_TRANSITION_LOCK, JOURNAL_EVENTS_LOCK] {
        let lock = lock_dir.join(name);
        if lock.is_file() {
            std::fs::remove_file(&lock)
                .with_context(|| format!("cannot remove {}", lock.display()))?;
        }
    }
    if lock_dir.is_dir() {
        std::fs::remove_dir(&lock_dir)
            .with_context(|| format!("cannot replace internal lock dir {}", lock_dir.display()))?;
    }
    let stale = bindings_path(target);
    if stale.is_file() {
        std::fs::remove_file(&stale)
            .with_context(|| format!("cannot remove {}", stale.display()))?;
    }
    std::fs::remove_dir(target)
        .with_context(|| format!("cannot replace empty {}", target.display()))
}

pub(super) fn holds_only_journal_locks(lock_dir: &Path) -> Result<bool> {
    if !lock_dir.is_dir() {
        return Ok(false);
    }
    for entry in std::fs::read_dir(lock_dir)? {
        let entry = entry?;
        if (entry.file_name() != JOURNAL_TRANSITION_LOCK
            && entry.file_name() != JOURNAL_EVENTS_LOCK)
            || !entry.file_type()?.is_file()
        {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether a journal holds anything a rebind could destroy by merging.
///
/// Bindings and journal locks are not history. A binding says which project
/// the directory belongs to, which is exactly what a rebind is about to
/// restate. The lock directory is arc-owned coordination metadata. Neither may
/// close the recovery path for a journal freshly created at a moved project's
/// new location.
pub(super) fn holds_history(dir: &Path) -> Result<bool> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        if name == "bindings.jsonl"
            || (name == JOURNAL_LOCK_DIR && holds_only_journal_locks(&entry.path())?)
        {
            continue;
        }
        return Ok(true);
    }
    Ok(false)
}

/// Adopt an orphaned journal for the project standing here.
///
/// The move is recorded rather than performed as an untracked `mv`, so the
/// journal states both where it came from and where it belongs. Nothing is
/// inferred: the operator names the source, and a target that already holds
/// content is refused, because concatenating two event logs destroys which
/// history came from which project.
pub(super) fn rebind(ctx: &Ctx, from: &str) -> Result<i32> {
    let source = config::expand_tilde(from)?;
    if !source.is_dir() {
        bail!("no journal at {}", source.display());
    }
    let resolution = resolve(&ctx.cwd)?;
    let target = resolution.directory;
    let anchor = resolution
        .anchor
        .context("this project has no stable journal anchor to rebind to")?;
    let anchor = anchor.display().to_string();
    if source == target || lock_key(&source) == lock_key(&target) {
        bail!("{} is already this project's journal", source.display());
    }
    let (_source, _target) = lock_two_journal_transitions(&source, &target)?;
    // Every refusal happens before anything moves, so a rebind either does the
    // whole thing or leaves both journals exactly as they were.
    if !looks_like_a_journal(&source)? {
        bail!(
            "{} does not look like a journal: no artifacts and no event log",
            source.display()
        );
    }
    let recorded = recorded_anchor(&source)?;
    if let Some(recorded) = recorded.as_deref() {
        if Path::new(recorded).is_dir()
            && Path::new(recorded) != Path::new(&anchor)
            && !same_canonical_dir(Path::new(recorded), Path::new(&anchor))
        {
            bail!(
                "{} belongs to {recorded}, which still exists. Adopting it would take a live \
                 project's history",
                source.display()
            );
        }
    }
    if target.is_dir() && holds_history(&target)? {
        bail!(
            "target journal {} already holds content; merging two histories is not something \
             a rebind can do without losing which came from where",
            target.display()
        );
    }
    let source_archive = archive_dir(&source);
    let target_archive = archive_dir(&target);
    if target_archive.exists() {
        bail!(
            "{} exists and did not come from {}; move or remove it before rebinding, so cold \
             history stays attached to the journal it belongs to",
            target_archive.display(),
            source.display()
        );
    }
    let previous = recorded.unwrap_or_else(|| source.display().to_string());

    // Order matters more than atomicity here, because no filesystem offers a
    // two-directory move that either happens or does not. So the record is
    // written first, into the journal that is about to travel: a rebind that
    // fails afterwards leaves a journal that states what was attempted, and
    // one that fails here has moved nothing at all.
    let (harness, session) = identity(ctx);
    append_binding(
        &source,
        &JournalBinding {
            schema: BINDING_SCHEMA.to_string(),
            ts: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
            event: "rebound".to_string(),
            anchor: anchor.clone(),
            previous_anchor: Some(previous.clone()),
            harness,
            session,
            reason: None,
        },
    )?;

    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
    }
    // The cold archive moves first: it is the half nobody looks at, so a
    // failure there is recoverable while the hot journal is still in place.
    let mut archive_moved = false;
    if source_archive.is_dir() {
        std::fs::rename(&source_archive, &target_archive).with_context(|| {
            format!(
                "cannot move {} to {}",
                source_archive.display(),
                target_archive.display()
            )
        })?;
        archive_moved = true;
    }
    if target.is_dir() {
        // Only arc-owned binding and journal-lock metadata can be here —
        // `holds_history` refused anything else. Clearing it last keeps the
        // window in which the target is unbound as short as the move allows:
        // everything that can fail on its own has already succeeded, and only
        // the rename remains.
        if let Err(error) = clear_bound_target(&target) {
            // The archive has already moved, so put it back before failing:
            // a retry should start from where it began, not from half a move.
            if archive_moved {
                if let Err(rollback) = std::fs::rename(&target_archive, &source_archive) {
                    bail!(
                        "{error}. Its cold archive is now at {} and could not be put back: \
                         {rollback}",
                        target_archive.display()
                    );
                }
            }
            return Err(error);
        }
    }
    if let Err(error) = std::fs::rename(&source, &target) {
        // A rename across filesystems cannot be atomic. Put back what did
        // move, and say precisely what is where if even that fails.
        if archive_moved {
            if let Err(rollback) = std::fs::rename(&target_archive, &source_archive) {
                bail!(
                    "cannot move {} to {}: {error}. Its cold archive is now at {} and could not \
                     be put back: {rollback}",
                    source.display(),
                    target.display(),
                    target_archive.display()
                );
            }
        }
        if let Err(restore) = std::fs::create_dir_all(&target) {
            bail!(
                "cannot move {} to {}: {error}. The empty target could not be recreated \
                 either: {restore}",
                source.display(),
                target.display()
            );
        }
        bail!(
            "cannot move {} to {}: {error}. Nothing moved. If they are on different \
             filesystems, copy the directory across and run this again",
            source.display(),
            target.display()
        );
    }

    println!("{}", target.display());
    println!("rebound: {previous} -> {anchor}");
    Ok(0)
}

/// Whether two paths resolve to the same canonical directory, such as a
/// compatibility symlink left at a repository's old location pointing at its
/// new canonical path.
pub(super) fn same_canonical_dir(a: &Path, b: &Path) -> bool {
    std::fs::canonicalize(a)
        .ok()
        .zip(std::fs::canonicalize(b).ok())
        .is_some_and(|(ca, cb)| ca == cb)
}

/// Journals beside this one that were written for a project of this name,
/// when this one is empty.
///
/// The comparison is between recorded anchors, not between directory names:
/// a slug is a path with its separators flattened, so the last hyphen in it
/// may be part of the project's own name rather than a separator, and two
/// unrelated projects ending in `-api` would otherwise look like one moved
/// project. A journal with no recorded binding is not a candidate — the answer
/// improves as bindings accumulate rather than being guessed at.
///
/// This is a hint and never an instruction: merging two journals that both
/// hold history is worse than leaving one orphaned, because an orphan is at
/// least still separable.
pub(super) fn split_journal_candidates(dir: &Path, anchor: Option<&Path>) -> Result<Vec<PathBuf>> {
    if dir.is_dir() && holds_history(dir)? {
        return Ok(Vec::new());
    }
    let (Some(root), Some(basename)) = (dir.parent(), anchor.and_then(|a| a.file_name())) else {
        return Ok(Vec::new());
    };
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir(root) else {
        return Ok(found);
    };
    for entry in entries {
        let candidate = entry?.path();
        if candidate == dir || !candidate.is_dir() {
            continue;
        }
        // The cold archive of another journal is not a rename target.
        if candidate
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.ends_with("-archive"))
        {
            continue;
        }
        let Some(recorded) = recorded_anchor(&candidate)? else {
            continue;
        };
        // A journal whose project still exists at a different canonical
        // directory belongs to that project, however its name reads. Only an
        // orphan or a compatibility symlink pointing at this project's anchor
        // can be one this project left behind.
        let points_here = anchor.is_some_and(|a| same_canonical_dir(Path::new(&recorded), a));
        if Path::new(&recorded).is_dir() && !points_here {
            continue;
        }
        if (points_here || Path::new(&recorded).file_name() == Some(basename))
            && std::fs::read_dir(&candidate)?.next().is_some()
        {
            found.push(candidate);
        }
    }
    found.sort();
    Ok(found)
}

/// Check the three durable pieces of a kind transition against one another.
///
/// A transition is written as a relation event, a successor artifact, and a
/// superseded retirement event. The writes cannot share one filesystem
/// transaction, so every incomplete combination must remain visible to the
/// repair surface instead of looking like an ordinary queue item.
pub(super) fn inspect_transition_integrity(
    dir: &Path,
    cold: &Path,
    hot_files: &[String],
    events: &[JournalEvent],
    problems: &mut Vec<DoctorFinding>,
) -> Result<()> {
    let mut relations = HashSet::new();
    let mut relation_counts = HashMap::new();
    for event in events.iter().filter(|event| event.event == "transition") {
        let (Some(successor), Some(source)) = (event.file.as_deref(), event.supersedes.as_deref())
        else {
            continue;
        };
        let key = (source.to_string(), successor.to_string());
        *relation_counts.entry(key.clone()).or_insert(0usize) += 1;
        relations.insert(key.clone());

        // A relocated end of the relation is accounted for by its tombstone.
        let mut issues = Vec::new();
        if !dir.join(source).is_file()
            && !cold.join(source).is_file()
            && relocation(events, source).is_none()
        {
            issues.push("the source artifact is missing");
        }
        let successor_path = [dir.join(successor), cold.join(successor)]
            .into_iter()
            .find(|path| path.is_file());
        match successor_path {
            None if relocation(events, successor).is_some() => {}
            None => issues.push("the successor artifact is missing"),
            Some(path) if artifact_supersedes(&path).as_deref() != Some(source) => {
                issues.push("the successor does not carry the supersedes link")
            }
            Some(_) if !event.creates_artifact(dir, events) => {
                issues.push("the successor body has no complete publication evidence")
            }
            Some(_) => {}
        }
        if !events.iter().any(|candidate| {
            candidate.event == "consumed"
                && candidate.file.as_deref() == Some(source)
                && candidate.outcome.as_deref() == Some(ConsumeOutcome::Superseded.as_str())
        }) {
            issues.push("the source has no superseded retirement event");
        }
        if relation_counts[&key] > 1 {
            issues.push("the relation event is duplicated");
        }
        if !issues.is_empty() {
            problems.push(DoctorFinding {
                code: "incomplete-transition",
                detail: format!("{source} -> {successor}: {}", issues.join("; ")),
            });
        }
    }

    let mut artifacts = Vec::new();
    for (storage, names) in [
        ("hot", hot_files.to_vec()),
        ("cold", sorted_artifact_names(cold)?),
    ] {
        for name in names {
            let path = if storage == "hot" {
                dir.join(&name)
            } else {
                cold.join(&name)
            };
            if let Some(source) = artifact_supersedes(&path) {
                artifacts.push((source, name, storage));
            }
        }
    }
    for (source, successor, storage) in artifacts {
        if !relations.contains(&(source.clone(), successor.clone())) {
            problems.push(DoctorFinding {
                code: "incomplete-transition",
                detail: format!(
                    "{storage} artifact {successor} supersedes {source} without a transition relation event"
                ),
            });
        }
    }
    Ok(())
}

/// A fork marker must carry an absolute worktree path. Resolving a relative
/// path against the caller would make the same repository name a different
/// checkout from different worktrees, and there is no recorded anchor that
/// can recover the old meaning safely.
pub(super) fn inspect_fork_marker_paths(
    dir: &Path,
    hot_files: &[String],
    problems: &mut Vec<DoctorFinding>,
) -> Result<()> {
    for name in hot_files {
        let Some((_, topic, kind)) = parse_artifact_name(name) else {
            continue;
        };
        if kind != JournalKind::Plan.as_str() || !topic.starts_with("fork-") {
            continue;
        }
        let body = std::fs::read_to_string(dir.join(name))
            .with_context(|| format!("cannot read {}", dir.join(name).display()))?;
        let Some(recorded) = body
            .lines()
            .find_map(|line| line.strip_prefix("worktree: "))
        else {
            continue;
        };
        if !Path::new(recorded).is_absolute() {
            problems.push(DoctorFinding {
                code: "invalid-fork-marker",
                detail: format!(
                    "{name}: relative worktree path {recorded:?}; fork markers must record an absolute path"
                ),
            });
        }
    }
    Ok(())
}

/// Report amendments that cannot take effect.
///
/// An amendment naming an entry its artifact never recorded resolves to
/// nothing and is invisible in every derived view, which is exactly how a
/// correction that never took would otherwise be discovered. Corrections
/// take effect in append order.
pub(super) fn inspect_amendments(
    dir: &Path,
    events: &[JournalEvent],
    problems: &mut Vec<DoctorFinding>,
) {
    let mut files: Vec<&str> = Vec::new();
    for event in events.iter().filter(|event| {
        event.known() && matches!(event.event.as_str(), "correction" | "retraction")
    }) {
        if let Some(file) = event.file.as_deref() {
            if !files.contains(&file) {
                files.push(file);
            }
        }
    }
    for file in files {
        let body =
            artifact_body_path(dir, file).and_then(|path| std::fs::read_to_string(path).ok());
        for event in amendment_events(events, file) {
            let target = event
                .target
                .as_deref()
                .expect("a known amendment names a target");
            let parsed = event
                .amend_target()
                .expect("a known amendment names a resolvable target");
            if !amend_target_exists(events, file, &parsed, body.as_deref()) {
                problems.push(DoctorFinding {
                    code: "dangling-amendment-target",
                    detail: format!(
                        "{file}: {} names {target}, which it never recorded",
                        event.event
                    ),
                });
            }
        }
    }
}

/// Report typed position acceptances whose target position was never recorded
/// on the same artifact (directly or through verified transition inheritance).
pub(super) fn inspect_acceptances(
    dir: &Path,
    events: &[JournalEvent],
    problems: &mut Vec<DoctorFinding>,
) {
    let mut cache: HashMap<&str, Option<String>> = HashMap::new();
    for event in events
        .iter()
        .filter(|event| event.known() && event.event == "position" && event.accepts.is_some())
    {
        let Some(file) = event.file.as_deref() else {
            continue;
        };
        let Some(target) = event.accepts.as_deref() else {
            continue;
        };
        let body = cache.entry(file).or_insert_with(|| {
            artifact_body_path(dir, file).and_then(|path| std::fs::read_to_string(path).ok())
        });
        let resolved = resolve_artifact_entries(dir, events, file, body.as_deref());
        if !resolved.has_position(target) {
            let source = event.position_id.as_deref().unwrap_or("position");
            problems.push(DoctorFinding {
                code: "dangling-acceptance-target",
                detail: format!("{file}: {source} accepts {target}, which it never recorded"),
            });
        }
    }
}

/// Report typed decision bases whose resolved discussion or adopted position
/// is missing, or whose consuming decision contradicts the consumed discussion.
pub(super) fn inspect_decision_bases(
    dir: &Path,
    cold: &Path,
    events: &[JournalEvent],
    problems: &mut Vec<DoctorFinding>,
) {
    let mut decision_resolves: HashMap<&str, &str> = HashMap::new();
    for event in events
        .iter()
        .filter(|event| event.known() && event.event == "note")
    {
        if let (Some(file), Some(resolves)) = (
            event.file.as_deref(),
            event
                .decision_basis
                .as_ref()
                .and_then(|basis| basis.resolves.as_deref()),
        ) {
            decision_resolves.insert(file, resolves);
        }
    }
    for event in events.iter().filter(|event| event.known()) {
        if let Some(basis) = &event.decision_basis {
            let source = event.file.as_deref().unwrap_or("event");
            if let Some(target_file) = basis.resolves.as_deref() {
                if !dir.join(target_file).is_file()
                    && !cold.join(target_file).is_file()
                    && relocation(events, target_file).is_none()
                {
                    problems.push(DoctorFinding {
                        code: "dangling-decision-basis-target",
                        detail: format!(
                            "{source}: decision basis resolves {target_file}, which is absent"
                        ),
                    });
                } else if let Some(pos_id) = basis.accepted_position.as_deref() {
                    let target_body = artifact_body_path(dir, target_file)
                        .and_then(|path| std::fs::read_to_string(path).ok());
                    let resolved =
                        resolve_artifact_entries(dir, events, target_file, target_body.as_deref());
                    if !resolved.has_position(pos_id) {
                        problems.push(DoctorFinding {
                            code: "dangling-decision-basis-position",
                            detail: format!(
                                "{source}: decision basis adopts {pos_id}, which {target_file} \
                                 never recorded"
                            ),
                        });
                    }
                }
            }
        }
        if event.event == "consumed" && event.decision_project.is_none() {
            if let (Some(file), Some(decision_file)) =
                (event.file.as_deref(), event.decision.as_deref())
            {
                let is_discussion = parse_artifact_name(file)
                    .is_some_and(|(_, _, kind)| kind == JournalKind::Discussion.as_str());
                if is_discussion {
                    if let Some(&resolved) = decision_resolves.get(decision_file) {
                        if resolved != file {
                            problems.push(DoctorFinding {
                                code: "contradictory-decision-basis",
                                detail: format!(
                                    "{file}: consumed with {decision_file}, which structurally \
                                     resolves {resolved}"
                                ),
                            });
                        }
                    }
                }
            }
        }
    }
}

pub(super) fn doctor(ctx: &Ctx, json: bool) -> Result<i32> {
    let resolution = resolve(&ctx.cwd)?;
    let dir = resolution.directory.clone();
    let cold = archive_dir(&dir);
    let mut problems = Vec::new();
    let mut advice = Vec::new();

    let jsonl = dir.join("events.jsonl");
    if jsonl.is_file() {
        let text = std::fs::read_to_string(&jsonl)
            .with_context(|| format!("cannot read {}", jsonl.display()))?;
        if let Err(error) = check_event_tail(&dir, text.as_bytes()) {
            problems.push(DoctorFinding {
                code: "torn-event-tail",
                detail: error.to_string(),
            });
        }
        let mut question_events = Vec::new();
        for (index, line) in text.lines().enumerate() {
            match serde_json::from_str::<JournalEvent>(line) {
                Ok(event) if event.known() => question_events.push((index + 1, event)),
                Ok(_) => problems.push(DoctorFinding {
                    code: "unknown-jsonl-event",
                    detail: format!("events.jsonl line {}", index + 1),
                }),
                Err(_) => problems.push(DoctorFinding {
                    code: "malformed-jsonl",
                    detail: format!("events.jsonl line {}", index + 1),
                }),
            }
        }
        let mut machine = QuestionMachine::default();
        for (line, event) in question_events {
            if !machine.accept(&event) {
                problems.push(DoctorFinding {
                    code: "invalid-question-state",
                    detail: format!("events.jsonl line {line}"),
                });
            }
        }
    }

    let is_global = is_global_dir(&dir)?;
    let mut hot_files = Vec::new();
    let mut retired_kind_counts = HashMap::new();
    if dir.is_dir() {
        let mut names = Vec::new();
        for entry in
            std::fs::read_dir(&dir).with_context(|| format!("cannot read {}", dir.display()))?
        {
            let entry = entry?;
            if !entry.file_type()?.is_file() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            if name == "events.jsonl"
                || name == "bindings.jsonl"
                || name == PROVENANCE_BACKUP
                || (is_global
                    && (name == GLOBAL_REPLICA_FILE || name == GLOBAL_REPLICA_PENDING_FILE))
            {
                continue;
            }
            names.push(name);
        }
        names.sort();
        for name in names {
            match parse_artifact_name(&name) {
                None => problems.push(DoctorFinding {
                    code: "malformed-artifact-name",
                    detail: name,
                }),
                Some((_, _, kind)) if RETIRED_JOURNAL_KINDS.contains(&kind.as_str()) => {
                    *retired_kind_counts.entry(kind).or_insert(0) += 1;
                    hot_files.push(name);
                }
                Some((_, _, kind)) if !known_kind(&kind) => {
                    problems.push(DoctorFinding {
                        code: "unknown-artifact-kind",
                        detail: format!("{name}: {kind}"),
                    });
                }
                Some(_) => hot_files.push(name),
            }
        }
    }
    for kind in RETIRED_JOURNAL_KINDS {
        if let Some(count) = retired_kind_counts.get(kind) {
            advice.push(DoctorFinding {
                code: "retired-artifact-kind",
                detail: format!("{kind}: {count} hot artifacts"),
            });
        }
    }

    // Semantic checks run on the event stream: consumption, lane liveness,
    // and artifact references all derive from it.
    let events = read_events(&dir)?;
    for intent in events
        .iter()
        .filter(|event| event.event == "storage-intent")
    {
        let complete = storage_is_complete(&events, intent);
        if !complete {
            problems.push(DoctorFinding {
                code: "pending-storage-operation",
                detail: format!(
                    "{} {} → {}",
                    intent.storage_operation.as_deref().unwrap_or("unknown"),
                    intent.storage_source.as_deref().unwrap_or("unknown"),
                    intent.storage_destination.as_deref().unwrap_or("unknown")
                ),
            });
        }
    }
    for name in &hot_files {
        if !parse_artifact_name(name)
            .is_some_and(|(_, _, kind)| kind == JournalKind::Discussion.as_str())
        {
            continue;
        }
        let body = std::fs::read_to_string(dir.join(name))
            .with_context(|| format!("cannot read {}", dir.join(name).display()))?;
        let (questions, answers) = unrecorded_question_blocks(&body, &events, name);
        if !questions.is_empty() {
            problems.push(DoctorFinding {
                code: "unrecorded-question-block",
                detail: format!("{name}: {}", questions.join(", ")),
            });
        }
        if !answers.is_empty() {
            problems.push(DoctorFinding {
                code: "unrecorded-answer-block",
                detail: format!("{name}: {}", answers.join(", ")),
            });
        }
    }
    // Two uncorrected tips on one artifact are two answers to "what should a
    // successor read". A claim's own later checkpoints are ordinary progress
    // and replace its earlier ones; tips that remain across claims are
    // contested until a `--supersedes` edge converges them.
    for name in &hot_files {
        let claims = artifact_claims(&events, name);
        let superseded = superseded_checkpoints(&claims);
        let tips: Vec<(&ArtifactClaim, &ArtifactCheckpoint)> = claims
            .iter()
            .flat_map(|claim| {
                claim
                    .tip_checkpoints(&superseded)
                    .into_iter()
                    .map(move |checkpoint| (claim, checkpoint))
            })
            .collect();
        if tips.len() > 1 {
            problems.push(DoctorFinding {
                code: "contested-checkpoint-tip",
                detail: format!(
                    "{name}: {} uncorrected checkpoints ({})",
                    tips.len(),
                    tips.iter()
                        .map(|(claim, checkpoint)| format!(
                            "{} in {}",
                            checkpoint.checkpoint_id, claim.state.claim_id
                        ))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            });
        }
    }
    inspect_transition_integrity(&dir, &cold, &hot_files, &events, &mut problems)?;
    inspect_fork_marker_paths(&dir, &hot_files, &mut problems)?;
    inspect_amendments(&dir, &events, &mut problems);
    inspect_acceptances(&dir, &events, &mut problems);
    inspect_decision_bases(&dir, &cold, &events, &mut problems);
    inspect_entry_blocks(&dir, &cold, &events, &mut problems)?;
    inspect_relocations_and_redactions(&dir, &cold, &events, &mut problems)?;
    workbench::inspect(&dir, &events, &mut problems)?;
    attachments::inspect(&dir, &cold, &events, &mut problems, &mut advice)?;

    // A journal is addressed by the slugged path of its project. When that
    // path stops existing the journal becomes unreachable from anywhere, and
    // nothing errors: `journal open` reports an empty queue, which looks
    // exactly like a project with no backlog.
    let bindings = bindings_path(&dir);
    if bindings.is_file() {
        let text = std::fs::read_to_string(&bindings)
            .with_context(|| format!("cannot read {}", bindings.display()))?;
        for (index, line) in text.lines().enumerate() {
            if serde_json::from_str::<JournalBinding>(line)
                .is_ok_and(|binding| binding.schema == BINDING_SCHEMA)
            {
                continue;
            }
            problems.push(DoctorFinding {
                code: "malformed-binding",
                detail: format!("bindings.jsonl line {}", index + 1),
            });
        }
    }
    // A retired registration's missing anchor is the reason it was retired.
    let retired = registration_retirement(&dir)?.is_some();
    match recorded_anchor(&dir)?.as_deref() {
        Some(anchor) if !retired && !Path::new(anchor).is_dir() => problems.push(DoctorFinding {
            code: "orphaned-journal",
            detail: format!("bound to {anchor}, which no longer exists"),
        }),
        // A journal with no binding predates the record and gets one the next
        // time anything is written to it, so there is nothing to report.
        _ => {}
    }
    for candidate in split_journal_candidates(&dir, resolution.anchor.as_deref())? {
        advice.push(DoctorFinding {
            code: "split-journal",
            detail: format!(
                "{} holds artifacts for a project of this name; if this project moved, \
                 `arc journal rebind {}` adopts it",
                candidate.display(),
                candidate.display()
            ),
        });
    }
    for event in &events {
        if ["consumed", "reopened", "parked", "unparked", "archived"]
            .contains(&event.event.as_str())
        {
            if let Some(file) = &event.file {
                // Only artifact-shaped names are references; legacy or
                // hand-written prose in the file field is not a dangle.
                if parse_artifact_name(file).is_some()
                    && !dir.join(file).is_file()
                    && !cold.join(file).is_file()
                    && relocation(&events, file).is_none()
                {
                    problems.push(DoctorFinding {
                        code: "dangling-artifact-reference",
                        detail: format!("{} references {file}", event.event),
                    });
                }
            }
        }
    }

    let archivable = hot_files
        .iter()
        .filter(|name| {
            parse_artifact_name(name).is_some_and(|(_, _, kind)| {
                (is_actionable_kind(&kind) || kind == "memory") && is_consumed(&events, name)
            })
        })
        .count();
    if archivable > 0 {
        advice.push(DoctorFinding {
            code: "archivable-artifacts",
            detail: format!("{archivable} consumed actionable artifacts or retired memories remain in the hot dir; run journal archive --consumed"),
        });
    }

    let now = Utc::now();
    for lane in lanes_from_journal(&events, now)
        .into_iter()
        .filter(|lane| lane.state == "stale")
    {
        let age = now
            .signed_duration_since(lane.last_activity_time)
            .num_seconds()
            .max(0) as u64;
        advice.push(DoctorFinding {
            code: "stale-lane",
            detail: format!(
                "{} owned by {} idle {}",
                lane.topic,
                lane.owner,
                format_age(age)
            ),
        });
    }

    let live_memories = hot_files
        .iter()
        .filter(|name| {
            parse_artifact_name(name).is_some_and(|(_, _, kind)| kind == "memory")
                && !is_consumed(&events, name)
        })
        .count();
    if live_memories > 20 {
        advice.push(DoctorFinding {
            code: "too-many-memories",
            detail: format!("{live_memories} live memories; recall degrades; retire aggressively"),
        });
    }

    let exit = i32::from(!problems.is_empty());
    let report = DoctorReport {
        dir: dir.display().to_string(),
        problems,
        advice,
    };
    if json {
        println!("{}", serde_json::to_string(&report)?);
    } else {
        println!("problems:");
        if report.problems.is_empty() {
            println!("  (none)");
        }
        for finding in &report.problems {
            println!("  {}: {}", finding.code, finding.detail);
        }
        println!("advice:");
        if report.advice.is_empty() {
            println!("  (none)");
        }
        for finding in &report.advice {
            println!("  {}: {}", finding.code, finding.detail);
        }
    }
    Ok(exit)
}
