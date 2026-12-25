use super::*;

pub(super) const SPOOL_SCHEMA: &str = "arc-journal-spool/2";

/// The spool version whose events always carried a harness and session. Its
/// writes are still filed.
pub(super) const SPOOL_SCHEMA_V1: &str = "arc-journal-spool/1";

pub(super) const OUTBOX_DIR: &str = "outbox";

/// One journal write held in the repository for a later caller to file.
///
/// The journal lives outside the repository, so a process sandboxed to the
/// repository it is editing cannot write one. Its deferrals would survive only
/// in a transcript, which makes the record depend on somebody relaying it by
/// hand. A spooled write is the same write, parked where the sandbox does
/// reach, carrying the identity of whoever made it so promotion adds a carrier
/// rather than replacing an author.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct SpooledWrite {
    schema: String,
    /// The artifact this write would have created. Absent for a log line,
    /// which creates none; present exactly when `body` is.
    #[serde(skip_serializing_if = "Option::is_none")]
    filename: Option<String>,
    event: JournalEvent,
    body: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    attachments: Vec<attachments::BundledAttachment>,
}

/// The outbox a checkout rooted at `toplevel` holds. A linked worktree is its
/// own toplevel, so each change's spool lives inside the worktree that made it
/// and disappears with that worktree.
pub(super) fn outbox_in(toplevel: &Path) -> PathBuf {
    toplevel.join(".arc").join(OUTBOX_DIR)
}

/// The repository-local outbox, beside the ledger's other repository state.
pub(super) fn outbox_dir(cwd: &Path) -> Result<PathBuf> {
    let toplevel = crate::gitio::toplevel(cwd)
        .context("cannot spool a journal write outside a Git repository")?;
    Ok(outbox_in(&toplevel))
}

/// Create the outbox, ignored by the repository that holds it. A spooled write
/// is in-flight state, not project content, and committing one would file it
/// into history instead of the journal.
pub(super) fn ensure_outbox(dir: &Path, checkout: &Path) -> Result<()> {
    std::fs::create_dir_all(dir)
        .with_context(|| format!("cannot create outbox {}", dir.display()))?;
    let ignore = dir.join(".gitignore");
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&ignore)
    {
        Ok(mut file) => {
            use std::io::Write;
            file.write_all(b"*\n")?;
            use std::os::unix::fs::MetadataExt;
            let metadata = file.metadata()?;
            let owner = OutboxOwner {
                device: metadata.dev(),
                inode: metadata.ino(),
                emptied: false,
            };
            // Ownership grants cleanup permission; spooling needs only the outbox.
            let _ = outbox_owner_path(checkout)
                .and_then(|path| Ok(std::fs::write(path, serde_json::to_vec(&owner)?)?));
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => {
            return Err(error).with_context(|| format!("cannot write {}", ignore.display()))
        }
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
pub(super) struct OutboxOwner {
    device: u64,
    inode: u64,
    emptied: bool,
}

pub(super) fn outbox_owner_path(checkout: &Path) -> Result<PathBuf> {
    Ok(
        PathBuf::from(gitio::git(checkout, &["rev-parse", "--absolute-git-dir"])?)
            .join("arc-outbox-owner"),
    )
}

pub(super) fn outbox_owner(checkout: &Path) -> Result<Option<OutboxOwner>> {
    use std::os::unix::fs::MetadataExt;
    let owner = std::fs::read(outbox_owner_path(checkout)?)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<OutboxOwner>(&bytes).ok());
    let metadata = std::fs::symlink_metadata(outbox_in(checkout).join(".gitignore")).ok();
    Ok(owner.filter(|owner| {
        metadata.is_some_and(|metadata| {
            metadata.is_file() && metadata.dev() == owner.device && metadata.ino() == owner.inode
        })
    }))
}

/// Cleanup requires ownership and a successful promotion in this checkout.
pub(crate) fn outbox_emptied_by_arc(checkout: &Path) -> Result<bool> {
    Ok(outbox_owner(checkout)?.is_some_and(|owner| owner.emptied))
}

/// Whether a failed write means the journal is out of reach, rather than the
/// write being wrong. A directory this process may not create or write is the
/// sandbox case the outbox exists for; every other failure is a real one and
/// is reported rather than quietly diverted.
pub(super) fn out_of_reach(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause.downcast_ref::<std::io::Error>().is_some_and(|io| {
            matches!(
                io.kind(),
                std::io::ErrorKind::PermissionDenied
                    | std::io::ErrorKind::NotFound
                    | std::io::ErrorKind::ReadOnlyFilesystem
            )
        })
    })
}

/// Park one write in the outbox and say where it went.
pub(super) fn spool_write(
    ctx: &Ctx,
    stamp: &str,
    kind: &str,
    topic: &str,
    event: &JournalEvent,
    body: Option<&str>,
    attachments: Vec<attachments::BundledAttachment>,
) -> Result<i32> {
    let dir = outbox_dir(&ctx.cwd)?;
    ensure_outbox(&dir, &ctx.cwd)?;
    let name = uniquified(&format!("{stamp}-{kind}-{topic}.json"), |candidate| {
        dir.join(candidate).exists()
    })?;
    let path = dir.join(&name);
    let spooled = SpooledWrite {
        schema: SPOOL_SCHEMA.to_string(),
        filename: event.file.clone(),
        event: event.clone(),
        body: body.map(str::to_string),
        attachments,
    };
    let contents = serde_json::to_string_pretty(&spooled)?;
    // Exclusive creation, like the artifact write it stands in for: a
    // collision that survives name allocation must fail loudly rather than
    // overwrite a write nobody has filed yet.
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .with_context(|| {
                format!(
                    "cannot create {} (a spooled write with this second's timestamp already exists)",
                    path.display()
                )
            })?;
        f.write_all(contents.as_bytes())
            .with_context(|| format!("cannot write {}", path.display()))?;
    }
    println!("spooled: {}", path.display());
    Ok(0)
}

/// Every spool file, in timestamp order. The name carries the stamp, so
/// sorting by it orders the writes as they were made.
pub(super) fn spooled_paths(dir: &Path) -> Result<Vec<PathBuf>> {
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut paths = Vec::new();
    for entry in std::fs::read_dir(dir).with_context(|| format!("cannot read {}", dir.display()))? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_file() && path.extension().is_some_and(|ext| ext == "json") {
            paths.push(path);
        }
    }
    paths.sort();
    Ok(paths)
}

/// List what is waiting in the outbox, or file it into the journal.
pub(super) fn spool(ctx: &Ctx, promote: bool) -> Result<i32> {
    let dir = outbox_dir(&ctx.cwd)?;
    let paths = spooled_paths(&dir)?;
    if paths.is_empty() {
        println!("no spooled writes  {}", dir.display());
        return Ok(0);
    }
    if !promote {
        println!("{} spooled write(s)  {}", paths.len(), dir.display());
        for path in &paths {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            match read_spooled(path) {
                Ok((spooled, _)) => println!(
                    "  {name}  {}  {}",
                    spooled.event.event,
                    spooled.filename.as_deref().unwrap_or_else(|| spooled
                        .event
                        .message
                        .as_deref()
                        .unwrap_or(""))
                ),
                Err(error) => println!("  {name}  unreadable: {error:#}"),
            }
        }
        println!("file them with: arc journal spool --promote");
        return Ok(0);
    }

    promote_outbox(ctx, &paths)?;
    Ok(0)
}

/// File everything waiting in one outbox, saying what moved and what stayed.
///
/// The spool file is the only copy of a write until its event is appended, so
/// the transaction that files a write also removes its file, and a file that
/// cannot be read or filed is left where it is and reported. The
/// caller supplies the paths, so the same promotion serves an outbox in this
/// checkout and one in a change's worktree.
pub(super) fn promote_outbox(ctx: &Ctx, paths: &[PathBuf]) -> Result<()> {
    use crate::operation_println as println;
    let journal = resolve_dir(&ctx.cwd)?;
    let _transition = lock_journal_transition(&journal)?;
    std::fs::create_dir_all(&journal)
        .with_context(|| format!("cannot create archive dir {}", journal.display()))?;
    let promoter = promoting_actor(ctx);
    let mut promoted = 0usize;
    let mut kept = 0usize;
    for path in paths {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        // A file arc cannot read is reported and left where it is: deleting a
        // write nobody could file would destroy the only copy of it.
        let (spooled, entry) = match read_spooled(path) {
            Ok(read) => read,
            Err(error) => {
                println!("kept {name}: {error:#}");
                kept += 1;
                continue;
            }
        };
        match promote_one(ctx, &journal, entry, &spooled, promoter.as_deref()) {
            Ok(filed) => {
                println!("promoted {name}{filed}");
                promoted += 1;
            }
            Err(error) => {
                println!("kept {name}: {error:#}");
                kept += 1;
            }
        }
    }
    if promoted > 0 && kept == 0 {
        if let Some(path) = paths.first() {
            let checkout = path
                .parent()
                .and_then(Path::parent)
                .and_then(Path::parent)
                .context("outbox path has no checkout")?;
            if let Some(mut owner) = outbox_owner(checkout)? {
                owner.emptied = true;
                std::fs::write(outbox_owner_path(checkout)?, serde_json::to_vec(&owner)?)?;
            }
        }
    }
    println!("promoted {promoted}, kept {kept}");
    Ok(())
}

/// File any journal writes an executor spooled in `worktree`.
///
/// An executor that cannot reach the journal spools into the outbox of the
/// worktree it is confined to, and that outbox is deleted with the worktree.
/// Promotion therefore belongs to every command that reads a change's
/// worktree, and it is advisory: a spool that cannot be filed from here is
/// named and left intact, never a reason to stop the command that found it.
///
/// Promotion empties the outbox it reads, so a sandbox bounds which worktree
/// it will look in: a recorded checkout outside the prefix keeps its spool.
pub fn promote_worktree_spool(ctx: &Ctx, worktree: &Path) {
    use crate::operation_println as println;
    if !ctx.admits_path(worktree) {
        return;
    }
    let Some((dir, paths)) = waiting_spool(worktree) else {
        return;
    };
    println!("spool: {} write(s)  {}", paths.len(), dir.display());
    if let Err(error) = promote_outbox(ctx, &paths) {
        eprintln!(
            "warning: spooled journal writes in {} were left unfiled ({error:#}); file them with \
             `arc journal spool --promote` from {}",
            dir.display(),
            worktree.display()
        );
    }
}

/// The outbox of `worktree` and the writes waiting in it, or `None` when none
/// are. A pure read: reporting a spool must not create the directory that
/// would hold one, and a pruned worktree simply has nothing waiting.
pub fn waiting_spool(worktree: &Path) -> Option<(PathBuf, Vec<PathBuf>)> {
    let dir = outbox_in(worktree);
    let paths = spooled_paths(&dir).ok()?;
    (!paths.is_empty()).then_some((dir, paths))
}

/// The write an outbox entry holds, and the entry as it was read.
pub(super) fn read_spooled(path: &Path) -> Result<(SpooledWrite, SpooledEntry)> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
    let spooled: SpooledWrite = serde_json::from_str(&text)
        .with_context(|| format!("malformed spooled write in {}", path.display()))?;
    if spooled.schema != SPOOL_SCHEMA && spooled.schema != SPOOL_SCHEMA_V1 {
        bail!(
            "spooled write in {} is {}, not {SPOOL_SCHEMA}",
            path.display(),
            spooled.schema
        );
    }
    if spooled.filename.is_some() != spooled.body.is_some() {
        bail!(
            "spooled write in {} names an artifact without a body, or the reverse",
            path.display()
        );
    }
    for attachment in &spooled.attachments {
        attachment.validate_and_decode()?;
    }
    let entry = SpooledEntry::new(path, text.as_bytes())?;
    Ok((spooled, entry))
}

/// File one spooled write through the recoverable journal transaction.
pub(super) fn promote_one(
    ctx: &Ctx,
    journal: &Path,
    retired: SpooledEntry,
    spooled: &SpooledWrite,
    promoter: Option<&str>,
) -> Result<String> {
    let mut filed = String::new();
    // The identity is carried verbatim: promotion records who filed the write,
    // never who moved it. The promoting caller is named beside it.
    let mut event = spooled.event.clone();
    if event.item_key.is_some() {
        if let Some(existing) = already_recorded(
            &read_events(journal)?,
            event.source.as_ref(),
            event.item_key.as_deref(),
        ) {
            bail!("{existing}; source item already filed");
        }
    }
    for attachment in &spooled.attachments {
        let (id, _) = attachment.validate_and_decode()?;
        attachments::check_destination_available(journal, &id)?;
    }
    event.promoted_by = promoter.map(str::to_string);
    if let (Some(filename), Some(body)) = (&spooled.filename, &spooled.body) {
        let (_, _) = check_artifact_name(ctx, filename)?;
        // The name is allocated where the journal is reachable, which is here
        // rather than where the write was parked: what a spooled artifact
        // collides with is whatever was filed while it waited.
        let filename = allocate_artifact_name(journal, filename)?;
        let path = journal.join(&filename);
        event.file = Some(filename.clone());
        let staged: Vec<StagedAttachment> = spooled
            .attachments
            .iter()
            .cloned()
            .map(|attachment| StagedAttachment {
                storage: crate::journal_exchange::HOT_STORAGE.to_string(),
                attachment,
            })
            .collect();
        commit_body_and_events_staged(
            ctx,
            journal,
            &filename,
            None,
            body.clone(),
            std::slice::from_ref(&event),
            staged,
            false,
            Some(retired),
        )?;
        filed = format!(" -> {}", path.display());
    } else {
        bind_before_append(ctx, journal);
        let events = lock_journal_events(journal)?;
        commit_events_locked(
            journal,
            std::slice::from_ref(&event),
            Some(retired),
            FailedAppend::WithdrawIntent,
            &events,
        )?;
    }
    Ok(filed)
}

/// Who is filing a spooled write. A declared actor names them; without one,
/// the harness is all that is known, and naming it is better than a promotion
/// that says nobody carried it. With neither, nobody is named.
pub(super) fn promoting_actor(ctx: &Ctx) -> Option<String> {
    declared_actor(ctx).or_else(|| identity(ctx).0)
}

/// Whether the journal directory can be written, and where writes go when it
/// cannot. Reported rather than enforced: an unwritable journal is the case
/// the outbox exists for, not a failure.
pub fn writability(cwd: &Path) -> Result<(PathBuf, Option<PathBuf>)> {
    let dir = resolve_dir(cwd)?;
    let probe = std::fs::create_dir_all(&dir).and_then(|()| {
        let path = dir.join(format!(".probe-{}.tmp", crate::ids::new_identifier()));
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        std::fs::remove_file(&path)
    });
    match probe {
        Ok(()) => Ok((dir, None)),
        Err(_) => Ok((dir, Some(outbox_dir(cwd)?))),
    }
}
