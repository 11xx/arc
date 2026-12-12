//! A failed Git removal can leave a directory after dropping its registration.

use crate::{context::shell_quote, gitio};
use anyhow::{bail, ensure, Context, Result};
use std::fs::{self, File};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

/// Hold the original directories open across Git's unlink operations. Their
/// inode numbers cannot be recycled for replacement directories during the call.
fn directory(path: &Path) -> Result<File> {
    Ok(File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)?)
}

fn identity(meta: &fs::Metadata) -> (u64, u64) {
    (meta.dev(), meta.ino())
}

struct Checkout<'a> {
    common: PathBuf,
    path: PathBuf,
    root: File,
    admin: PathBuf,
    registration: File,
    marker: fs::Metadata,
    branch: &'a str,
    tip: String,
    head: String,
    attached: Option<String>,
}

impl<'a> Checkout<'a> {
    fn capture(cwd: &Path, path: &Path, branch: &'a str) -> Result<Self> {
        let root = directory(path)?;
        let path = path.canonicalize()?;
        let common = gitio::common_dir(cwd)?;
        let admin = gitio::worktree_admin_dir(&path)?;
        let registration = directory(&admin)?;
        let marker = fs::symlink_metadata(path.join(".git"))?;
        ensure!(
            gitio::common_dir(&path)? == common,
            "checkout repository changed"
        );
        let tip = gitio::fresh_branch_head(cwd, branch)?;
        let attached = gitio::current_branch(&path)?;
        let head = gitio::head(&path)?;
        ensure!(
            attached
                .as_deref()
                .is_none_or(|name| name == branch && head == tip),
            "worktree branch changed"
        );
        Ok(Self {
            common,
            path,
            root,
            admin,
            registration,
            marker,
            branch,
            tip,
            head,
            attached,
        })
    }

    fn remaining(&self) -> Result<String> {
        let tip = gitio::fresh_branch_head(&self.common, self.branch)?;
        ensure!(tip == self.tip, "branch moved to {tip}");
        let inventory = gitio::worktree_inventory(&self.common)?;
        ensure!(!inventory.is_empty(), "empty Git inventory");
        let (dev, ino) = identity(&self.root.metadata()?);
        ensure!(
            identity(&fs::symlink_metadata(&self.path)?) == (dev, ino),
            "directory replaced"
        );
        let marker = self.path.join(".git");
        let marker_present = match fs::symlink_metadata(&marker) {
            Ok(now) => {
                let old = &self.marker;
                ensure!(
                    identity(old) == identity(&now)
                        && (old.ctime(), old.ctime_nsec()) == (now.ctime(), now.ctime_nsec()),
                    "checkout marker changed"
                );
                true
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(error) => return Err(error.into()),
        };
        let mut matches = inventory.iter().filter(|e| e.path == self.path);
        if let Some(entry) = matches.next() {
            ensure!(
                !entry.prunable
                    && matches.next().is_none()
                    && entry.branch == self.attached
                    && marker_present
                    && gitio::worktree_admin_dir(&self.path)? == self.admin
                    && identity(&fs::symlink_metadata(&self.admin)?)
                        == identity(&self.registration.metadata()?)
                    && gitio::head(&self.path)? == self.head,
                "registration changed"
            );
            return Ok("worktree still registered. Inspect local content before retrying.".into());
        }
        // Git can stop walking the directory before it reaches the original
        // .git file. A dangling pointer alone cannot establish registration.
        ensure!(
            matches!(fs::symlink_metadata(&self.admin), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
                && !inventory
                    .iter()
                    .any(|e| e.branch.as_deref() == Some(self.branch)),
            "conflicting checkout evidence"
        );
        ensure!(
            self.head == tip || gitio::held_commit(&self.common, &self.head)?,
            "detached commit unavailable"
        );
        self.recovery(dev, ino)
    }

    /// Reserve a fresh sibling before checkout. Never use the residue as
    /// the destination, even if the directory appears empty.
    fn recovery(&self, dev: u64, ino: u64) -> Result<String> {
        let path = self.path.to_str().context("non-UTF8 checkout path")?;
        let common = shell_quote(self.common.to_str().context("non-UTF8 Git directory")?);
        let branch = shell_quote(&format!("refs/heads/{}", self.branch));
        let dest = shell_quote(&format!("{path}.arc-recovered"));
        let admin = shell_quote(
            self.admin
                .to_str()
                .context("non-UTF8 administrative path")?,
        );
        let source = shell_quote(path);
        let tip = shell_quote(&self.tip);
        let head = shell_quote(&self.head);
        Ok(format!(
            "unregistered residue. Preserve the remaining files. Recover committed files separately.\n\
             recover: test \"$(stat -c %d:%i -- {source})\" = '{dev}:{ino}' && test ! -e {admin} && test ! -L {admin} && \
             test \"$(git --git-dir={common} show-ref --verify --hash {branch})\" = {tip} && \
             mkdir -m 700 -- {dest} && git --git-dir={common} -c core.hooksPath=/dev/null worktree add --detach -- {dest} {head}"
        ))
    }
}

/// The caller has selected a checkout and authorized this one removal.
/// Never infer permission to delete its branch from a failed operation.
pub(super) fn remove(cwd: &Path, path: &Path, branch: &str, force: bool) -> Result<()> {
    let before = Checkout::capture(cwd, path, branch)
        .with_context(|| format!("cannot establish checkout identity for {}", path.display()))?;
    if let Err(error) = gitio::remove_worktree(cwd, path, force) {
        let message = format!("{error:#}");
        let detail = message
            .split_once(" failed: ")
            .map_or(message.as_str(), |(_, detail)| detail);
        let reason = if detail.trim().is_empty() || detail.contains("--force") {
            "Git refused removal"
        } else {
            detail
        };
        let state = before.remaining().unwrap_or_else(|error| {
            format!("state unknown ({error:#}). Preserve the path and inspect the repository.")
        });
        bail!(
            "cannot remove {}: {reason}\nBefore removal: {branch} at {}, checkout HEAD {}\n{state}",
            path.display(),
            before.tip,
            before.head
        );
    }
    Ok(())
}
