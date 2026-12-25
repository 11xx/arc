use super::*;

/// Whether a rebase is stopped part-way in this worktree, waiting for a person.
///
/// Git records that state as a directory beside the index, and `--git-path`
/// resolves it for the worktree rather than for the repository's common dir,
/// so a linked worktree answers about itself.
pub fn rebase_in_progress(cwd: &Path) -> Result<bool> {
    let admin = worktree_admin_dir(cwd)?;
    Ok(admin.join("rebase-merge").exists() || admin.join("rebase-apply").exists())
}

/// Paths Git could not reconcile, as the index reports them.
pub fn unmerged_paths(cwd: &Path) -> Result<Vec<String>> {
    Ok(git(cwd, &["diff", "--name-only", "--diff-filter=U"])?
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect())
}

/// How a replay ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplayOutcome {
    /// `git replay` produced `tip`, and arc moved the branch and its worktree
    /// to it in this same invocation.
    Replayed { tip: String },
    /// Git's rebase command moved the branch instead. The caller can verify
    /// equivalence of its result against the original edit.
    Rebased,
    /// Git stopped on a conflict and left the rebase in progress for a person
    /// to resolve. Nothing is aborted: the partial replay is their work.
    Stopped,
}

/// Replay the worktree's branch onto `onto`.
///
/// `git replay` is tried first, in a temporary repository without the
/// project's configuration so a merge driver or filter cannot run. It writes
/// the replayed commits, runs no hooks, leaves the worktree alone, and updates
/// a ref of its own; arc reads the tip from that ref and applies the update to
/// the branch itself. A replay is therefore mechanical only when arc produced
/// it, never because something the repository keeps afterwards says one
/// happened.
///
/// Where Git cannot replay, refuses, or conflicts, `git rebase` performs the
/// replay. This operation does not establish equivalence. A rebase that stops on a
/// conflict is an outcome, not a failure: it leaves state a person continues
/// from. Any other rebase failure — an unknown revision, a refusal — is an
/// error, and leaves no rebase in progress to distinguish it.
pub fn replay(cwd: &Path, branch: &str, onto: &str, head: &str) -> Result<ReplayOutcome> {
    if let Some(tip) = replay_with_plumbing(cwd, branch, onto, onto, head)? {
        return Ok(ReplayOutcome::Replayed { tip });
    }
    rebase_with_command(cwd, onto)
}

/// Replay only `from..head` of `branch` onto `onto`.
///
/// Uses the same isolated `git replay` path as [`replay`] with an explicit
/// upstream boundary `from`, falling back to `git rebase --onto <onto> <from>`
/// when `git replay` cannot run, refuses, or conflicts.
pub fn replay_onto(
    cwd: &Path,
    branch: &str,
    from: &str,
    onto: &str,
    head: &str,
) -> Result<ReplayOutcome> {
    if let Some(tip) = replay_with_plumbing(cwd, branch, from, onto, head)? {
        return Ok(ReplayOutcome::Replayed { tip });
    }
    rebase_onto_with_command(cwd, from, onto)
}

/// Continue an in-progress `git rebase` non-interactively.
pub fn rebase_continue(cwd: &Path) -> Result<ReplayOutcome> {
    let mut command = git_command_for(cwd);
    command
        .args(["rebase", "--continue"])
        .env("GIT_EDITOR", "true")
        .env("GIT_SEQUENCE_EDITOR", "true")
        .current_dir(cwd);
    let out = command_output(&mut command)
        .with_context(|| format!("failed to run git in {}", cwd.display()))?;
    if out.status.success() {
        return Ok(ReplayOutcome::Rebased);
    }
    if rebase_in_progress(cwd)? {
        return Ok(ReplayOutcome::Stopped);
    }
    bail!(
        "git rebase --continue failed: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    )
}

/// Abort an in-progress `git rebase` in `cwd`.
pub fn rebase_abort(cwd: &Path) -> Result<()> {
    let mut command = git_command_for(cwd);
    command.args(["rebase", "--abort"]).current_dir(cwd);
    let out = command_output(&mut command)
        .with_context(|| format!("failed to run git in {}", cwd.display()))?;
    if out.status.success() {
        return Ok(());
    }
    bail!(
        "git rebase --abort failed: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    )
}

/// Branch ref named by an in-progress Git rebase's `head-name` file, if present.
pub fn rebase_head_name(cwd: &Path) -> Result<Option<String>> {
    let admin = worktree_admin_dir(cwd)?;
    for dir in ["rebase-merge", "rebase-apply"] {
        let path = admin.join(dir).join("head-name");
        match fs::read_to_string(&path) {
            Ok(text) if !text.trim().is_empty() => return Ok(Some(text.trim().to_string())),
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("cannot read {}", path.display()))
            }
        }
    }
    Ok(None)
}

/// Old-to-new commit pairs recorded in Git's in-progress `rebase-merge/rewritten-list`.
///
/// Absent when no merge-backend rebase is active or before any commit has finished.
pub fn rebase_rewritten_list(cwd: &Path) -> Result<BTreeMap<String, String>> {
    let path = worktree_admin_dir(cwd)?
        .join("rebase-merge")
        .join("rewritten-list");
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(error) => return Err(error).with_context(|| format!("cannot read {}", path.display())),
    };
    let mut pairs = BTreeMap::new();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let (Some(old), Some(new), None) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        if crate::bundle::valid_object_id(old) && crate::bundle::valid_object_id(new) {
            pairs.insert(old.to_string(), new.to_string());
        }
    }
    Ok(pairs)
}

/// The tip `git replay` wrote to its own temporary ref, when arc could apply
/// it.
///
/// The replay runs in a bare repository with no configuration and shares only
/// the project's object database, so neither a merge driver nor a filter the
/// project configures can run. Its result is read from the ref Git updated,
/// not from command output anything in the repository can add to. The replay
/// itself runs no hook. Applying its result moves the project ref by a
/// compare-and-swap, which a reference-transaction hook can observe or move,
/// and the worktree by a two-tree merge that refuses to overwrite a local
/// change. A hook that leaves the branch anywhere but the replayed tip leaves
/// the snapshot head different from that tip, so the snapshot records ordinary
/// work.
pub(super) fn replay_with_plumbing(
    cwd: &Path,
    branch: &str,
    from: &str,
    onto: &str,
    head: &str,
) -> Result<Option<String>> {
    // The worktree update acts on whatever this checkout has; a branch checked
    // out elsewhere has no worktree this call can move.
    if current_branch(cwd)?.as_deref() != Some(branch) {
        return Ok(None);
    }
    let Ok(from) = rev_parse(cwd, from) else {
        return Ok(None);
    };
    let Ok(onto) = rev_parse(cwd, onto) else {
        return Ok(None);
    };
    let Ok(head) = rev_parse(cwd, head) else {
        return Ok(None);
    };
    let Ok(replay) = ReplayRepository::create(cwd) else {
        return Ok(None);
    };
    let replay_ref = "refs/heads/arc-replay";
    if replay.git(&["update-ref", replay_ref, &head]).is_err() {
        return Ok(None);
    }
    let mut command = replay.command();
    // The range names the temporary ref, not a project branch: the isolated
    // repository holds no project refs, and Git updates the ref it is given.
    command
        .args([
            "replay",
            "--onto",
            &onto,
            "--ref",
            replay_ref,
            "--ref-action=update",
            &format!("{from}..{replay_ref}"),
        ])
        .current_dir(&replay.dir);
    let out = command_output(&mut command)
        .with_context(|| format!("failed to run git in {}", replay.dir.display()))?;
    if !out.status.success() {
        return Ok(None);
    }
    let Ok(tip) = replay.git(&["rev-parse", "--verify", &format!("{replay_ref}^{{commit}}")])
    else {
        return Ok(None);
    };
    // A worktree that cannot follow is Git rebase's refusal to report, not a
    // branch moved onto content the worktree does not hold.
    if git(cwd, &["read-tree", "-n", "-m", "-u", &head, &tip]).is_err() {
        return Ok(None);
    }
    let refname = format!("refs/heads/{branch}");
    git(cwd, &["update-ref", &refname, &tip, &head])?;
    git(cwd, &["read-tree", "-m", "-u", &head, &tip]).with_context(|| {
        format!("{branch} is at {tip}, but its worktree could not follow; reconcile it before snapshotting")
    })?;
    Ok(Some(tip))
}

/// How replaying a range onto another commit ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RangeReplay {
    /// `git replay` wrote the range's commits onto the new parent; `tip` is
    /// the last of them.
    Replayed { tip: String },
    /// A commit in the range conflicts with the new parent.
    Conflict { detail: String },
}

/// Replay exactly the commits of `base..head` onto `onto` with `git replay`,
/// in the same isolated repository [`replay`] uses, so no merge driver,
/// filter or hook runs. Nothing in the project moves: the replayed commits
/// are new objects in its database that no project ref names. A conflict is
/// an outcome; any other failure is an error.
pub fn replay_range(cwd: &Path, base: &str, head: &str, onto: &str) -> Result<RangeReplay> {
    let base = rev_parse(cwd, base)?;
    let head = rev_parse(cwd, head)?;
    let onto = rev_parse(cwd, onto)?;
    let replay = ReplayRepository::create(cwd)?;
    let replay_ref = "refs/heads/arc-replay";
    replay.git(&["update-ref", replay_ref, &head])?;
    let mut command = replay.command();
    command
        .args([
            "replay",
            "--onto",
            &onto,
            "--ref",
            replay_ref,
            "--ref-action=update",
            &format!("{base}..{replay_ref}"),
        ])
        .current_dir(&replay.dir);
    let out = command_output(&mut command)
        .with_context(|| format!("failed to run git in {}", replay.dir.display()))?;
    if out.status.code() == Some(1) {
        return Ok(RangeReplay::Conflict {
            detail: String::from_utf8_lossy(&out.stderr).trim().to_string(),
        });
    }
    if !out.status.success() {
        bail!(
            "git replay of {base}..{head} onto {onto} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let tip = replay.git(&["rev-parse", "--verify", &format!("{replay_ref}^{{commit}}")])?;
    Ok(RangeReplay::Replayed { tip })
}

/// A temporary bare repository sharing only the project's object database.
///
/// A repository configures merge drivers and filters by name in its config,
/// and `git replay` runs them while it merges. The replay therefore reads its
/// configuration from a repository that has none: the project's attributes
/// can name a driver, but there is no definition to find, and no filter is
/// configured at all. The same isolation applies to system and user config and
/// to an attributes source, so no inherited setting names a program either.
pub(super) struct ReplayRepository {
    pub(super) dir: PathBuf,
    pub(super) objects: PathBuf,
    committer_name: String,
    committer_email: String,
}

pub(super) fn env_nonempty(var: &str) -> Option<String> {
    std::env::var(var)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// Resolve and validate the Git committer identity that commit replay will
/// stamp before moving any branch ref. Refuses missing identity or a
/// reserved-domain email (outside debug test fixtures) so replay never
/// advances a branch onto commits `arc snapshot` would immediately reject.
pub fn replay_committer_identity(cwd: &Path) -> Result<(String, String)> {
    let name = env_nonempty("GIT_COMMITTER_NAME")
        .or_else(|| git_config_value(cwd, "user.name"))
        .ok_or_else(|| {
            anyhow::anyhow!(
                "cannot replay commits without a Git committer name; set user.name (for example `git config user.name '<name>'`) or GIT_COMMITTER_NAME"
            )
        })?;
    let email = env_nonempty("GIT_COMMITTER_EMAIL")
        .or_else(|| git_config_value(cwd, "user.email"))
        .ok_or_else(|| {
            anyhow::anyhow!(
                "cannot replay commits without a Git committer email; set user.email (for example `git config user.email '<email>'`) or GIT_COMMITTER_EMAIL"
            )
        })?;
    if !crate::git_health::fixture_identity(cwd) && crate::git_health::reserved_domain(&email) {
        bail!(
            "cannot replay commits with reserved-domain committer email {email:?}; set a real user.email (for example `git config user.email '<email>'`) or GIT_COMMITTER_EMAIL"
        );
    }
    Ok((name, email))
}

impl ReplayRepository {
    fn create(cwd: &Path) -> Result<Self> {
        let parent = match preview::directory() {
            Some(dir) => dir,
            None => crate::config::temp_dir()?,
        };
        let mut repository = Self::create_in(cwd, &parent)?;
        repository.committer_name = env_nonempty("GIT_COMMITTER_NAME")
            .or_else(|| git_config_value(cwd, "user.name"))
            .unwrap_or_else(|| "arc replay".into());
        repository.committer_email = env_nonempty("GIT_COMMITTER_EMAIL")
            .or_else(|| git_config_value(cwd, "user.email"))
            .unwrap_or_else(|| "arc-replay@invalid".into());
        Ok(repository)
    }

    pub(super) fn create_in(cwd: &Path, parent: &Path) -> Result<Self> {
        let object_format = git(cwd, &["rev-parse", "--show-object-format"])?;
        let objects = PathBuf::from(git(
            cwd,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--git-path",
                "objects",
            ],
        )?);
        let dir = parent.join(format!("arc-replay-{}", crate::ids::new_identifier()));
        fs::create_dir_all(dir.join("objects"))
            .with_context(|| format!("cannot create {}", dir.join("objects").display()))?;
        fs::create_dir_all(dir.join("refs/heads"))
            .with_context(|| format!("cannot create {}", dir.join("refs/heads").display()))?;
        fs::write(dir.join("HEAD"), "ref: refs/heads/arc-replay\n")
            .with_context(|| format!("cannot write {}", dir.join("HEAD").display()))?;
        let version = if object_format == "sha1" { 0 } else { 1 };
        let mut config = format!(
            "[core]\n\trepositoryformatversion = {version}\n\tbare = true\n\tattributesFile = /dev/null\n"
        );
        if version != 0 {
            config.push_str(&format!("[extensions]\n\tobjectformat = {object_format}\n"));
        }
        fs::write(dir.join("config"), config)
            .with_context(|| format!("cannot write {}", dir.join("config").display()))?;
        Ok(Self {
            dir,
            objects,
            committer_name: String::new(),
            committer_email: String::new(),
        })
    }

    /// A Git command whose entire environment is this repository's, with no
    /// inherited configuration, attributes source or object directory.
    fn command(&self) -> Command {
        let mut command = git_command();
        command.env_clear();
        for variable in ["PATH", "HOME", "TMPDIR", "LANG", "LC_ALL", "LC_CTYPE"] {
            if let Some(value) = std::env::var_os(variable) {
                command.env(variable, value);
            }
        }
        command
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_EDITOR", "true")
            .env("GIT_SEQUENCE_EDITOR", "true")
            .env("GIT_DIR", &self.dir)
            .env("GIT_OBJECT_DIRECTORY", &self.objects)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_COMMITTER_NAME", &self.committer_name)
            .env("GIT_COMMITTER_EMAIL", &self.committer_email);
        command
    }

    fn git(&self, args: &[&str]) -> Result<String> {
        let mut command = self.command();
        command.args(args).current_dir(&self.dir);
        let out = command_output(&mut command)
            .with_context(|| format!("failed to run git in {}", self.dir.display()))?;
        if !out.status.success() {
            bail!(
                "git {} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
    }
}

impl Drop for ReplayRepository {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// Committed diff attributes at either endpoint, without host configuration.
pub(crate) fn budget_binary_paths(
    cwd: &Path,
    target: &str,
    head: &str,
    paths: &BTreeSet<String>,
) -> Result<BTreeSet<String>> {
    let cache = match crate::config::sandbox()? {
        Some(prefix) => prefix.join("cache"),
        None => std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .unwrap_or(crate::config::real_home()?.join(".cache")),
    };
    if !cache.is_absolute() {
        bail!("budget counting needs an absolute cache directory");
    }
    let parent = preview::directory().unwrap_or_else(|| cache.join("arc/budget-attributes"));
    let repository = ReplayRepository::create_in(cwd, &parent)?;
    let input = paths
        .iter()
        .flat_map(|path| path.as_bytes().iter().copied().chain([0]))
        .collect::<Vec<_>>();
    let mut binary = BTreeSet::new();
    for revision in [target, head] {
        let args = vec![
            "check-attr".into(),
            format!("--source={revision}"),
            "-z".into(),
            "--stdin".into(),
            "diff".into(),
        ];
        let mut command = repository.command();
        command.current_dir(&repository.dir);
        let output = piped_output_with(command, "git", &args, &input)?;
        if output.len() > 64 * 1024 * 1024 {
            bail!("budget attributes exceed 64 MiB");
        }
        let mut fields = output.split(|b| *b == 0).collect::<Vec<_>>();
        if fields.pop() != Some(&[][..]) || fields.len() % 3 != 0 {
            bail!("incomplete budget attributes");
        }
        let mut remaining = paths.clone();
        for row in fields.chunks_exact(3) {
            let path = std::str::from_utf8(row[0])?;
            if row[1] != b"diff" || !remaining.remove(path) {
                bail!("unexpected budget attribute response");
            }
            if row[2] != b"unspecified" && row[2] != b"set" {
                binary.insert(path.to_string());
            }
        }
        if !remaining.is_empty() {
            bail!("missing budget attributes");
        }
    }
    Ok(binary)
}

pub(super) fn git_config_value(cwd: &Path, key: &str) -> Option<String> {
    git(cwd, &["config", "--get", key])
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

pub(super) fn rebase_with_command(cwd: &Path, onto: &str) -> Result<ReplayOutcome> {
    let mut command = git_command_for(cwd);
    command.args(["rebase", onto]).current_dir(cwd);
    let out = command_output(&mut command)
        .with_context(|| format!("failed to run git in {}", cwd.display()))?;
    if out.status.success() {
        return Ok(ReplayOutcome::Rebased);
    }
    if rebase_in_progress(cwd)? {
        return Ok(ReplayOutcome::Stopped);
    }
    bail!(
        "git rebase {onto} failed: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    )
}

pub(super) fn rebase_onto_with_command(
    cwd: &Path,
    from: &str,
    onto: &str,
) -> Result<ReplayOutcome> {
    let mut command = git_command_for(cwd);
    command
        .args(["rebase", "--onto", onto, from])
        .env("GIT_EDITOR", "true")
        .env("GIT_SEQUENCE_EDITOR", "true")
        .current_dir(cwd);
    let out = command_output(&mut command)
        .with_context(|| format!("failed to run git in {}", cwd.display()))?;
    if out.status.success() {
        return Ok(ReplayOutcome::Rebased);
    }
    if rebase_in_progress(cwd)? {
        return Ok(ReplayOutcome::Stopped);
    }
    bail!(
        "git rebase --onto {onto} {from} failed: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    )
}
