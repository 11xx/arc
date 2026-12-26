use super::*;

/// A detached checkout that lives only as long as one evaluation.
///
/// A synthesized merge is on no branch, so gating it needs a tree of its own.
/// Removal covers preparation errors and failing gates. Preparation that
/// changes source preserves the checkout for inspection.
pub(in crate::commands) struct ScratchWorktree {
    repo: PathBuf,
    pub(in crate::commands) path: PathBuf,
    preserve: bool,
    landing: Option<std::fs::File>,
    pub(in crate::commands) preparation_ms: u64,
    pub(in crate::commands) preparation_interval: Option<(u64, u64)>,
    pub(in crate::commands) hook_interval: Option<(u64, u64)>,
}

const LANDING_OWNER: &str = "arc-scratch-landing";

pub(super) const SCRATCH_WORKTREE_OWNER_FILE: &str = "arc-scratch-owner";

pub(super) const SCRATCH_WORKTREE_OWNER_TAG: &str = "arc-scratch-worktree/1";

pub(super) fn scratch_worktree_owned(repo: &Path, path: &Path) -> bool {
    let Ok(common) = gitio::common_dir(repo).and_then(|dir| Ok(std::fs::canonicalize(dir)?)) else {
        return false;
    };
    let Ok(admin) = gitio::worktree_admin_dir(path) else {
        return false;
    };
    if !admin.starts_with(common.join("worktrees")) {
        return false;
    }
    std::fs::read_to_string(admin.join(SCRATCH_WORKTREE_OWNER_FILE))
        .ok()
        .as_deref()
        .map(str::trim)
        == Some(SCRATCH_WORKTREE_OWNER_TAG)
}

impl ScratchWorktree {
    pub(in crate::commands) fn create(repo: &Path, path: PathBuf, revision: &str) -> Result<Self> {
        Self::create_for_probe(repo, path, revision)?.prepare()
    }

    pub(in crate::commands) fn create_for_landing(
        repo: &Path,
        path: PathBuf,
        revision: &str,
        attempt: &str,
    ) -> Result<Self> {
        let mut scratch = Self::allocate(repo, path, revision)?;
        let admin = gitio::worktree_admin_dir(&scratch.path)?;
        let mut owner = std::fs::File::create_new(admin.join(LANDING_OWNER))?;
        owner.try_lock()?;
        owner.write_all(attempt.as_bytes())?;
        scratch.landing = Some(owner);
        scratch.hook_interval = gitio::populate_checkout_timed(&scratch.path)?;
        scratch.prepare()
    }

    fn prepare(mut self) -> Result<Self> {
        let preparing = Instant::now();
        let prep_start = crate::verification_timing::monotonic_ns();
        if let Err(error) = crate::warm_worktree::prepare(&self.path) {
            self.preserve = error.is::<crate::warm_worktree::SourceMutation>();
            return Err(error);
        }
        let prep_end = crate::verification_timing::monotonic_ns();
        self.preparation_ms = preparing.elapsed().as_millis() as u64;
        self.preparation_interval = prep_start.zip(prep_end).filter(|(start, end)| end >= start);
        Ok(self)
    }

    /// Environment probes observe source without running build preparation.
    pub(in crate::commands) fn create_for_probe(
        repo: &Path,
        path: PathBuf,
        revision: &str,
    ) -> Result<Self> {
        let mut scratch = Self::allocate(repo, path, revision)?;
        scratch.hook_interval = gitio::populate_checkout_timed(&scratch.path)?;
        Ok(scratch)
    }

    fn allocate(repo: &Path, path: PathBuf, revision: &str) -> Result<Self> {
        Self::register(repo, &path, revision)?;
        Ok(Self {
            repo: repo.to_path_buf(),
            path,
            preserve: false,
            landing: None,
            preparation_ms: 0,
            preparation_interval: None,
            hook_interval: None,
        })
    }

    fn register(repo: &Path, path: &Path, revision: &str) -> Result<()> {
        let display = path.display().to_string();
        let repository = gitio::primary_worktree(repo).unwrap_or_else(|_| repo.to_path_buf());
        if let Some(prefix) = config::excluded_by_sandbox(&repository, path)? {
            bail!("{display} lies outside the sandbox at {}", prefix.display());
        }
        let resolved = config::resolved(path);
        let registered = gitio::worktree_inventory(repo)
            .map(|entries| {
                entries
                    .iter()
                    .any(|entry| entry.path == path || config::resolved(&entry.path) == resolved)
            })
            .unwrap_or(false);
        if std::fs::symlink_metadata(path).is_ok() || registered {
            // Only remove a stale scratch worktree that carries arc's scratch
            // ownership marker; never force-remove an unowned path or worktree.
            if scratch_worktree_owned(repo, path) {
                let _ = gitio::git(repo, &["worktree", "remove", "--force", &display]);
            } else {
                bail!(
                    "{display} exists and does not carry arc scratch ownership; move or remove \
                     it and run this again"
                );
            }
        }
        if std::fs::symlink_metadata(path).is_ok() {
            bail!(
                "{display} exists and is not a worktree arc can remove; delete it and run this \
                 again"
            );
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("cannot create {}", parent.display()))?;
        }
        gitio::git(
            repo,
            &[
                "worktree",
                "add",
                "--no-checkout",
                "--detach",
                &display,
                revision,
            ],
        )?;
        let admin = match gitio::worktree_admin_dir(path) {
            Ok(admin) => admin,
            Err(error) => {
                let _ = gitio::git(repo, &["worktree", "remove", "--force", &display]);
                return Err(error);
            }
        };
        if let Err(error) = std::fs::write(
            admin.join(SCRATCH_WORKTREE_OWNER_FILE),
            SCRATCH_WORKTREE_OWNER_TAG,
        ) {
            let _ = gitio::git(repo, &["worktree", "remove", "--force", &display]);
            return Err(error).with_context(|| {
                format!("cannot record scratch ownership in {}", admin.display())
            });
        }
        Ok(())
    }
}

/// Recovery can run from a different checkout. Only the registered, detached
/// scratch bearing this attempt's marker is disposable, after its owner exits.
pub(in crate::commands) fn remove_landing_scratch(repo: &Path, attempt: &str) -> Result<()> {
    use std::os::fd::AsRawFd;

    let suffix = format!("-landing-{attempt}");
    for entry in gitio::worktree_inventory(repo)? {
        let path = &entry.path;
        if entry.branch.is_some()
            || entry.bare
            || entry.prunable
            || !path
                .as_os_str()
                .as_encoded_bytes()
                .ends_with(suffix.as_bytes())
            || !scratch_worktree_owned(repo, path)
        {
            continue;
        }
        let admin = gitio::worktree_admin_dir(path)?;
        let mut owner = std::fs::File::open(admin.join(LANDING_OWNER))?;
        owner
            .try_lock()
            .with_context(|| format!("scratch worktree {} in use", path.display()))?;
        let mut recorded = String::new();
        owner.read_to_string(&mut recorded)?;
        if recorded != attempt {
            continue;
        }
        let dir = open_dir_nofollow(&admin)?;
        let _head = acquire_admin_head_lock(dir.as_raw_fd())?;
        if verify_admin_detached_and_gitdir(dir.as_raw_fd(), &admin, path)? {
            gitio::remove_worktree(repo, path, true)?;
        }
    }
    Ok(())
}

impl status::EvaluationCheckout for ScratchWorktree {
    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScratchWorktree {
    fn drop(&mut self) {
        if self.preserve {
            if let Some(owner) = &self.landing {
                if let Err(error) = owner.set_len(0) {
                    eprintln!("warning: cannot clear landing scratch marker ({error})");
                }
            }
            return;
        }
        let display = self.path.display().to_string();
        if !scratch_worktree_owned(&self.repo, &self.path) {
            eprintln!(
                "warning: skipping removal of scratch worktree {display} without arc scratch ownership"
            );
            return;
        }
        if let Err(error) = gitio::git(&self.repo, &["worktree", "remove", "--force", &display]) {
            eprintln!("warning: could not remove the scratch worktree {display} ({error:#})");
        }
    }
}
