use super::*;

/// Whether `cwd` snapshots and checks tracked content only, without traversing
/// or staging untracked trees.
///
/// Applies when the repository explicitly hides untracked files
/// (`status.showUntrackedFiles = no`), when `cwd` is bound to a bare repository
/// through an explicit external `GIT_WORK_TREE`, or when the checkout root has
/// no colocated `.git` entry (external work tree such as a dotfiles home).
pub(super) fn config_file_may_set_show_untracked(path: &Path) -> bool {
    match fs::read(path) {
        Ok(bytes) => {
            let lower: Vec<u8> = bytes.iter().map(u8::to_ascii_lowercase).collect();
            let text = String::from_utf8_lossy(&lower);
            text.contains("showuntrackedfiles") || text.contains("[include")
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
        Err(_) => true,
    }
}

pub(super) fn git_config_may_set_show_untracked(repo: &answers::Repository) -> bool {
    if [
        "GIT_CONFIG_COUNT",
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_SYSTEM",
    ]
    .iter()
    .any(|var| std::env::var_os(var).is_some())
    {
        return true;
    }
    let common = fs::read_to_string(repo.admin.join("commondir"))
        .ok()
        .map(|rel| repo.admin.join(rel.trim()))
        .unwrap_or_else(|| repo.admin.clone());
    let mut candidates = vec![common.join("config"), repo.admin.join("config.worktree")];
    if let Some(global) = std::env::var_os("GIT_CONFIG_GLOBAL") {
        if !global.is_empty() {
            candidates.push(PathBuf::from(global));
        }
    } else {
        if let Some(home) = std::env::var_os("HOME") {
            let home = PathBuf::from(home);
            candidates.push(home.join(".gitconfig"));
            if std::env::var_os("XDG_CONFIG_HOME").is_none() {
                candidates.push(home.join(".config/git/config"));
            }
        }
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
            if !xdg.is_empty() {
                candidates.push(PathBuf::from(xdg).join("git/config"));
            }
        }
    }
    if std::env::var_os("GIT_CONFIG_NOSYSTEM").is_none() {
        candidates.push(PathBuf::from("/etc/gitconfig"));
    }
    candidates
        .iter()
        .any(|path| config_file_may_set_show_untracked(path))
}

pub fn tracked_only_worktree(cwd: &Path) -> bool {
    if explicit_bare_checkout(cwd).is_some() {
        return true;
    }
    if let Some(repo) = answers::repository(cwd) {
        if fs::symlink_metadata(repo.directory.join(".git")).is_err() {
            return true;
        }
        if !git_config_may_set_show_untracked(&repo) {
            return false;
        }
        return answers::optional_text(
            cwd,
            &["config_value", "status.showUntrackedFiles"],
            false,
            || config_value(cwd, "status.showUntrackedFiles"),
        )
        .ok()
        .flatten()
        .is_some_and(|value| value.eq_ignore_ascii_case("no"));
    }
    if toplevel(cwd).is_ok_and(|top| fs::symlink_metadata(top.join(".git")).is_err()) {
        return true;
    }
    config_value(cwd, "status.showUntrackedFiles")
        .ok()
        .flatten()
        .is_some_and(|value| value.eq_ignore_ascii_case("no"))
}

/// The tree a checkout would have to reproduce to match this worktree:
/// tracked content with its staged and unstaged edits, plus files Git is not
/// yet tracking when untracked files are in scope. Ignored files and the
/// contents of submodules are outside it, exactly as they are outside a commit.
///
/// On a tracked-only worktree (a bare repository's external work tree or a
/// repository with `status.showUntrackedFiles = no`), the scratch index is
/// seeded from a private copy of the worktree's real index (or `HEAD` when no
/// index file exists yet) and updated with `git add -u` so untracked trees are
/// never traversed or imported into the object database while staged additions,
/// tracked edits, and the real index remain intact.
///
/// Evidence recorded against a commit describes a tree no checkout of that
/// commit reproduces whenever the worktree was dirty, which is the ordinary
/// shape of agent execution. This writes the tree into the object database and
/// the caller keeps a ref to it, so the evidence names something that stays
/// resolvable; the scratch index means the real one is untouched.
pub fn worktree_tree(cwd: &Path) -> Result<String> {
    // Inside the Git directory rather than the system temp dir: the index has
    // to be on the same filesystem as the object store it feeds, and this one
    // is already private to the repository.
    let admin = worktree_admin_dir(cwd)?;
    let index_path = admin.join(format!(
        "arc-scratch-index.{}",
        crate::ids::new_identifier()
    ));
    let index = index_path.display().to_string();
    let tracked_only = tracked_only_worktree(cwd);

    // From the top of the worktree, so `add -A` / `add -u` means the whole
    // worktree rather than the subtree a caller happened to run from.
    let top = toplevel(cwd)?;
    let run = |args: &[&str]| -> Result<String> {
        let output = git_command_for(&top)
            .args(args)
            .current_dir(&top)
            .env("GIT_INDEX_FILE", &index)
            .counted_output()
            .with_context(|| format!("cannot run git {}", args.join(" ")))?;
        if !output.status.success() {
            anyhow::bail!(
                "git {} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    };
    let result = (|| {
        if tracked_only {
            let real_index = admin.join("index");
            if real_index.is_file() {
                fs::copy(&real_index, &index_path)
                    .with_context(|| format!("cannot copy index {}", real_index.display()))?;
            } else {
                let _ = run(&["read-tree", "HEAD"]);
            }
            run(&["add", "-u"])?;
        } else {
            // An unborn HEAD has no tree to read; the add below still captures
            // everything present.
            let _ = run(&["read-tree", "HEAD"]);
            run(&["add", "-A"])?;
        }
        run(&["write-tree"])
    })();
    let _ = std::fs::remove_file(&index_path);
    result
}

pub fn is_clean(cwd: &Path) -> Result<bool> {
    preview::guard_checkout(cwd)?;
    if tracked_only_worktree(cwd) {
        return Ok(git(cwd, &["status", "--porcelain", "--untracked-files=no"])?.is_empty());
    }
    if let Some(clean) = listing::is_clean(cwd) {
        return Ok(clean);
    }
    Ok(git(cwd, &["status", "--porcelain"])?.is_empty())
}

/// Whether `cwd` is clean for verification reuse and delta-selection checks,
/// avoiding untracked traversal on tracked-only worktrees.
pub fn is_clean_for_verification(cwd: &Path) -> Result<bool> {
    preview::guard_checkout(cwd)?;
    let untracked = if tracked_only_worktree(cwd) {
        "--untracked-files=no"
    } else {
        "--untracked-files=normal"
    };
    Ok(git(cwd, &["status", "--porcelain=v1", untracked])?.is_empty())
}

/// Tracked and untracked dirt, recorded separately so a waiver reason is
/// self-evident at the moment of waiving and the frequency premise becomes
/// measurable.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Dirt {
    pub tracked: bool,
    pub untracked: bool,
}

/// What kind of dirt a worktree carries.
///
/// One bool cannot say which, so the claim that this wedges overwhelmingly on
/// untracked-only dirt could not be checked. `git status --porcelain` already
/// exempts ignored paths, so what it reports as untracked is versionable
/// content nobody added — most often the forgotten `git add` the build may
/// already be reading. On tracked-only worktrees, untracked scanning is
/// suppressed so unrelated files outside tracked paths are not traversed.
pub fn dirt(cwd: &Path) -> Result<Dirt> {
    preview::guard_checkout(cwd)?;
    let status = if tracked_only_worktree(cwd) {
        git(cwd, &["status", "--porcelain", "--untracked-files=no"])?
    } else {
        git(cwd, &["status", "--porcelain"])?
    };
    let mut dirt = Dirt::default();
    for line in status.lines().filter(|line| !line.trim().is_empty()) {
        if line.starts_with("??") {
            dirt.untracked = true;
        } else {
            dirt.tracked = true;
        }
    }
    Ok(dirt)
}

pub fn branch_exists(cwd: &Path, branch: &str) -> bool {
    let refname = format!("refs/heads/{branch}");
    if matches!(
        probe_local_branch(cwd, branch, &refname),
        LocalBranchProbe::Commit(_)
    ) {
        return true;
    }
    local_branches(cwd).is_ok_and(|branches| branches.contains_key(refname.as_bytes()))
}

pub fn create_branch(cwd: &Path, branch: &str, base: &str) -> Result<()> {
    git(cwd, &["branch", branch, base])?;
    Ok(())
}

pub fn checkout(cwd: &Path, branch: &str) -> Result<()> {
    git(cwd, &["switch", "--no-guess", "--", branch])?;
    Ok(())
}

pub fn add_worktree(cwd: &Path, path: &Path, branch: &str) -> Result<()> {
    git(
        cwd,
        &[
            "worktree",
            "add",
            "--no-checkout",
            path.to_str().context("non-UTF8 worktree path")?,
            branch,
        ],
    )?;
    Ok(())
}

/// Allocate an empty worktree and create `branch` at `start` in one Git call.
/// The `-b` must precede the path: `worktree add <path>
/// <new-branch>` treats the branch as an existing commit-ish and fails with
/// `invalid reference`, so a branch cannot be minted positionally.
pub fn add_worktree_new_branch(cwd: &Path, path: &Path, branch: &str, start: &str) -> Result<()> {
    git(
        cwd,
        &[
            "worktree",
            "add",
            "--no-checkout",
            "-b",
            branch,
            path.to_str().context("non-UTF8 worktree path")?,
            start,
        ],
    )?;
    Ok(())
}

/// Populate an allocated worktree; checkout hooks run after its files are
/// written, and preparation after the hooks.
pub fn populate_worktree(path: &Path) -> Result<()> {
    populate_checkout(path)?;
    crate::warm_worktree::prepare(path)?;
    Ok(())
}

/// Write an allocated worktree's files and run its checkout hooks.
pub fn populate_checkout(path: &Path) -> Result<()> {
    populate_checkout_timed(path).map(|_| ())
}

/// Write an allocated worktree's files and run its checkout hooks, returning
/// the monotonic `(start_ns, end_ns)` span of the `post-checkout` hook when an
/// executable hook actually ran.
#[allow(
    clippy::disallowed_methods,
    reason = "A Git hook runs with Git's authority, as it does when Git fires it."
)]
pub fn populate_checkout_timed(path: &Path) -> Result<Option<(u64, u64)>> {
    git(path, &["read-tree", "--reset", "-u", "HEAD"])?;
    let format = git(path, &["rev-parse", "--show-object-format"])?;
    let null_oid = match format.as_str() {
        "sha1" => "0".repeat(40),
        "sha256" => "0".repeat(64),
        _ => bail!("unsupported Git object format {format:?}"),
    };
    let head = git(path, &["rev-parse", "HEAD"])?;
    let hook = git_path(path, "hooks")?.join("post-checkout");
    use std::os::unix::fs::PermissionsExt;
    if fs::metadata(&hook)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
    {
        let start_ns = crate::verification_timing::monotonic_ns();
        let output = crate::child_command::command(&hook)
            .args([&null_oid, &head, "1"])
            .current_dir(path)
            .counted_output()
            .context("cannot run post-checkout hook")?;
        let end_ns = crate::verification_timing::monotonic_ns();
        if !output.status.success() {
            bail!(
                "post-checkout hook failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        return Ok(start_ns.zip(end_ns).filter(|(start, end)| end >= start));
    }
    Ok(None)
}

/// Remove a worktree. Fails loudly when Git refuses — uncommitted or
/// untracked files make it refuse — so a fork worktree holding work arc
/// cannot see is never destroyed silently. The operator's `--force` is the
/// decision that gets past this, not a flag arc reaches for itself.
pub fn remove_worktree(cwd: &Path, path: &Path, force: bool) -> Result<()> {
    let mut args = vec!["worktree".to_string(), "remove".to_string()];
    if force {
        args.push("--force".to_string());
    }
    args.push(path.to_str().context("non-UTF8 worktree path")?.to_string());
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    git(cwd, &refs)?;
    Ok(())
}

/// Modified tracked files and untracked files in a worktree, by count.
/// Uses a single `git status --porcelain=v1` invocation (`-uall`, or
/// `--untracked-files=no` for tracked-only worktrees) to count tracked changes
/// and untracked files in one pass.
pub fn worktree_dirt(cwd: &Path) -> Result<(usize, usize)> {
    let args: &[&str] = if tracked_only_worktree(cwd) {
        &["status", "--porcelain=v1", "--untracked-files=no"]
    } else {
        &["status", "--porcelain=v1", "-uall"]
    };
    let text = status_text(cwd, args)?;
    let mut dirty = 0usize;
    let mut untracked = 0usize;
    for line in text.lines() {
        if line.is_empty() {
            continue;
        }
        if line.starts_with("?? ") {
            untracked += 1;
        } else if !line.starts_with("!! ") {
            dirty += 1;
        }
    }
    Ok((dirty, untracked))
}

/// One entry from `git worktree list --porcelain`. A detached worktree has no
/// branch association; its path is still useful when another durable record
/// names that exact checkout. Git marks an entry `prunable` after its path
/// disappears, so consumers can distinguish a live checkout from stale
/// administrative state.
#[derive(Debug, Clone)]
pub struct WorktreeEntry {
    pub path: PathBuf,
    pub branch: Option<String>,
    pub prunable: bool,
    pub bare: bool,
}

pub(super) fn worktree_list_porcelain(cwd: &Path) -> Result<String> {
    answers::text(cwd, &["worktree_list_porcelain"], false, || {
        git(cwd, &["worktree", "list", "--porcelain"])
    })
}

/// Read Git's current worktree inventory, preserving the order Git reports.
pub fn worktree_inventory(cwd: &Path) -> Result<Vec<WorktreeEntry>> {
    let out = worktree_list_porcelain(cwd)?;
    let mut entries = Vec::new();
    let mut current_path: Option<PathBuf> = None;
    let mut current_branch: Option<String> = None;
    let mut current_prunable = false;
    let mut current_bare = false;
    for line in out.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            if let Some(path) = current_path.replace(PathBuf::from(path)) {
                entries.push(WorktreeEntry {
                    path,
                    branch: current_branch.take(),
                    prunable: current_prunable,
                    bare: current_bare,
                });
            }
            current_branch = None;
            current_prunable = false;
            current_bare = false;
        } else if let Some(branch) = line.strip_prefix("branch ") {
            current_branch = Some(
                branch
                    .strip_prefix("refs/heads/")
                    .unwrap_or(branch)
                    .to_string(),
            );
        } else if line == "detached" {
            current_branch = None;
        } else if line == "bare" {
            current_bare = true;
            current_branch = None;
        } else if line == "prunable" || line.starts_with("prunable ") {
            current_prunable = true;
        }
    }
    if let Some(path) = current_path {
        entries.push(WorktreeEntry {
            path,
            branch: current_branch,
            prunable: current_prunable,
            bare: current_bare,
        });
    }
    Ok(entries)
}

/// Whether the common repository backing `cwd` is bare (its primary entry in
/// `git worktree list` is marked `bare`).
pub fn is_bare_common_repo(cwd: &Path) -> bool {
    worktree_inventory(cwd).is_ok_and(|entries| entries.first().is_some_and(|entry| entry.bare))
}

/// The live worktree (if any) that has `branch` checked out.
///
/// When Git's own worktree inventory has no checkout holding `branch` (such as
/// a bare dotfiles repository whose primary entry is `bare`), an explicit bare
/// checkout bound via `GIT_DIR` + `GIT_WORK_TREE` for the same repository
/// qualifies when its `HEAD` currently points to `branch`.
pub fn worktree_for_branch(cwd: &Path, branch: &str) -> Result<Option<PathBuf>> {
    let inventory = worktree_inventory(cwd)?;
    if let Some(path) = inventory
        .iter()
        .find(|entry| {
            !entry.prunable
                && !entry.bare
                && entry.path.exists()
                && entry.branch.as_deref() == Some(branch)
        })
        .map(|entry| entry.path.clone())
    {
        return Ok(Some(path));
    }
    if let Some(binding) = registered_explicit_bare_checkout() {
        if binding.work_tree.is_dir() {
            let repo_common = common_dir(cwd)?;
            let bound_common = common_dir(&binding.git_dir)?;
            if repo_common == bound_common
                && current_branch(&binding.work_tree)?.as_deref() == Some(branch)
            {
                return Ok(Some(binding.work_tree));
            }
        }
    }
    Ok(None)
}

/// The primary worktree path (the first entry from `git worktree list`),
/// including when its HEAD is detached.
pub fn primary_worktree(cwd: &Path) -> Result<PathBuf> {
    let out = worktree_list_porcelain(cwd)?;
    out.lines()
        .find_map(|line| line.strip_prefix("worktree "))
        .map(PathBuf::from)
        .context("git worktree list did not contain a primary worktree")
}
