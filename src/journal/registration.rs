use super::*;

/// Which project a journal belongs to, recorded append-only in `bindings.jsonl`
/// beside the artifacts.
///
/// This is metadata about the journal rather than an entry in the project's
/// narrative, so it lives apart from `events.jsonl`: a reader asking what
/// happened on this project should not have to skip over bookkeeping about
/// where the journal itself lives.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct JournalBinding {
    pub(super) schema: String,
    pub(super) ts: String,
    pub(super) event: String,
    pub(super) anchor: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) previous_anchor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) harness: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) session: Option<String>,
    /// Why the registration was retired or restored, on those events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) reason: Option<String>,
}

pub(super) const BINDING_SCHEMA: &str = "journal-binding/1";

pub(super) fn bindings_path(dir: &Path) -> PathBuf {
    dir.join("bindings.jsonl")
}

pub(super) fn read_bindings(dir: &Path) -> Result<Vec<JournalBinding>> {
    let path = bindings_path(dir);
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("cannot read {}", path.display()))?;
    // Fails open like the event log: one bad line is not a reason to refuse
    // every command that touches the journal.
    Ok(text
        .lines()
        .filter_map(|line| serde_json::from_str::<JournalBinding>(line).ok())
        .filter(|binding| binding.schema == BINDING_SCHEMA)
        .collect())
}

/// State that the journal in `dir` belongs to `anchor`, recording where it was
/// bound before. A journal is addressed by the slugged path of its project, so
/// a journal that travels — moved, or copied into a sandbox — needs the record
/// to say which project it now belongs to; without it, the directory is read as
/// its old project's, in a place that project does not live.
pub(crate) fn record_binding(
    dir: &Path,
    event: &str,
    anchor: &Path,
    previous: &Path,
    harness: Option<String>,
    session: Option<String>,
) -> Result<()> {
    append_binding(
        dir,
        &JournalBinding {
            schema: BINDING_SCHEMA.to_string(),
            ts: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
            event: event.to_string(),
            anchor: anchor.display().to_string(),
            previous_anchor: Some(previous.display().to_string()),
            harness,
            session,
            reason: None,
        },
    )
}

pub(super) fn append_binding(dir: &Path, binding: &JournalBinding) -> Result<()> {
    let _events = lock_journal_events(dir)?;
    write_binding(dir, binding)
}

/// Append one binding; the caller holds the journal's events lock.
pub(super) fn write_binding(dir: &Path, binding: &JournalBinding) -> Result<()> {
    use std::io::Write;
    let path = bindings_path(dir);
    let mut line = serde_json::to_string(binding)?;
    line.push('\n');
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .with_context(|| format!("cannot open {}", path.display()))?;
    file.write_all(line.as_bytes())
        .with_context(|| format!("cannot append to {}", path.display()))?;
    crate::feed::binding_written(dir);
    Ok(())
}

/// The path this journal is bound to, as last recorded.
pub(crate) fn recorded_anchor(dir: &Path) -> Result<Option<String>> {
    Ok(read_bindings(dir)?.pop().map(|binding| binding.anchor))
}

/// A registration taken out of the workspace registry, as its `retired`
/// binding records it.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct Retirement {
    pub retired_at: String,
    pub anchor: String,
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
}

/// The retirement in force for this journal's registration. It is in force
/// while the newest binding is the `retired` one: a `restored` binding, a
/// rebind, or a write from a checkout that resolves here ends it.
pub(crate) fn registration_retirement(dir: &Path) -> Result<Option<Retirement>> {
    Ok(read_bindings(dir)?
        .pop()
        .filter(|binding| binding.event == "retired")
        .map(|binding| Retirement {
            retired_at: binding.ts,
            anchor: binding.anchor,
            reason: binding.reason,
            harness: binding.harness,
            session: binding.session,
        }))
}

/// One artifact retiring a registration would strand.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct HeldArtifact {
    pub file: String,
    pub kind: String,
    /// Questions on it nobody has answered.
    pub open_questions: usize,
}

/// A claim nothing has ended. An active one is live ownership.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct HeldClaim {
    pub file: String,
    pub claim_id: String,
    pub actor: String,
    pub harness: String,
    pub active: bool,
}

/// What a journal still holds that retiring its registration would strand.
#[derive(Debug, Clone, Default, Serialize)]
pub(crate) struct JournalHoldings {
    /// Unconsumed actionable artifacts in hot storage.
    pub unresolved: Vec<HeldArtifact>,
    /// Transitions and storage moves that have not finished.
    pub pending: Vec<String>,
    /// Open claims on hot artifacts.
    pub claims: Vec<HeldClaim>,
    /// Open workbenches, as `journal workbench list` lists them. They stay in
    /// the journal with their records, so they refuse nothing.
    pub workbenches: Vec<WorkbenchRow>,
}

impl JournalHoldings {
    pub(crate) fn active_claims(&self) -> impl Iterator<Item = &HeldClaim> {
        self.claims.iter().filter(|claim| claim.active)
    }

    /// Anything that blocks retirement even when unresolved items are archived
    /// with it: unfinished storage work and live ownership.
    pub(crate) fn blocks_archiving(&self) -> bool {
        !self.pending.is_empty() || self.active_claims().next().is_some()
    }
}

/// Read what a journal holds, open workbenches measured, from one read of
/// its events. Takes no lock.
pub(crate) fn journal_holdings(dir: &Path) -> Result<JournalHoldings> {
    let events = read_events(dir)?;
    let mut holdings = artifact_holdings(dir, &events)?;
    holdings.workbenches = workbench::open_rows_full_in(dir, &events);
    Ok(holdings)
}

/// What a journal's artifacts hold, the part a retirement can refuse on.
/// Takes no lock, so the retirement can repeat it under the events lock.
pub(super) fn artifact_holdings(dir: &Path, events: &[JournalEvent]) -> Result<JournalHoldings> {
    let now = Utc::now();
    let mut holdings = JournalHoldings::default();
    let mut names = sorted_artifact_names(dir)?;
    for event in events.iter().filter(|e| e.event == "storage-intent") {
        if let Some(file) = &event.file {
            if pending_storage(events, file).is_some() && !names.contains(file) {
                names.push(file.clone());
            }
        }
    }
    for name in names {
        let Some((_, _, kind)) = parse_artifact_name(&name) else {
            continue;
        };
        if pending_storage(events, &name).is_some() || pending_transition(dir, events, &name) {
            holdings.pending.push(name);
            continue;
        }
        for claim in open_artifact_claims(events, &name) {
            holdings.claims.push(HeldClaim {
                file: name.clone(),
                claim_id: claim.state.claim_id.clone(),
                actor: claim.state.owner.actor.clone(),
                harness: claim.state.owner.harness.clone(),
                active: state::claim_timing_at(&claim.state, now).active,
            });
        }
        if is_actionable_kind(&kind) && !is_consumed(events, &name) {
            holdings.unresolved.push(HeldArtifact {
                open_questions: unanswered_questions(events, &name).len(),
                file: name,
                kind,
            });
        }
    }
    Ok(holdings)
}

/// Retire this journal's registration, recording `reason`.
///
/// Unresolved artifacts refuse it unless `archive_unresolved` moves each to the
/// cold archive first, shelved as unresolved with the reason as its note.
/// Unfinished storage work and active claims refuse it either way. The final
/// check and the `retired` binding share the events lock, so an artifact filed
/// while the retirement runs refuses it rather than being stranded. Returns
/// the artifacts archived.
pub(crate) fn retire_registration(
    ctx: &Ctx,
    dir: &Path,
    anchor: &str,
    reason: &str,
    archive_unresolved: bool,
) -> Result<Vec<String>> {
    let _transition = lock_journal_transition(dir)?;
    let holdings = artifact_holdings(dir, &read_events(dir)?)?;
    refuse_retirement(&holdings, archive_unresolved)?;
    let mut archived = Vec::new();
    if archive_unresolved {
        let events = read_events(dir)?;
        for held in &holdings.unresolved {
            let acknowledged: Vec<String> = open_artifact_claims(&events, &held.file)
                .into_iter()
                .map(|claim| claim.state.claim_id)
                .collect();
            archive_stored(ctx, dir, &held.file, Some(reason), &acknowledged, true)
                .with_context(|| format!("cannot archive {}", held.file))?;
            archived.push(held.file.clone());
        }
    }
    let _events = lock_journal_events(dir)?;
    let holdings = artifact_holdings(dir, &read_events(dir)?)?;
    refuse_retirement(&holdings, false)
        .context("the journal changed while it was being retired")?;
    if Path::new(anchor).is_dir() {
        bail!("the anchor {anchor} exists; its registration cannot be retired");
    }
    let (harness, session) = identity(ctx);
    write_binding(
        dir,
        &JournalBinding {
            schema: BINDING_SCHEMA.to_string(),
            ts: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
            event: "retired".to_string(),
            anchor: anchor.to_string(),
            previous_anchor: None,
            harness,
            session,
            reason: Some(reason.to_string()),
        },
    )?;
    Ok(archived)
}

pub(super) fn refuse_retirement(
    holdings: &JournalHoldings,
    archive_unresolved: bool,
) -> Result<()> {
    if !holdings.pending.is_empty() {
        bail!(
            "unfinished transitions or storage moves: {}; finish them first (arc journal doctor names each)",
            holdings.pending.join(", ")
        );
    }
    let active: Vec<String> = holdings
        .active_claims()
        .map(|claim| format!("{} on {} ({})", claim.claim_id, claim.file, claim.actor))
        .collect();
    if !active.is_empty() {
        bail!("active claims: {}", active.join(", "));
    }
    if !archive_unresolved && !holdings.unresolved.is_empty() {
        let files: Vec<&str> = holdings
            .unresolved
            .iter()
            .map(|held| held.file.as_str())
            .collect();
        bail!(
            "unresolved artifacts: {}; resolve them, or pass --archive-unresolved to shelve them with the retirement",
            files.join(", ")
        );
    }
    Ok(())
}

/// End a retirement, recording `reason`. Archived artifacts stay archived;
/// `journal unarchive` brings each back from the project's checkout.
pub(crate) fn restore_registration(ctx: &Ctx, dir: &Path, reason: &str) -> Result<String> {
    let _events = lock_journal_events(dir)?;
    let Some(retirement) = registration_retirement(dir)? else {
        bail!("{} is not retired", dir.display());
    };
    let (harness, session) = identity(ctx);
    write_binding(
        dir,
        &JournalBinding {
            schema: BINDING_SCHEMA.to_string(),
            ts: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
            event: "restored".to_string(),
            anchor: retirement.anchor.clone(),
            previous_anchor: None,
            harness,
            session,
            reason: Some(reason.to_string()),
        },
    )?;
    Ok(retirement.anchor)
}

/// Record which project this journal belongs to, once, the first time anything
/// is written to it. A journal is addressed by the slugged path of its Git
/// anchor, so moving the project silently starts a fresh one and strands the
/// old — and nothing in the old directory says where it came from. Advisory
/// like the rest of the journal: a failure to record the binding never unwinds
/// the artifact that was the point of the command.
pub(super) fn ensure_bound(ctx: &Ctx, dir: &Path) -> Result<()> {
    if is_global_dir(dir)? {
        ensure_global_replica(dir)?;
        return Ok(());
    }
    // The question is whether a binding was recorded, not whether a file
    // exists: an empty or unreadable bindings file would otherwise suppress
    // the record forever.
    let recorded = recorded_anchor(dir)?;
    // Only a checkout whose journal this is can state that it owns it. A
    // write naming another journal, as a registration's retirement does from
    // wherever it runs, says nothing about where that journal belongs.
    let Ok(resolution) = resolve(&ctx.cwd) else {
        return Ok(());
    };
    if resolution.directory != dir {
        return Ok(());
    }
    let Some(anchor) = resolution.anchor else {
        return Ok(());
    };
    if resolution.relative_config_prefix {
        match config::load()
            .and_then(|cfg| crate::registry::remember_relative_checkout(&cfg, &anchor))
        {
            Ok(()) => {}
            Err(error) => {
                eprintln!(
                    "warning: could not record relative checkout index for {}: {error:#}",
                    anchor.display()
                );
            }
        }
    }
    // A write from the project re-registers a retired journal.
    let retired = registration_retirement(dir)?.is_some();
    if let Some(recorded) = recorded.as_deref() {
        // Two different paths can slug to one journal directory, because the
        // slug maps `/` and `.` alike. A dead anchor there names a project that
        // is gone while this one resolves to the very same journal, so the
        // record is simply wrong about who owns it.
        //
        // Restating is safe only while there is no history to inherit. arc
        // cannot tell "this project moved between colliding paths" from "a
        // different project of that name was deleted", and in the second case a
        // silent restatement would hand one project another's artifacts. So a
        // journal holding history keeps its dead anchor and is reported as an
        // orphan; adopting it stays `rebind`'s explicit job.
        let stale = !Path::new(recorded).is_dir();
        if !retired && (!stale || recorded == anchor.to_string_lossy() || holds_history(dir)?) {
            return Ok(());
        }
    }
    let (harness, session) = identity(ctx);
    append_binding(
        dir,
        &JournalBinding {
            schema: BINDING_SCHEMA.to_string(),
            ts: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
            event: "bound".to_string(),
            anchor: anchor.display().to_string(),
            previous_anchor: recorded,
            harness,
            session,
            reason: None,
        },
    )
}

/// Register this project, so that opening a change is enough to make it
/// discoverable. The journal root is what enumerates projects, so a repository
/// whose ledger has changes but whose journal was never written would be
/// invisible to every cross-project view — the one place arc's own structure,
/// rather than habit, has to guarantee the project is known.
///
/// Advisory: nothing about opening a change depends on this succeeding, and a
/// journal that already carries a binding is left exactly as it is.
pub(crate) fn register_project(ctx: &Ctx) -> Result<()> {
    let dir = resolve_dir(&ctx.cwd)?;
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("cannot create journal dir {}", dir.display()))?;
    ensure_bound(ctx, &dir)
}
