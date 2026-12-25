use crate::commands::fork::is_fork_branch;
use crate::perf::Counted;
use anyhow::{bail, Context, Result};
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

pub(crate) mod answers;
pub mod listing;
pub(crate) mod preview;

thread_local! {
    static COMMAND_DEADLINE: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// Scope the child processes this thread runs to completion to one absolute
/// deadline: each one, piped or not, is killed with its process group once
/// the deadline passes. Watch uses this so its typed timeout can kill and
/// reap a probe instead of orphaning it or waiting on it.
pub fn with_deadline<T>(deadline: Option<Instant>, f: impl FnOnce() -> Result<T>) -> Result<T> {
    COMMAND_DEADLINE.with(|slot| {
        let previous = slot.replace(deadline);
        let result = f();
        slot.set(previous);
        result
    })
}

/// A Git subprocess with lazy fetching disabled and no way to reach an editor.
///
/// Git launches whatever editor the environment names as soon as it wants a
/// message it was not given: `rebase --continue`, a merge it cannot
/// fast-forward, a commit without one. arc runs Git for an agent, where there
/// is nobody to close a window, and a blocked subprocess is indistinguishable
/// from a slow one. Accepting the message that is already in the file is what
/// every one of these calls means, and `GIT_EDITOR` is what settles it for
/// good: it outranks `core.editor` as well as the environment's own.
///
/// `GIT_REFLOG_ACTION` labels the reflog entries a caller's operation writes.
/// arc's Git runs are its own operations, and the label is display text a
/// caller chose, so an inherited one is dropped rather than recorded as if it
/// described what arc did.
///
/// Every Git subprocess arc runs is built here, so there is one answer to
/// this rather than one per call site.
static PROCESSES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// An explicit bare-repository checkout bound once from the invoking
/// `GIT_DIR` + `GIT_WORK_TREE` pair when the worktree holds no `.git` entry.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ExplicitBareCheckout {
    git_dir: PathBuf,
    work_tree: PathBuf,
}

static EXPLICIT_BARE_CHECKOUT: std::sync::OnceLock<
    std::sync::RwLock<Option<ExplicitBareCheckout>>,
> = std::sync::OnceLock::new();

fn explicit_bare_slot() -> &'static std::sync::RwLock<Option<ExplicitBareCheckout>> {
    EXPLICIT_BARE_CHECKOUT.get_or_init(|| std::sync::RwLock::new(None))
}

fn set_explicit_bare_checkout(binding: Option<ExplicitBareCheckout>) {
    *explicit_bare_slot()
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = binding;
}

fn registered_explicit_bare_checkout() -> Option<ExplicitBareCheckout> {
    explicit_bare_slot()
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// If `cwd` is inside the invoking bare repository's explicit external work
/// tree (and not inside its Git directory or any nested repository or linked
/// worktree with its own `.git` entry), return `(git_dir, work_tree)`.
pub(crate) fn explicit_bare_checkout(cwd: &Path) -> Option<(PathBuf, PathBuf)> {
    let binding = registered_explicit_bare_checkout()?;
    let resolved = fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    if !resolved.starts_with(&binding.work_tree) || resolved.starts_with(&binding.git_dir) {
        return None;
    }
    for ancestor in resolved.ancestors() {
        if fs::symlink_metadata(ancestor.join(".git")).is_ok() {
            return None;
        }
        if ancestor == binding.work_tree {
            break;
        }
    }
    Some((binding.git_dir, binding.work_tree))
}

/// Build a Git command scoped to `cwd`, restoring the invoking bare checkout's
/// `GIT_DIR` and `GIT_WORK_TREE` only when `cwd` belongs to that external work
/// tree rather than a linked worktree or another repository.
pub fn git_command_for(cwd: &Path) -> Command {
    let mut command = git_command();
    if let Some((git_dir, work_tree)) = explicit_bare_checkout(cwd) {
        command
            .env("GIT_DIR", git_dir)
            .env("GIT_WORK_TREE", work_tree);
    }
    command
}

/// The settings matching `pattern` as the Git command that started this
/// process reads them, its own `-c` settings last. Every other Git child runs
/// without those, because they belong to the caller's command and not to
/// arc's.
pub(crate) fn invoking_config(cwd: &Path, pattern: &str) -> Option<String> {
    let mut command = git_command_for(cwd);
    for (name, value) in std::env::vars_os() {
        let key = name.to_string_lossy();
        if ["PARAMETERS", "COUNT", "KEY_", "VALUE_"]
            .iter()
            .any(|kind| {
                key.strip_prefix("GIT_CONFIG_")
                    .is_some_and(|rest| rest.starts_with(kind))
            })
        {
            command.env(name, value);
        }
    }
    command
        .args(["config", "--get-regexp", pattern])
        .current_dir(cwd);
    let output = command_output(&mut command).ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// How many Git commands this process has built.
pub fn processes() -> usize {
    PROCESSES.load(std::sync::atomic::Ordering::Relaxed)
}

/// The Git program, found on `PATH` once per process. Spawning a bare `git`
/// searches `PATH` again for every command, one failed exec per directory
/// before Git's. A `PATH` whose first Git is not absolute keeps the bare
/// name, which resolves as it always would.
fn git_program() -> &'static std::ffi::OsStr {
    static PROGRAM: std::sync::OnceLock<std::ffi::OsString> = std::sync::OnceLock::new();
    PROGRAM.get_or_init(|| {
        use std::os::unix::fs::PermissionsExt;
        std::env::var_os("PATH")
            .and_then(|paths| {
                std::env::split_paths(&paths)
                    .map(|directory| directory.join("git"))
                    .find(|candidate| {
                        std::fs::metadata(candidate).is_ok_and(|metadata| {
                            metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
                        })
                    })
            })
            .filter(|program| program.is_absolute())
            .map(PathBuf::into_os_string)
            .unwrap_or_else(|| "git".into())
    })
}

#[allow(
    clippy::disallowed_methods,
    reason = "Git runs with arc's authority; what Git starts from configuration is the operator's Git configuration."
)]
pub fn git_command() -> Command {
    PROCESSES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut command = crate::child_command::command(git_program());
    command.env("GIT_NO_LAZY_FETCH", "1");
    command.env("GIT_EDITOR", "true");
    command.env("GIT_SEQUENCE_EDITOR", "true");
    command.env_remove("GIT_REFLOG_ACTION");
    preview::configure(&mut command);
    command
}

/// Resolve a hook parent's repository once, before commands discard its Git
/// environment. The selected administrative directory must belong to the
/// checkout used for subsequent Git operations.
pub fn invocation_directory(cwd: &Path) -> Result<PathBuf> {
    let git_dir = std::env::var_os("GIT_DIR");
    let work_tree = std::env::var_os("GIT_WORK_TREE");
    if git_dir.is_none() && work_tree.is_none() {
        return Ok(cwd.to_path_buf());
    }
    let mut discovery = git_command();
    if let Some(dir) = &git_dir {
        discovery.arg("--git-dir").arg(dir);
    }
    if let Some(tree) = &work_tree {
        discovery.arg("--work-tree").arg(tree);
    }
    let output = discovery
        .current_dir(cwd)
        .args(["rev-parse", "--absolute-git-dir"])
        .counted_output()?;
    if !output.status.success() {
        bail!(
            "cannot resolve the invoking Git repository: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let admin = fs::canonicalize(String::from_utf8(output.stdout)?.trim_end())?;
    let explicit = work_tree.map(PathBuf::from).map(|path| {
        if path.is_absolute() {
            path
        } else {
            cwd.join(path)
        }
    });
    let linked = fs::read_to_string(admin.join("gitdir"))
        .ok()
        .and_then(|path| {
            PathBuf::from(path.trim_end())
                .parent()
                .map(Path::to_path_buf)
        });
    let conventional = (admin.file_name() == Some(std::ffi::OsStr::new(".git")))
        .then(|| admin.parent().map(Path::to_path_buf))
        .flatten();
    for candidate in explicit
        .iter()
        .cloned()
        .chain(std::iter::once(cwd.to_path_buf()))
        .chain(linked)
        .chain(conventional)
    {
        if worktree_admin_dir(&candidate).is_ok_and(|actual| actual == admin) {
            return Ok(candidate);
        }
    }
    if let Some(work_tree_path) = explicit.filter(|path| path.is_dir()) {
        if worktree_admin_dir(&admin).is_ok_and(|actual| actual == admin) {
            let canonical_work_tree = fs::canonicalize(&work_tree_path)?;
            if canonical_work_tree != admin && !canonical_work_tree.starts_with(&admin) {
                let top_out = git_command()
                    .arg("--git-dir")
                    .arg(&admin)
                    .arg("--work-tree")
                    .arg(&canonical_work_tree)
                    .current_dir(&canonical_work_tree)
                    .args(["rev-parse", "--show-toplevel"])
                    .counted_output()?;
                if top_out.status.success() {
                    let top = fs::canonicalize(String::from_utf8(top_out.stdout)?.trim_end())?;
                    if top == canonical_work_tree {
                        set_explicit_bare_checkout(Some(ExplicitBareCheckout {
                            git_dir: admin.clone(),
                            work_tree: canonical_work_tree.clone(),
                        }));
                        if let Ok(canonical_cwd) = fs::canonicalize(cwd) {
                            if explicit_bare_checkout(&canonical_cwd).is_some() {
                                return Ok(canonical_cwd);
                            }
                        }
                        return Ok(canonical_work_tree);
                    }
                }
            }
        }
    }
    if worktree_admin_dir(&admin).is_ok_and(|actual| actual == admin) {
        return Ok(admin);
    }
    bail!(
        "the invoking Git directory {} has no discoverable checkout; run arc from its work tree",
        admin.display()
    )
}

#[track_caller]
pub fn git(cwd: &Path, args: &[&str]) -> Result<String> {
    let mut command = git_command_for(cwd);
    command.args(args).current_dir(cwd);
    let out = command_output(&mut command)
        .with_context(|| format!("failed to run git in {}", cwd.display()))?;
    if !out.status.success() {
        bail!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

/// Run Git and forward its raw output through this process's standard streams.
///
/// Forwarding preserves Git's diff rendering while keeping command output
/// visible to callers that capture Arc itself, including the CLI test harness.
pub fn git_inherit(cwd: &Path, args: &[String]) -> Result<()> {
    let output = git_command_for(cwd)
        .args(args)
        .current_dir(cwd)
        .counted_output()
        .with_context(|| format!("failed to run git in {}", cwd.display()))?;
    std::io::stdout().write_all(&output.stdout)?;
    std::io::stderr().write_all(&output.stderr)?;
    if !output.status.success() {
        bail!("git {} failed with {}", args.join(" "), output.status);
    }
    Ok(())
}

#[track_caller]
fn command_output(command: &mut Command) -> Result<Output> {
    Ok(command.counted_output()?)
}

/// `command`'s output, as `Command::output` gives it, bounded by the
/// thread's [`with_deadline`] scope when it has one. A bounded child leads its
/// own process group, with a null stdin, and the group is killed when the
/// deadline passes.
pub(crate) fn bounded_output(command: &mut Command) -> std::io::Result<Output> {
    let Some(deadline) = COMMAND_DEADLINE.get() else {
        return command.output();
    };
    let _answers = answers::command_scope(command);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let group = crate::process_group::OwnedGroup::adopt_readonly(command.spawn()?);
    wait_for_output(group, deadline, None)
        .map(|(output, _)| output)
        .map_err(|error| std::io::Error::other(format!("{error:#}")))
}

fn drain_output(
    mut pipe: impl Read + Send + 'static,
) -> thread::JoinHandle<std::io::Result<Vec<u8>>> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        pipe.read_to_end(&mut bytes)?;
        Ok(bytes)
    })
}

/// What a piped child's input writer reports.
type Written = std::io::Result<()>;

/// Drain both pipes while waiting, so a full output buffer cannot hide exit
/// or keep a deadline-bound Git process alive. The leader stays unreaped
/// until its group has been killed, so no kill sent for the probe can reach
/// a process group that took its number after it.
fn wait_for_output(
    mut group: crate::process_group::OwnedGroup,
    deadline: Instant,
    writer: Option<thread::JoinHandle<Written>>,
) -> Result<(Output, Written)> {
    let child = group.child();
    let stdout = drain_output(child.stdout.take().context("child has no stdout")?);
    let stderr = drain_output(child.stderr.take().context("child has no stderr")?);
    let mut pause = Duration::from_millis(1);
    while !group.leader_exited()? {
        if Instant::now() >= deadline {
            bail!("git probe timed out");
        }
        thread::sleep(pause.min(deadline.saturating_duration_since(Instant::now())));
        pause = (pause * 2).min(Duration::from_millis(10));
    }
    let stdout = join_before_deadline(stdout, Some(deadline), "stdout reader")??;
    let stderr = join_before_deadline(stderr, Some(deadline), "stderr reader")??;
    let written = match writer {
        Some(writer) => join_before_deadline(writer, Some(deadline), "input writer")?,
        None => Ok(()),
    };
    let status = group.stop()?;
    Ok((
        Output {
            status,
            stdout,
            stderr,
        },
        written,
    ))
}

fn join_before_deadline<T>(
    worker: thread::JoinHandle<T>,
    deadline: Option<Instant>,
    name: &str,
) -> Result<T> {
    crate::process_group::join_before_deadline(worker, deadline, name)?
        .with_context(|| format!("git probe timed out waiting for {name}"))
}

/// Absolute paths reported together by Git for one checkout. Bare repositories,
/// unusual path framing and older Git versions use individual queries instead.
struct CheckoutPaths {
    common: PathBuf,
    admin: PathBuf,
    top: PathBuf,
    hooks: PathBuf,
}

fn checkout_paths(cwd: &Path) -> Option<CheckoutPaths> {
    let paths = answers::text(cwd, &["checkout_paths"], true, || {
        // Administrative directories and bare repositories need no worktree.
        if answers::repository(cwd).is_some_and(|repo| repo.directory == repo.admin) {
            bail!("administrative directory");
        }
        let bytes = git_bytes(
            cwd,
            &[
                "rev-parse",
                "--git-common-dir",
                "--absolute-git-dir",
                "--show-toplevel",
                "--path-format=absolute",
                "--git-path",
                "hooks",
            ],
        )?;
        let output = std::str::from_utf8(&bytes)?;
        let mut fields = output.split_terminator('\n');
        let common = fields.next().context("missing common directory")?;
        let admin = fields.next().context("missing administrative directory")?;
        let top = fields.next().context("missing checkout")?;
        let hooks = fields.next().context("missing hooks directory")?;
        if fields.next().is_some()
            || !output.ends_with('\n')
            || output.contains('\0')
            || common.is_empty()
            || [admin, top, hooks]
                .iter()
                .any(|path| !Path::new(path).is_absolute())
            || [common, admin, top, hooks]
                .iter()
                .any(|path| path.trim_end() != *path)
        {
            bail!("ambiguous checkout paths");
        }
        // Git can spell the common directory relative to the query directory.
        // Resolve it before sharing the answer with a sibling subdirectory.
        let common = cwd.join(common).canonicalize()?;
        Ok(format!(
            "{}\0{admin}\0{top}\0{hooks}",
            common.to_str().context("non-UTF8 common directory")?
        ))
    })
    .ok()?;
    let mut fields = paths.split('\0');
    Some(CheckoutPaths {
        common: fields.next()?.into(),
        admin: fields.next()?.into(),
        top: fields.next()?.into(),
        hooks: fields.next()?.into(),
    })
}

/// The common Git directory, retained through Git writes and refreshed after
/// project commands. Canonical checkout and administrative paths scope the answer.
pub fn common_dir(cwd: &Path) -> Result<PathBuf> {
    if let Some(paths) = checkout_paths(cwd) {
        return Ok(paths.common);
    }
    let absolute = answers::text(cwd, &["common_dir"], true, || {
        let output = command_output(
            git_command_for(cwd)
                .args(["rev-parse", "--git-common-dir"])
                .env("LC_ALL", "C")
                .current_dir(cwd),
        )
        .with_context(|| format!("failed to run git in {}", cwd.display()))?;
        if !output.status.success() {
            let message = format!(
                "git rev-parse --git-common-dir failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
            if reports_no_repository(&output) {
                return Err(anyhow::Error::msg(OutsideRepository(message)));
            }
            bail!(message);
        }
        let raw = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim_end());
        let path = if raw.is_absolute() {
            raw
        } else {
            cwd.join(raw)
        };
        Ok(path
            .canonicalize()
            .unwrap_or(path)
            .to_string_lossy()
            .into_owned())
    })?;
    Ok(PathBuf::from(absolute))
}

/// Only Git's explicit discovery miss in the C locale establishes absence.
/// A broken gitfile can also produce "not a git repository: <path>".
pub(crate) fn reports_no_repository(output: &Output) -> bool {
    output.status.code() == Some(128)
        && output
            .stderr
            .starts_with(b"fatal: not a git repository (or any")
}

#[derive(Debug)]
pub(crate) struct OutsideRepository(String);

impl std::fmt::Display for OutsideRepository {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct WorktreeOwner {
    change_id: String,
    token: String,
}

pub fn worktree_admin_dir(checkout: &Path) -> Result<PathBuf> {
    if let Some(paths) = checkout_paths(checkout) {
        return fs::canonicalize(paths.admin)
            .context("cannot resolve worktree administrative directory");
    }
    std::fs::canonicalize(answers::text(
        checkout,
        &["worktree_admin_dir"],
        true,
        || git(checkout, &["rev-parse", "--absolute-git-dir"]),
    )?)
    .context("cannot resolve worktree administrative directory")
}

/// The registered checkout must resolve to the directory allocated at creation.
pub fn worktree_admin_matches(cwd: &Path, checkout: &Path, admin: &Path) -> bool {
    let Ok(checkout) = std::fs::canonicalize(checkout) else {
        return false;
    };
    worktree_inventory(cwd).is_ok_and(|entries| {
        entries
            .iter()
            .any(|entry| !entry.prunable && entry.path == checkout)
    }) && worktree_admin_dir(&checkout).is_ok_and(|actual| actual == admin)
}

fn worktree_owner_path(checkout: &Path) -> Result<PathBuf> {
    Ok(worktree_admin_dir(checkout)?.join("arc-owner"))
}

/// Bind an arc-created checkout's administrative directory to its change.
pub fn write_worktree_owner(admin: &Path, change_id: &str) -> Result<String> {
    let token = ulid::Ulid::new().to_string();
    write_worktree_owner_with_token(admin, change_id, &token)?;
    Ok(token)
}

/// Publish a reserved local owner token without replacing an existing record.
pub fn write_worktree_owner_with_token(admin: &Path, change_id: &str, token: &str) -> Result<()> {
    let owner = WorktreeOwner {
        change_id: change_id.into(),
        token: token.into(),
    };
    crate::replica::write_exclusive(&admin.join("arc-owner"), &serde_json::to_vec(&owner)?)
}

/// Remove only the owner record belonging to an unrecorded allocation.
pub fn remove_worktree_owner(admin: &Path, change_id: &str, token: &str) -> Result<()> {
    let path = admin.join("arc-owner");
    let owner: WorktreeOwner = serde_json::from_slice(&std::fs::read(&path)?)?;
    if owner.change_id != change_id || owner.token != token {
        bail!(
            "owner record {} changed identity; keeping it",
            path.display()
        );
    }
    std::fs::remove_file(&path).with_context(|| format!("cannot remove {}", path.display()))
}

/// Population errors preserve the allocation and offer shell-safe recovery commands.
pub fn worktree_population_error(branch: &str, path: &Path, adopt: &str) -> String {
    let branch_arg = crate::context::shell_quote(branch);
    let path_arg = crate::context::shell_quote(&path.display().to_string());
    format!(
        "worktree population failed; retained branch {branch} and worktree {}\nadopt: {adopt}\ndiscard: git worktree remove -- {path_arg} && git branch -D -- {branch_arg}\n",
        path.display()
    )
}

/// Ownership requires the change and token in this checkout's own Git directory.
pub fn worktree_owner_matches(checkout: &Path, change_id: &str, token: Option<&str>) -> bool {
    let Some(token) = token else {
        return false;
    };
    let owner = worktree_owner_path(checkout)
        .ok()
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice::<WorktreeOwner>(&bytes).ok());
    owner.is_some_and(|owner| owner.change_id == change_id && owner.token == token)
}

pub fn toplevel(cwd: &Path) -> Result<PathBuf> {
    if let Some(paths) = checkout_paths(cwd) {
        return Ok(paths.top);
    }
    Ok(PathBuf::from(answers::text(
        cwd,
        &["toplevel"],
        true,
        || git(cwd, &["rev-parse", "--show-toplevel"]),
    )?))
}

/// Resolve a path under the Git directory, honoring `core.hooksPath` and
/// worktree layout the way Git itself does (e.g. `git_path("hooks")`).
pub fn git_path(cwd: &Path, name: &str) -> Result<PathBuf> {
    let raw = git(cwd, &["rev-parse", "--git-path", name])?;
    let path = PathBuf::from(raw);
    Ok(if path.is_absolute() {
        path
    } else {
        cwd.join(path)
    })
}

pub fn rev_parse(cwd: &Path, rev: &str) -> Result<String> {
    let spec = format!("{rev}^{{commit}}");
    if is_cwd_sensitive_spec(rev.as_bytes()) {
        return git(cwd, &["rev-parse", "--verify", &spec]);
    }
    answers::text(cwd, &["rev_parse", rev], is_object_id(rev), || {
        if let Some(info) = batch_info(cwd, spec.as_bytes()) {
            match info {
                ObjectInfo::Found { id, kind } if kind == "commit" => return Ok(id),
                ObjectInfo::Missing => {
                    bail!("git rev-parse --verify {spec} failed: fatal: Needed a single revision")
                }
                ObjectInfo::Found { .. } | ObjectInfo::Ambiguous => {}
            }
        }
        git(cwd, &["rev-parse", "--verify", &spec])
    })
}

pub fn head(cwd: &Path) -> Result<String> {
    rev_parse(cwd, "HEAD")
}

pub fn latest_tag(cwd: &Path) -> Result<Option<String>> {
    let output = git_command_for(cwd)
        .args(["describe", "--tags", "--abbrev=0"])
        .current_dir(cwd)
        .counted_output()
        .with_context(|| format!("failed to run git in {}", cwd.display()))?;
    if output.status.success() {
        Ok(Some(
            String::from_utf8_lossy(&output.stdout).trim().to_string(),
        ))
    } else {
        Ok(None)
    }
}

/// Resolve HEAD when the repository has one. An unborn repository is a
/// normal probe condition, while other Git failures remain errors.
pub fn head_if_present(cwd: &Path) -> Result<Option<String>> {
    answers::optional_text(cwd, &["head_if_present"], false, || {
        if let Some(ObjectInfo::Found { id, .. }) = batch_info(cwd, b"HEAD") {
            return Ok(Some(id));
        }
        // Unborn and dangling HEAD both report `missing` from `cat-file`, so
        // fall back to `rev-parse --verify -q HEAD` to preserve dangling OIDs.
        let out = git_command_for(cwd)
            .args(["rev-parse", "--verify", "-q", "HEAD"])
            .current_dir(cwd)
            .counted_output()
            .with_context(|| format!("failed to run git in {}", cwd.display()))?;
        if out.status.success() {
            return Ok(Some(
                String::from_utf8_lossy(&out.stdout).trim().to_string(),
            ));
        }
        if out.status.code() == Some(1) {
            return Ok(None);
        }
        bail!(
            "git rev-parse --verify -q HEAD failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )
    })
}

/// Exact local branches under `refs/heads/` keyed by raw refname bytes and
/// their target OIDs, read once per mutable observation span via `for-each-ref`.
///
/// Storing raw refname bytes avoids lossy UTF-8 decoding (so a non-UTF-8 branch
/// cannot collide with a `U+FFFD` lookup), and strictly listing `refs/heads/`
/// prevents DWIM ref lookup from resolving tags or remotes as local branches.
fn local_branches(cwd: &Path) -> Result<BTreeMap<Vec<u8>, String>> {
    let admin = answers::repository(cwd).map(|repo| repo.admin);
    let scope = admin.as_deref().unwrap_or(cwd);
    let out = answers::optional_bytes(scope, &["local_branches"], false, || {
        git_bytes(
            cwd,
            &[
                "for-each-ref",
                "--format=%(refname)%00%(objectname)",
                "refs/heads/",
            ],
        )
        .map(Some)
    })?
    .expect("local_branches returns bytes");
    let mut branches = BTreeMap::new();
    for line in out.split(|b| *b == b'\n') {
        let Some(nul) = line.iter().position(|b| *b == 0) else {
            continue;
        };
        let name = &line[..nul];
        let Ok(oid) = std::str::from_utf8(&line[nul + 1..]) else {
            continue;
        };
        if !name.is_empty() && !oid.is_empty() {
            branches.insert(name.to_vec(), oid.to_string());
        }
    }
    Ok(branches)
}

/// Whether `branch` is a plain branch name that cannot trigger Git revision
/// operators or `<describeOutput>` parsing when queried as `refs/heads/<branch>`.
fn is_plain_branch_name(branch: &str) -> bool {
    if branch.is_empty()
        || branch.starts_with('/')
        || branch.ends_with('/')
        || branch.contains("//")
        || branch.contains("..")
        || branch.contains("@{")
        || branch.bytes().any(|b| {
            b <= 0x20
                || b == 0x7f
                || matches!(b, b'~' | b'^' | b':' | b'?' | b'*' | b'[' | b'\\' | b'@')
        })
    {
        return false;
    }
    if branch
        .split('/')
        .any(|part| part.is_empty() || part.starts_with('.') || part.ends_with(".lock"))
    {
        return false;
    }
    if let Some((_, tail)) = branch.rsplit_once("-g") {
        if tail.len() >= 4 && tail.bytes().all(|b| b.is_ascii_hexdigit()) {
            return false;
        }
    }
    true
}

/// Result of probing exact `refs/heads/<branch>` through the open `cat-file`
/// reader while ruling out `gitrevisions(7)` DWIM shadows outside `refs/heads/`.
enum LocalBranchProbe {
    Commit(String),
    MissingObject,
    NeedsListing,
}

fn probe_local_branch(cwd: &Path, branch: &str, refname: &str) -> LocalBranchProbe {
    if !is_plain_branch_name(branch) {
        return LocalBranchProbe::NeedsListing;
    }
    let probed = with_object_reader(cwd, |reader| match reader.info(refname.as_bytes())? {
        ObjectInfo::Found { id, kind } if kind == "commit" => {
            // Confirm none of gitrevisions(7)'s DWIM ref search rules
            // could have resolved a ref outside `refs/heads/`.
            let shadows = [
                format!("refs/{refname}"),
                format!("refs/tags/{refname}"),
                format!("refs/heads/{refname}"),
                format!("refs/remotes/{refname}"),
                format!("refs/remotes/{refname}/HEAD"),
            ];
            for shadow in &shadows {
                match reader.info(shadow.as_bytes())? {
                    ObjectInfo::Missing => {}
                    ObjectInfo::Found { .. } | ObjectInfo::Ambiguous => {
                        return Some(LocalBranchProbe::NeedsListing);
                    }
                }
            }
            Some(LocalBranchProbe::Commit(id))
        }
        ObjectInfo::Missing => Some(LocalBranchProbe::MissingObject),
        ObjectInfo::Found { .. } | ObjectInfo::Ambiguous => Some(LocalBranchProbe::NeedsListing),
    });
    probed.unwrap_or(LocalBranchProbe::NeedsListing)
}

pub fn branch_head(cwd: &Path, branch: &str) -> Result<String> {
    answers::text(cwd, &["branch_head", branch], false, || {
        let refname = format!("refs/heads/{branch}");
        match probe_local_branch(cwd, branch, &refname) {
            LocalBranchProbe::Commit(id) => return Ok(id),
            LocalBranchProbe::MissingObject => {
                bail!(
                    "git rev-parse --verify {refname}^{{commit}} failed: local branch {branch:?} does not exist"
                );
            }
            LocalBranchProbe::NeedsListing => {}
        }
        let branches = local_branches(cwd)?;
        let Some(oid) = branches.get(refname.as_bytes()) else {
            bail!(
                "git rev-parse --verify {refname}^{{commit}} failed: local branch {branch:?} does not exist"
            );
        };
        rev_parse(cwd, oid)
    })
}

/// Read an independent observation of mutable Git state. Deliberate movement
/// checks use this boundary, including when no Arc write occurred between reads.
/// Immutable object answers retain their write freshness rules.
pub fn fresh_read<T>(read: impl FnOnce() -> T) -> T {
    forget_mutable_answers();
    read()
}

/// Start an authorization observation after prior work or another decision.
pub(crate) fn forget_mutable_answers() {
    answers::forget_mutable();
    forget_shared_answers();
    close_object_readers();
}

/// The destination ref at an authorization boundary.
pub fn fresh_branch_head(cwd: &Path, branch: &str) -> Result<String> {
    fresh_read(|| branch_head(cwd, branch))
}

pub fn current_branch(cwd: &Path) -> Result<Option<String>> {
    answers::optional_text(cwd, &["current_branch"], false, || {
        let out = git_command_for(cwd)
            .args(["symbolic-ref", "-q", "HEAD"])
            .current_dir(cwd)
            .counted_output()?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout)
                .trim()
                .strip_prefix("refs/heads/")
                .map(str::to_string))
        } else {
            Ok(None)
        }
    })
}

/// Repository-relative paths differing between two commits or trees via
/// two-dot `git diff-tree --no-commit-id --no-renames --name-only -r -z`.
pub fn changed_paths_between(cwd: &Path, left: &str, right: &str) -> Result<Vec<Vec<u8>>> {
    let raw = git_bytes(
        cwd,
        &[
            "diff-tree",
            "--no-commit-id",
            "--no-renames",
            "--name-only",
            "-r",
            "-z",
            left,
            right,
        ],
    )?;
    Ok(raw
        .split(|&b| b == 0)
        .filter(|path| !path.is_empty())
        .map(|path| path.to_vec())
        .collect())
}

/// Repository-relative paths a change touched between two revisions.
pub fn changed_paths(cwd: &Path, base: &str, head: &str) -> Result<Vec<String>> {
    if let Some(paths) = listing::changed_paths(cwd, base, head) {
        return Ok(paths);
    }
    let out = git(cwd, &["diff", "--name-only", &format!("{base}...{head}")])?;
    Ok(out
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect())
}

fn concrete_pair(a: &str, b: &str) -> bool {
    a.len() == b.len() && is_full_object_id(a) && is_full_object_id(b)
}

/// Git must resolve the effective parent (including shallow boundaries),
/// and the replacement-aware commit must name only that parent. A merge
/// with an unreadable side parent can still resolve `^1`. Grafts can supply
/// parents absent from the object, so leave those histories to Git's walk.
fn sole_parent_is(cwd: &Path, base: &str, head: &str) -> bool {
    if !concrete_pair(base, head) || std::env::var_os("GIT_GRAFT_FILE").is_some() {
        return false;
    }
    let single = query_object_reader(cwd, false, |reader| {
        let parent = reader.info(format!("{head}^1^0").as_bytes())?;
        if !matches!(parent, ObjectInfo::Found { id, kind } if kind == "commit" && id == base) {
            return Some(false);
        }
        let Object::Found { kind, bytes } = reader.contents(head.as_bytes())? else {
            return Some(false);
        };
        Some(
            kind == "commit"
                && parse_commit_object(&bytes).is_ok_and(|commit| commit.parents == [base]),
        )
    });
    single == Some(true)
        && common_dir(cwd)
            .is_ok_and(|dir| matches!(dir.join("info/grafts").try_exists(), Ok(false)))
}

pub fn merge_base(cwd: &Path, a: &str, b: &str) -> Result<String> {
    if let Some(base) = listing::merge_base(cwd, a, b) {
        return Ok(base);
    }
    let direct = || git(cwd, &["merge-base", a, b]);
    if !concrete_pair(a, b) {
        return direct();
    }
    answers::maybe_cached_text(cwd, &["merge_base", a, b], false, || {
        let base = if sole_parent_is(cwd, a, b) {
            a.to_owned()
        } else {
            direct()?
        };
        if !is_full_object_id(&base) {
            bail!("invalid git merge-base response");
        }
        // Forty hex digits can be an abbreviation in a SHA-256 repository.
        let concrete = base.len() == a.len();
        Ok((Some(base), concrete))
    })?
    .context("git omitted merge base")
}

/// All merge bases of `a` and `b` via `git merge-base --all`.
pub fn merge_bases(cwd: &Path, a: &str, b: &str) -> Result<Vec<String>> {
    let direct = || -> Result<Vec<String>> {
        let out = git(cwd, &["merge-base", "--all", a, b])?;
        let mut bases = Vec::new();
        for line in out.lines().map(str::trim).filter(|l| !l.is_empty()) {
            if !is_full_object_id(line) {
                bail!("invalid git merge-base --all response");
            }
            bases.push(line.to_string());
        }
        Ok(bases)
    };
    if !concrete_pair(a, b) {
        return direct();
    }
    let joined = answers::maybe_cached_text(cwd, &["merge_bases", a, b], false, || {
        let bases = if sole_parent_is(cwd, a, b) {
            vec![a.to_owned()]
        } else {
            direct()?
        };
        let concrete = !bases.is_empty() && bases.iter().all(|id| id.len() == a.len());
        Ok((Some(bases.join("\n")), concrete))
    })?
    .context("git omitted merge bases")?;
    Ok(joined
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect())
}

/// What merging one revision into another would produce, computed without a
/// worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeOutcome {
    /// Git could not reconcile the text and a person has to.
    pub conflicts: bool,
    /// The tree a clean merge writes. `None` on a conflict, where there is no
    /// single result to name.
    ///
    /// This is the content the merge would ship, and it belongs to neither
    /// side: a change that is behind its target carries a tree no commit on
    /// either branch holds, and so one nothing has been run against.
    pub tree: Option<String>,
}

pub fn merge_outcome(cwd: &Path, target_rev: &str, head_rev: &str) -> Result<MergeOutcome> {
    if let Some(outcome) = listing::merge_outcome(cwd, target_rev, head_rev) {
        return Ok(outcome);
    }
    let scratch = preview::directory();
    let cwd = scratch.as_deref().unwrap_or(cwd);
    let out = git_command_for(cwd)
        .args([
            "merge-tree",
            "--write-tree",
            "--no-messages",
            target_rev,
            head_rev,
        ])
        .current_dir(cwd)
        .counted_output()
        .context("failed to spawn git merge-tree")?;
    match out.status.code() {
        // The tree id is the first line of stdout; anything after it describes
        // conflicts, and a clean merge has none to describe.
        Some(0) => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            let tree = stdout
                .lines()
                .next()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .context("git merge-tree reported a clean merge without naming a tree")?
                .to_string();
            Ok(MergeOutcome {
                conflicts: false,
                tree: Some(tree),
            })
        }
        Some(1) => Ok(MergeOutcome {
            conflicts: true,
            tree: None,
        }),
        code => bail!(
            "git merge-tree failed with exit code {}: {}",
            code.map_or_else(|| "signal".to_string(), |code| code.to_string()),
            String::from_utf8_lossy(&out.stderr).trim()
        ),
    }
}

/// The paths an operation writes between two trees: every file it adds or
/// changes, and every parent directory those files need.
///
/// A deletion is not a write. Without rename detection a rename reads as an
/// add beside a delete, and the add is the half that lands on disk.
pub struct WriteSet {
    pub files: Vec<String>,
    pub parents: Vec<String>,
}

pub fn write_set(cwd: &Path, from_rev: &str, to_rev: &str) -> Result<WriteSet> {
    let out = git(
        cwd,
        &[
            "diff",
            "--no-renames",
            "--name-only",
            "--diff-filter=d",
            "-z",
            from_rev,
            to_rev,
        ],
    )?;
    let mut files = Vec::new();
    let mut parents = BTreeSet::new();
    for path in out.split('\0').filter(|path| !path.is_empty()) {
        files.push(path.to_string());
        let mut parent = Path::new(path).parent();
        while let Some(dir) = parent.filter(|dir| !dir.as_os_str().is_empty()) {
            parents.insert(dir.to_string_lossy().into_owned());
            parent = dir.parent();
        }
    }
    for file in &files {
        parents.remove(file);
    }
    Ok(WriteSet {
        files,
        parents: parents.into_iter().collect(),
    })
}

/// Untracked and ignored paths in a checkout that an operation would write.
///
/// A path Git has in its index is the checkout's own content: rewriting it is
/// what the operation is for. A path it does not is bytes Git does not carry,
/// and writing there either fails the operation or, when the path is ignored,
/// destroys it silently. That silent case is why this exists.
pub fn write_overlap(checkout: &Path, writes: &WriteSet) -> Result<Vec<String>> {
    let candidates = writes
        .files
        .iter()
        .chain(writes.parents.iter())
        .cloned()
        .collect::<Vec<_>>();
    let tracked = tracked_paths(checkout, &candidates)?;
    let mut collisions = Vec::new();
    for path in &writes.files {
        let full = checkout.join(path);
        let Ok(metadata) = std::fs::symlink_metadata(&full) else {
            continue;
        };
        if !metadata.is_dir() {
            if !tracked.contains(path) {
                collisions.push(path.clone());
            }
            continue;
        }
        // A file where the checkout holds a directory replaces it. That is an
        // ordinary merge when everything beneath is tracked, and a silent
        // loss of ignored bytes otherwise.
        if !git(
            checkout,
            &[
                "status",
                "--porcelain",
                "-z",
                "--untracked-files=normal",
                "--ignored",
                "--",
                path,
            ],
        )?
        .is_empty()
        {
            collisions.push(path.clone());
        }
    }
    for path in &writes.parents {
        let full = checkout.join(path);
        let Ok(metadata) = std::fs::symlink_metadata(&full) else {
            continue;
        };
        if !metadata.is_dir() && !tracked.contains(path) {
            collisions.push(path.clone());
        }
    }
    collisions.sort();
    collisions.dedup();
    Ok(collisions)
}

/// Untracked and ignored paths a checkout holds, as Git reports them. Ignored
/// directories are collapsed to their top entry, which is what a report can
/// name without walking a tree Git already walked. Tracked-only worktrees
/// (such as bare dotfiles checkouts or repositories configuring
/// `status.showUntrackedFiles=no`) skip enumerating unrelated untracked trees.
pub fn untracked_and_ignored(checkout: &Path) -> Result<Vec<String>> {
    if tracked_only_worktree(checkout) {
        return Ok(Vec::new());
    }
    let out = git(checkout, &["status", "--porcelain", "-z", "--ignored"])?;
    let mut paths = Vec::new();
    for entry in out.split('\0') {
        let (tag, path) = entry.split_at_checked(2).unwrap_or((entry, ""));
        if tag == "??" || tag == "!!" {
            paths.push(path.trim_start().to_string());
        }
    }
    paths.sort();
    paths.dedup();
    Ok(paths)
}

/// The subset of `paths` Git has in the index of `checkout`.
fn tracked_paths(checkout: &Path, paths: &[String]) -> Result<BTreeSet<String>> {
    let mut tracked = BTreeSet::new();
    // Batched so a large change cannot overrun a command line.
    for chunk in paths.chunks(512) {
        let mut args = vec!["ls-files", "-z", "--"];
        args.extend(chunk.iter().map(String::as_str));
        let out = git(checkout, &args)?;
        tracked.extend(
            out.split('\0')
                .filter(|path| !path.is_empty())
                .map(str::to_string),
        );
    }
    Ok(tracked)
}

/// Write a commit holding `tree` under the given parents, touching no ref.
///
/// It exists so a tree belonging to no branch can be checked out, named by
/// evidence, and pinned. The parents record which two sides produced it, so a
/// reader can see what it is a merge of.
pub fn commit_tree_with_parents(
    cwd: &Path,
    tree: &str,
    parents: &[&str],
    message: &str,
) -> Result<String> {
    let mut args = vec!["commit-tree", tree];
    for parent in parents {
        args.push("-p");
        args.push(parent);
    }
    args.push("-m");
    args.push(message);
    git(cwd, &args)
}

/// Write a commit holding `tree` onto `parent`, naming `committer` as its
/// committer, touching no ref. The committer's email, and the author, are
/// Git's configured identity.
pub fn commit_tree_committed_by(
    cwd: &Path,
    tree: &str,
    parent: &str,
    message: &str,
    committer: &str,
) -> Result<String> {
    let mut command = git_command_for(cwd);
    command
        .args(["commit-tree", tree, "-p", parent, "-m", message])
        .current_dir(cwd)
        .env("GIT_COMMITTER_NAME", committer);
    let out = command_output(&mut command)
        .with_context(|| format!("failed to run git in {}", cwd.display()))?;
    if !out.status.success() {
        bail!(
            "git commit-tree failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Who did something to a commit, and when, exactly as the commit object
/// spells it.
///
/// The date keeps Git's own `<seconds> <±hhmm>` spelling rather than a parsed
/// timestamp. A rewrite that reformatted it would move the commit's offset to
/// whatever the rewriting machine happened to be set to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitStamp {
    pub name: String,
    pub email: String,
    pub date: String,
}

impl CommitStamp {
    /// The date in the form `git commit-tree` reads from the environment.
    fn git_date(&self) -> String {
        format!("@{}", self.date)
    }

    /// The identity as a commit or tag object header value spells it.
    fn git_line(&self) -> String {
        format!("{} <{}> {}", self.name, self.email, self.date)
    }

    fn parse(line: &str, what: &str) -> Result<Self> {
        let open = line
            .find('<')
            .with_context(|| format!("commit {what} {line:?} names no email"))?;
        let close = line[open..]
            .find('>')
            .map(|offset| open + offset)
            .with_context(|| format!("commit {what} {line:?} names no email"))?;
        Ok(Self {
            name: line[..open].trim_end().to_string(),
            email: line[open + 1..close].to_string(),
            date: line[close + 1..].trim().to_string(),
        })
    }
}

/// One commit header as the object spells it: the field name, and the whole
/// block it occupies — its `field value` line plus each continuation line
/// indented by one space, newline-separated and without a trailing newline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawHeader {
    pub field: String,
    pub block: String,
}

/// The header fields this module reads into named parts. Everything else is
/// carried and never inspected.
const INTERPRETED_HEADERS: [&str; 5] = ["tree", "parent", "author", "committer", "encoding"];

/// A commit object as the database holds it: everything a rewrite has to
/// carry forward unchanged.
///
/// The message is bytes. A commit message is not required to be UTF-8 — that
/// is what the `encoding` header is for — and a rewrite that decoded and
/// re-encoded one would change the object it claims to have only re-signed.
///
/// The headers are the object's own lines, in the object's own order, and they
/// are what a recreation writes back. The named fields beside them are the
/// same information parsed, because `commit-tree` takes the tree, the parents
/// and the identity stamps as arguments and environment rather than as text.
/// Two representations of one thing is the price of not being the only writer;
/// the verbatim one is authoritative, and a commit whose parsed form does not
/// spell its headers back exactly is recreated from the headers.
#[derive(Debug, Clone)]
pub struct RawCommit {
    pub tree: String,
    pub parents: Vec<String>,
    pub author: CommitStamp,
    pub committer: CommitStamp,
    pub encoding: Option<String>,
    /// Every header the object carries, in order. The signature headers are
    /// absent by construction: a recreated commit is signed afresh or not at
    /// all, so carrying the old `gpgsig` forward would attest to an object
    /// that no longer exists.
    pub headers: Vec<RawHeader>,
    pub message: Vec<u8>,
}

impl RawCommit {
    /// The field name of each header this module does not interpret, for a
    /// caller that has to say which headers a commit carries. `mergetag`,
    /// which a merge of a signed tag carries, is the common one.
    pub fn extra_header_fields(&self) -> Vec<String> {
        self.headers
            .iter()
            .filter(|header| !INTERPRETED_HEADERS.contains(&header.field.as_str()))
            .map(|header| header.field.clone())
            .collect()
    }

    /// Whether `git commit-tree` writes this object's non-parent bytes back
    /// exactly.
    ///
    /// `commit-tree` emits the headers it has flags for, in its own order,
    /// with the identity lines rebuilt from the parts it was given. That
    /// reproduces most commits and not all of them: a carried header, a
    /// header before `encoding`, or an identity line spelled with unusual
    /// whitespace all come back as different bytes — a different object,
    /// presented as the same commit with a new signature. Parent values are
    /// exempt because replacing them is what a rewrite does; their position
    /// is not.
    pub fn commit_tree_writes_it_back(&self) -> bool {
        let mut wanted: Vec<(&str, String)> = vec![("tree", format!("tree {}", self.tree))];
        wanted.extend(self.parents.iter().map(|_| ("parent", String::new())));
        wanted.push(("author", format!("author {}", self.author.git_line())));
        wanted.push((
            "committer",
            format!("committer {}", self.committer.git_line()),
        ));
        if let Some(encoding) = &self.encoding {
            wanted.push(("encoding", format!("encoding {encoding}")));
        }
        self.headers.len() == wanted.len()
            && self
                .headers
                .iter()
                .zip(&wanted)
                .all(|(have, (field, block))| {
                    have.field == *field && (*field == "parent" || &have.block == block)
                })
    }
}

/// Every commit in `base..head`, oldest first, with its message.
pub fn range_messages(cwd: &Path, base: &str, head: &str) -> Result<Vec<(String, Vec<u8>)>> {
    if let Some(messages) = listing::range_messages(cwd, base, head) {
        return Ok(messages);
    }
    // Even a concrete range can change with shallow boundaries or replacement
    // refs. Its ordered walk belongs to this mutable observation only.
    let walk = || git(cwd, &["rev-list", "--reverse", &format!("{base}..{head}")]);
    let commits = if concrete_pair(base, head) {
        answers::maybe_cached_text(cwd, &["message_walk", base, head], false, || {
            let commits = walk()?;
            if !commits.lines().all(is_full_object_id) {
                bail!("invalid git rev-list response");
            }
            let concrete = commits
                .lines()
                .next()
                .is_some_and(|id| id.len() == base.len());
            Ok((Some(commits), concrete))
        })?
        .context("git omitted commit walk")?
    } else {
        walk()?
    };
    let revisions: Vec<_> = commits.lines().collect();
    let read = read_listed_commits(cwd, &revisions)?;
    Ok(revisions
        .into_iter()
        .zip(read)
        .map(|(revision, commit)| (revision.to_string(), commit.message))
        .collect())
}

/// Listing and trailer walks supply concrete commit IDs. Share their ordinary
/// object stream, keeping raw identity reads and bounded commands separate.
fn read_listed_commits(cwd: &Path, revisions: &[&str]) -> Result<Vec<RawCommit>> {
    if !revisions.is_empty() && revisions.iter().all(|rev| is_full_object_id(rev)) {
        if let Some(commits) = with_object_reader(cwd, |reader| {
            revisions
                .iter()
                .map(|rev| match reader.contents(rev.as_bytes())? {
                    Object::Found { kind, bytes } if kind == "commit" => {
                        parse_commit_object(&bytes).ok()
                    }
                    _ => None,
                })
                .collect()
        }) {
            return Ok(commits);
        }
    }
    read_commits(cwd, revisions)
}

/// Read one commit object whole.
pub fn read_commit(cwd: &Path, rev: &str) -> Result<RawCommit> {
    let spec = format!("{rev}^{{commit}}");
    let raw = match batch_contents(cwd, spec.as_bytes()) {
        Some(Object::Found { kind, bytes, .. }) if kind == "commit" => bytes,
        _ => git_bytes(cwd, &["cat-file", "commit", rev])?,
    };
    parse_commit_object(&raw)
        .with_context(|| format!("cannot read commit {rev} in {}", cwd.display()))
}

/// Read commit objects in query order through one `cat-file --batch` process.
/// Annotated tags are peeled to commits, as with `read_commit`.
pub fn read_commits(cwd: &Path, revisions: &[&str]) -> Result<Vec<RawCommit>> {
    read_commits_with(cwd, revisions, false)
}

/// Read raw commit objects without following Git replacement refs.
pub(crate) fn read_commits_raw(cwd: &Path, revisions: &[&str]) -> Result<Vec<RawCommit>> {
    read_commits_with(cwd, revisions, true)
}

fn read_commits_with(
    cwd: &Path,
    revisions: &[&str],
    no_replace_objects: bool,
) -> Result<Vec<RawCommit>> {
    if revisions.is_empty() {
        return Ok(Vec::new());
    }
    let mut query = String::new();
    for revision in revisions {
        if revision.is_empty() || revision.contains(['\n', '\r', '\0']) {
            bail!("invalid commit revision {revision:?}");
        }
        query.push_str(revision);
        query.push_str("^{commit}\n");
    }
    let args: &[&str] = if no_replace_objects {
        &["--no-replace-objects", "cat-file", "--batch"]
    } else {
        &["cat-file", "--batch"]
    };
    let output = git_piped(cwd, args, query.as_bytes())?;
    let mut remaining = output.as_slice();
    let mut commits = Vec::with_capacity(revisions.len());
    for revision in revisions {
        let commit = (|| -> Result<RawCommit> {
            let newline = remaining
                .iter()
                .position(|byte| *byte == b'\n')
                .context("batch response has no header")?;
            let header = std::str::from_utf8(&remaining[..newline])?;
            let fields: Vec<_> = header.split_whitespace().collect();
            if fields.len() != 3 || fields[1] != "commit" {
                bail!("unexpected batch response: {header}");
            }
            let size: usize = fields[2].parse().context("invalid batch object size")?;
            remaining = &remaining[newline + 1..];
            if remaining.get(size) != Some(&b'\n') {
                bail!("batch response has a truncated object or missing terminator");
            }
            let raw = &remaining[..size];
            remaining = &remaining[size + 1..];
            parse_commit_object(raw)
        })()
        .with_context(|| format!("cannot read commit {revision} in {}", cwd.display()))?;
        commits.push(commit);
    }
    if !remaining.is_empty() {
        bail!("batch response contains extra objects");
    }
    Ok(commits)
}

/// Split a commit object into its headers and its message.
///
/// A header value may continue onto following lines, each indented by one
/// space; that is how a signature and a `mergetag` are stored. The message
/// begins after the first empty line and is taken verbatim to the end of the
/// object.
///
/// Every header is kept verbatim, in the order the object holds them, so a
/// commit is recreated with the headers it had rather than with the ones arc
/// knows about. The exceptions are the signature headers, which describe an
/// object that a recreation replaces. A header line ends at a line feed
/// alone, as Git reads it, so a carriage return before one is part of the
/// header's bytes.
fn parse_commit_object(raw: &[u8]) -> Result<RawCommit> {
    let split = raw
        .windows(2)
        .position(|pair| pair == b"\n\n")
        .context("commit object has no message")?;
    let (headers, message) = (&raw[..split], &raw[split + 2..]);
    let headers = std::str::from_utf8(headers).context("commit headers are not UTF-8")?;
    let mut tree = None;
    let mut parents = Vec::new();
    let mut author = None;
    let mut committer = None;
    let mut encoding = None;
    let mut kept: Vec<RawHeader> = Vec::new();
    // Whether the header being read is one to keep, so its continuation lines
    // travel with it. Only a signature is dropped, and its continuation lines
    // go with it.
    let mut keeping = false;
    for line in headers.split('\n') {
        if line.starts_with(' ') {
            if keeping {
                let header = kept.last_mut().expect("a kept header to extend");
                header.block.push('\n');
                header.block.push_str(line);
            }
            continue;
        }
        let (field, value) = line.split_once(' ').unwrap_or((line, ""));
        keeping = !matches!(field, "gpgsig" | "gpgsig-sha256");
        match field {
            "tree" => tree = Some(value.to_string()),
            "parent" => parents.push(value.to_string()),
            "author" => author = Some(CommitStamp::parse(value, "author")?),
            "committer" => committer = Some(CommitStamp::parse(value, "committer")?),
            "encoding" => encoding = Some(value.to_string()),
            _ => {}
        }
        if keeping {
            kept.push(RawHeader {
                field: field.to_string(),
                block: line.to_string(),
            });
        }
    }
    Ok(RawCommit {
        tree: tree.context("commit object names no tree")?,
        parents,
        author: author.context("commit object names no author")?,
        committer: committer.context("commit object names no committer")?,
        encoding,
        headers: kept,
        message: message.to_vec(),
    })
}

/// Write a commit holding `tree` under the given parents, carrying the given
/// author, committer, dates, encoding and message bytes, and signed when a
/// key is asked for. Touches no ref.
///
/// Recreating a commit this way changes its signature and its parents and
/// nothing else, so a commit rebuilt with the same inputs and no signature
/// has the same object id it started with.
///
/// `commit-tree` writes the headers it has flags for, in its own order, from
/// the parts it is given, so a commit whose header text it cannot spell back
/// is refused here and belongs to [`write_commit_object`], which assembles the
/// object itself. Refusing keeps the guarantee above true: a path that
/// silently reordered a header or reformatted an identity line would produce a
/// commit that is not the one it claims to have only re-signed.
/// Whether Git's effective `commit.gpgsign` setting is enabled in `cwd`.
///
/// Git accepts multiple boolean spellings (`true`, `yes`, `on`, `1`, etc.),
/// so Git itself resolves the value. Unset resolves to `false`.
pub fn commit_gpgsign(cwd: &Path) -> Result<bool> {
    let mut command = git_command_for(cwd);
    command
        .args(["config", "--get", "--type=bool", "commit.gpgsign"])
        .current_dir(cwd);
    let out = command_output(&mut command).context("cannot read git config commit.gpgsign")?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim() == "true")
    } else if out.status.code() == Some(1) {
        Ok(false)
    } else {
        bail!(
            "cannot read git config commit.gpgsign: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
}

pub fn commit_tree_as(
    cwd: &Path,
    commit: &RawCommit,
    sign: Option<Option<&str>>,
) -> Result<String> {
    let RawCommit {
        tree,
        parents,
        author,
        committer,
        encoding,
        headers: _,
        message,
    } = commit;
    if !commit.commit_tree_writes_it_back() {
        bail!(
            "git commit-tree cannot write back the headers of the commit holding tree {tree}: {}",
            commit
                .headers
                .iter()
                .map(|header| header.field.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    let mut args: Vec<String> = Vec::new();
    // The encoding header is written from configuration, so it travels as
    // configuration rather than as a flag `commit-tree` does not have.
    if let Some(encoding) = encoding {
        args.push("-c".into());
        args.push(format!("i18n.commitEncoding={encoding}"));
    }
    args.push("commit-tree".into());
    args.push(tree.clone());
    for parent in parents {
        args.push("-p".into());
        args.push(parent.clone());
    }
    if let Some(key) = sign {
        args.push(match key {
            Some(key) => format!("-S{key}"),
            None => "-S".into(),
        });
    }
    let mut command = git_command_for(cwd);
    command
        .args(&args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", &author.name)
        .env("GIT_AUTHOR_EMAIL", &author.email)
        .env("GIT_AUTHOR_DATE", author.git_date())
        .env("GIT_COMMITTER_NAME", &committer.name)
        .env("GIT_COMMITTER_EMAIL", &committer.email)
        .env("GIT_COMMITTER_DATE", committer.git_date())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let _answers = answers::command_scope(&command);
    let mut child = command
        .counted_spawn()
        .context("cannot run git commit-tree")?;
    let mut stdin = child.stdin.take().context("git commit-tree has no stdin")?;
    let message = message.to_vec();
    // The message goes out on its own thread for the same reason every other
    // piped Git call here does: a message larger than the pipe buffer
    // deadlocks a writer that is not being read from.
    let writer = thread::spawn(move || crate::process_group::write_input(&mut stdin, &message));
    let out = child.wait_with_output().context("git commit-tree failed")?;
    writer
        .join()
        .map_err(|_| anyhow::anyhow!("the commit-tree writer thread panicked"))??;
    if !out.status.success() {
        bail!(
            "git commit-tree failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Write the same commit [`commit_tree_as`] would, by assembling the object
/// text and hashing it, so every header the commit carries survives.
///
/// The header order is the object's own, with the signature last, which is
/// why a commit whose headers `commit-tree` would have written in that same
/// order comes out with the object id `commit-tree` would have given it.
pub fn write_commit_object(
    cwd: &Path,
    commit: &RawCommit,
    sign: Option<Option<&str>>,
) -> Result<String> {
    let unsigned = commit_object_text(commit, None);
    let object = match sign {
        Some(key) => {
            let signature = openpgp_sign(cwd, &unsigned, key)?;
            commit_object_text(commit, Some(&signature))
        }
        None => unsigned,
    };
    hash_object(cwd, "commit", &object)
}

/// One commit object, exactly as the database holds it: every header line the
/// commit carried, in the order it carried them, with the `parent` lines
/// replaced by the parents the commit now has and the signature written last.
///
/// Only two things about the header text are ever arc's own. Parents are, and
/// they go where the object had them — after `tree` for a commit that had
/// none, since that is where Git puts the first one. The signature is, and it
/// goes last, since that is where Git puts it and it covers everything above.
fn commit_object_text(commit: &RawCommit, signature: Option<&[u8]>) -> Vec<u8> {
    let mut out = Vec::new();
    let parents = |out: &mut Vec<u8>| {
        for parent in &commit.parents {
            out.extend_from_slice(b"parent ");
            out.extend_from_slice(parent.as_bytes());
            out.push(b'\n');
        }
    };
    let had_parents = commit.headers.iter().any(|header| header.field == "parent");
    let mut written = commit.parents.is_empty();
    for header in &commit.headers {
        if header.field == "parent" {
            if !written {
                parents(&mut out);
                written = true;
            }
            continue;
        }
        out.extend_from_slice(header.block.as_bytes());
        out.push(b'\n');
        if !written && !had_parents && header.field == "tree" {
            parents(&mut out);
            written = true;
        }
    }
    if let Some(signature) = signature {
        out.extend_from_slice(&folded_header("gpgsig", signature));
    }
    out.push(b'\n');
    out.extend_from_slice(&commit.message);
    out
}

/// A header whose value spans lines, written the way Git stores one: the
/// first line after the field name, every later line indented by one space.
fn folded_header(field: &str, value: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for (index, line) in value
        .strip_suffix(b"\n")
        .unwrap_or(value)
        .split(|byte| *byte == b'\n')
        .enumerate()
    {
        if index == 0 {
            out.extend_from_slice(field.as_bytes());
        }
        out.push(b' ');
        out.extend_from_slice(line);
        out.push(b'\n');
    }
    out
}

/// An annotated tag object as the database holds it.
///
/// The message is bytes for the same reason a commit's is, and the headers
/// under the tag name — the tagger line, and an `encoding` where there is one
/// — travel verbatim, so re-pointing a tag carries its authorship and date
/// rather than restating them.
#[derive(Debug, Clone)]
pub struct RawTag {
    pub object: String,
    pub kind: String,
    pub name: String,
    pub headers: Vec<String>,
    pub message: Vec<u8>,
    /// Whether the original carried a signature over its own text.
    pub signed: bool,
}

/// Read one annotated tag object whole.
pub fn read_tag(cwd: &Path, rev: &str) -> Result<RawTag> {
    let spec = format!("{rev}^{{tag}}");
    let raw = match batch_contents(cwd, spec.as_bytes()) {
        Some(Object::Found { kind, bytes, .. }) if kind == "tag" => bytes,
        _ => git_bytes(cwd, &["cat-file", "tag", rev])?,
    };
    parse_tag_object(&raw).with_context(|| format!("cannot read tag {rev} in {}", cwd.display()))
}

const PGP_SIGNATURE: &[u8] = b"-----BEGIN PGP SIGNATURE-----";

fn parse_tag_object(raw: &[u8]) -> Result<RawTag> {
    let split = raw
        .windows(2)
        .position(|pair| pair == b"\n\n")
        .context("tag object has no message")?;
    let (headers, body) = (&raw[..split], &raw[split + 2..]);
    let headers = std::str::from_utf8(headers).context("tag headers are not UTF-8")?;
    let mut object = None;
    let mut kind = None;
    let mut name = None;
    let mut carried: Vec<String> = Vec::new();
    for line in headers.split('\n') {
        if line.starts_with(' ') {
            if let Some(block) = carried.last_mut() {
                block.push('\n');
                block.push_str(line);
            }
            continue;
        }
        let (field, value) = line.split_once(' ').unwrap_or((line, ""));
        match field {
            "object" => object = Some(value.to_string()),
            "type" => kind = Some(value.to_string()),
            "tag" => name = Some(value.to_string()),
            _ => carried.push(line.to_string()),
        }
    }
    // A tag's signature is appended to its message rather than held in a
    // header, so the message is everything up to where the signature starts.
    let signature = body
        .windows(PGP_SIGNATURE.len())
        .position(|window| window == PGP_SIGNATURE);
    Ok(RawTag {
        object: object.context("tag object names no object")?,
        kind: kind.context("tag object names no type")?,
        name: name.context("tag object names no tag")?,
        headers: carried,
        message: body[..signature.unwrap_or(body.len())].to_vec(),
        signed: signature.is_some(),
    })
}

/// Write an annotated tag object, signed when a key is asked for. Touches no
/// ref.
pub fn write_tag_object(cwd: &Path, tag: &RawTag, sign: Option<Option<&str>>) -> Result<String> {
    let mut object = tag_object_text(tag);
    if let Some(key) = sign {
        let signature = openpgp_sign(cwd, &object, key)?;
        object.extend_from_slice(&signature);
    }
    hash_object(cwd, "tag", &object)
}

/// One tag object up to its signature, which is what a tag signature covers.
fn tag_object_text(tag: &RawTag) -> Vec<u8> {
    let mut out = Vec::new();
    for (field, value) in [
        ("object", &tag.object),
        ("type", &tag.kind),
        ("tag", &tag.name),
    ] {
        out.extend_from_slice(format!("{field} {value}\n").as_bytes());
    }
    for block in &tag.headers {
        out.extend_from_slice(block.as_bytes());
        out.push(b'\n');
    }
    out.push(b'\n');
    out.extend_from_slice(&tag.message);
    out
}

/// Store an object of the given type and answer with its name.
fn hash_object(cwd: &Path, kind: &str, object: &[u8]) -> Result<String> {
    let out = git_piped(cwd, &["hash-object", "-t", kind, "-w", "--stdin"], object)?;
    Ok(String::from_utf8_lossy(&out).trim().to_string())
}

/// Git with `input` on its standard input, answering with its standard
/// output. The editor pins every other Git call here gets apply to these too.
#[track_caller]
pub(crate) fn git_piped(cwd: &Path, args: &[&str], input: &[u8]) -> Result<Vec<u8>> {
    let owned: Vec<String> = args.iter().map(|arg| (*arg).to_string()).collect();
    let mut command = git_command_for(cwd);
    command.current_dir(cwd);
    piped_output_with(command, "git", &owned, input)
}

/// Replace the note `commit` holds under `refs/notes/<name>` with `text`.
pub fn set_note(cwd: &Path, name: &str, commit: &str, text: &str) -> Result<()> {
    let notes = format!("--ref={name}");
    git_piped(
        cwd,
        &["notes", &notes, "add", "-f", "-F", "-", commit],
        text.as_bytes(),
    )?;
    Ok(())
}

/// The note `commit` holds under `refs/notes/<name>`, if any.
pub fn read_note(cwd: &Path, name: &str, commit: &str) -> Result<Option<String>> {
    let notes = format!("--ref={name}");
    let output = git_command_for(cwd)
        .args(["notes", &notes, "show", commit])
        .current_dir(cwd)
        .counted_output()
        .with_context(|| format!("failed to run git in {}", cwd.display()))?;
    Ok(output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned()))
}

/// Every commit that holds a note under `refs/notes/<name>`.
pub fn noted_commits(cwd: &Path, name: &str) -> Result<Vec<String>> {
    let notes = format!("--ref={name}");
    Ok(git(cwd, &["notes", &notes, "list"])?
        .lines()
        .filter_map(|line| line.split_once(' ').map(|(_, commit)| commit.to_string()))
        .collect())
}

/// An armored detached signature over `payload`, made by the OpenPGP program
/// and key Git itself would use.
///
/// `--key` names the key when the caller has one; otherwise it is
/// `user.signingkey`, and where that is unset the signing program's own
/// default key. A repository configured for a signature format this cannot
/// produce is refused rather than signed with the wrong one.
fn openpgp_sign(cwd: &Path, payload: &[u8], key: Option<&str>) -> Result<Vec<u8>> {
    let format = config_value(cwd, "gpg.format")?.unwrap_or_else(|| "openpgp".to_string());
    if format != "openpgp" {
        bail!(
            "gpg.format is {format}; carrying a commit's other headers through a rewrite \
             assembles the object here, and only an openpgp signature can be made over it"
        );
    }
    let program = config_value(cwd, "gpg.program")?.unwrap_or_else(|| "gpg".to_string());
    let key = match key {
        Some(key) => Some(key.to_string()),
        None => config_value(cwd, "user.signingkey")?,
    };
    let mut args: Vec<String> = vec![
        "--status-fd=2".into(),
        "--detach-sign".into(),
        "--armor".into(),
    ];
    if let Some(key) = &key {
        args.push("--local-user".into());
        args.push(key.clone());
    }
    let signature = piped_output(&program, &args, payload, |command| {
        command.current_dir(cwd);
    })
    .with_context(|| format!("cannot sign with {program}"))?;
    if !signature.starts_with(PGP_SIGNATURE) {
        bail!("{program} produced no armored signature");
    }
    Ok(signature)
}

/// One Git configuration value, or nothing where it is unset.
fn config_value(cwd: &Path, key: &str) -> Result<Option<String>> {
    let mut command = git_command_for(cwd);
    command.args(["config", "--get", key]).current_dir(cwd);
    let out = command_output(&mut command)
        .with_context(|| format!("failed to read git config in {}", cwd.display()))?;
    if !out.status.success() {
        return Ok(None);
    }
    let value = String::from_utf8_lossy(&out.stdout).trim().to_string();
    Ok((!value.is_empty()).then_some(value))
}

/// Every Git configuration entry whose key matches `key_pattern`, as
/// `(key, value)`. Nothing matching, or a configuration Git cannot read, is
/// no entries.
fn config_entries(cwd: &Path, key_pattern: &str) -> Result<Vec<(String, String)>> {
    let mut command = git_command_for(cwd);
    command
        .args(["config", "-z", "--get-regexp", key_pattern])
        .current_dir(cwd);
    let out = command_output(&mut command)
        .with_context(|| format!("failed to read git config in {}", cwd.display()))?;
    if !out.status.success() {
        return Ok(Vec::new());
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .split('\0')
        .filter_map(|entry| entry.split_once('\n'))
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect())
}

/// Run a program with `input` on its standard input, answering with its
/// standard output.
///
/// The input goes out on its own thread: an input larger than the pipe buffer
/// deadlocks a writer nobody is reading from.
#[allow(
    clippy::disallowed_methods,
    reason = "The operator-configured signing program is not supplied by the project tree."
)]
fn piped_output(
    program: &str,
    args: &[String],
    input: &[u8],
    setup: impl FnOnce(&mut Command),
) -> Result<Vec<u8>> {
    let mut command = crate::child_command::command(program);
    setup(&mut command);
    piped_output_with(command, program, args, input)
}

/// The same, for a caller that has already built the command.
#[track_caller]
fn piped_output_with(
    mut command: Command,
    program: &str,
    args: &[String],
    input: &[u8],
) -> Result<Vec<u8>> {
    command
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let _answers = answers::command_scope(&command);
    let deadline = COMMAND_DEADLINE.get();
    if deadline.is_some() {
        command.process_group(0);
    }
    let mut child = command
        .counted_spawn()
        .with_context(|| format!("cannot run {program}"))?;
    let mut stdin = child
        .stdin
        .take()
        .with_context(|| format!("{program} has no stdin"))?;
    let input = input.to_vec();
    let writer = thread::spawn(move || crate::process_group::write_input(&mut stdin, &input));
    let (out, written) = match deadline {
        Some(deadline) => wait_for_output(
            crate::process_group::OwnedGroup::adopt_readonly(child),
            deadline,
            Some(writer),
        ),
        None => child
            .wait_with_output()
            .map_err(anyhow::Error::from)
            .and_then(|out| {
                let written = writer
                    .join()
                    .map_err(|_| anyhow::anyhow!("{program} writer panicked"))?;
                Ok((out, written))
            }),
    }
    .with_context(|| format!("{program} failed"))?;
    // A child that failed before reading all of its input leaves the write a
    // broken pipe; its own stderr says why.
    if !out.status.success() {
        bail!(
            "{program} {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    written.with_context(|| format!("cannot write to {program}"))?;
    Ok(out.stdout)
}

/// File-type bits of a Git tree entry mode (`S_IFMT` and its four Git types).
const TREE_MODE_TYPE_MASK: u32 = 0o170000;
const TREE_MODE_DIR: u32 = 0o040000;
const TREE_MODE_REG: u32 = 0o100000;
const TREE_MODE_SYMLINK: u32 = 0o120000;
const TREE_MODE_GITLINK: u32 = 0o160000;

/// Outcome of walking raw Git tree objects for `path` at a full commit/tree OID.
enum TreeEntry {
    /// Entry exists in its parent tree (its blob object need not be present).
    Present { mode: u32, oid: String },
    /// Every ancestor tree object was present and parsed cleanly, and `path` is
    /// absent (or an intermediate component is not a directory).
    Absent,
    /// The commit, root tree, or an intermediate subtree is missing/unreadable,
    /// or `path` is not a plain repo-relative path; absence is not proven.
    Unavailable,
}

/// Locate one direct child entry named `wanted` in a raw Git tree object.
/// Returns `None` if the tree bytes are malformed, `Some(None)` if every entry
/// parsed cleanly and `wanted` is absent, or `Some(Some((mode, oid_hex)))`.
fn find_tree_entry(
    mut bytes: &[u8],
    oid_bytes: usize,
    wanted: &[u8],
) -> Option<Option<(u32, String)>> {
    let mut found = None;
    while !bytes.is_empty() {
        let space = bytes.iter().position(|b| *b == b' ')?;
        let mode_str = std::str::from_utf8(&bytes[..space]).ok()?;
        if mode_str.is_empty() || !mode_str.bytes().all(|b| matches!(b, b'0'..=b'7')) {
            return None;
        }
        let mode = u32::from_str_radix(mode_str, 8).ok()?;
        bytes = &bytes[space + 1..];
        let nul = bytes.iter().position(|b| *b == 0)?;
        let name = &bytes[..nul];
        bytes = &bytes[nul + 1..];
        if bytes.len() < oid_bytes {
            return None;
        }
        let oid = &bytes[..oid_bytes];
        bytes = &bytes[oid_bytes..];
        if name == wanted {
            found = Some((mode, hex::encode(oid)));
        }
    }
    Some(found)
}

/// Walk `path` through the present tree objects of full OID `rev` using the
/// open `cat-file --batch-command -Z` reader. Distinguishes proven tree-entry
/// absence from missing blobs, missing subtrees, and nonexistent commits.
fn lookup_tree_entry(cwd: &Path, rev: &str, path: &str) -> TreeEntry {
    if !is_object_id(rev) || path.is_empty() || path.contains('\0') {
        return TreeEntry::Unavailable;
    }
    let segments: Vec<&str> = path.split('/').collect();
    if segments
        .iter()
        .any(|segment| segment.is_empty() || *segment == "." || *segment == "..")
    {
        return TreeEntry::Unavailable;
    }
    let oid_bytes = rev.len() / 2;
    let root_spec = format!("{rev}^{{tree}}");
    let mut current_tree = match batch_contents(cwd, root_spec.as_bytes()) {
        Some(Object::Found { kind, bytes }) if kind == "tree" => bytes,
        _ => return TreeEntry::Unavailable,
    };
    let (dirs, leaf) = segments.split_at(segments.len() - 1);
    for dir in dirs {
        match find_tree_entry(&current_tree, oid_bytes, dir.as_bytes()) {
            None => return TreeEntry::Unavailable,
            Some(None) => return TreeEntry::Absent,
            Some(Some((mode, oid))) => match mode & TREE_MODE_TYPE_MASK {
                TREE_MODE_DIR => match batch_contents(cwd, oid.as_bytes()) {
                    Some(Object::Found { kind, bytes }) if kind == "tree" => current_tree = bytes,
                    _ => return TreeEntry::Unavailable,
                },
                TREE_MODE_REG | TREE_MODE_SYMLINK | TREE_MODE_GITLINK => {
                    return TreeEntry::Absent;
                }
                _ => return TreeEntry::Unavailable,
            },
        }
    }
    match find_tree_entry(&current_tree, oid_bytes, leaf[0].as_bytes()) {
        None => TreeEntry::Unavailable,
        Some(None) => TreeEntry::Absent,
        Some(Some((mode, oid))) => TreeEntry::Present { mode, oid },
    }
}

/// Whether a path argument in `<rev>:<path>` is relative to the caller's
/// working subdirectory (`./...`, `../...`, `.`, or `..`).
fn is_cwd_sensitive_path(path: &str) -> bool {
    is_cwd_sensitive_path_bytes(path.as_bytes())
}

fn is_cwd_sensitive_path_bytes(path: &[u8]) -> bool {
    matches!(path, b"." | b"..")
        || path.starts_with(b"./")
        || path.starts_with(b"../")
        || path.starts_with(b".^")
        || path.starts_with(b"..^")
}

fn file_at_uncached(cwd: &Path, object: &str) -> Result<Option<String>> {
    let out = git_command_for(cwd)
        .args(["rev-parse", "--verify", "-q", object])
        .current_dir(cwd)
        .counted_output()
        .with_context(|| format!("failed to run git in {}", cwd.display()))?;
    if out.status.code() == Some(1) {
        return Ok(None);
    }
    if !out.status.success() {
        bail!(
            "git rev-parse --verify -q {object} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let blob = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let bytes = blob_bytes(cwd, &blob)?;
    let text = String::from_utf8(bytes).with_context(|| format!("{object} is not UTF-8"))?;
    Ok(Some(text))
}

/// A tracked file's text as committed at `rev`, or `None` when that revision
/// holds no such path.
pub fn file_at(cwd: &Path, rev: &str, path: &str) -> Result<Option<String>> {
    if is_cwd_sensitive_spec(rev.as_bytes()) || is_cwd_sensitive_path(path) {
        return file_at_uncached(cwd, &format!("{rev}:{path}"));
    }
    let resolved = if is_object_id(rev) {
        rev.to_owned()
    } else {
        let Some(id) = ref_value(cwd, rev)? else {
            return Ok(None);
        };
        id
    };
    let rev = resolved.as_str();
    let immutable = is_object_id(rev);
    answers::maybe_cached_text(cwd, &["file_at", rev, path], immutable, || {
        let object = format!("{rev}:{path}");
        if let Some(answer) = batch_contents(cwd, object.as_bytes()) {
            match answer {
                Object::Missing => {
                    // Prove absence from the actual tree entries rather than
                    // assuming a `missing` response means the path is absent:
                    // missing loose blobs, missing subtrees, or a commit
                    // arriving concurrently all report `missing` here.
                    match lookup_tree_entry(cwd, rev, path) {
                        TreeEntry::Absent => return Ok((None, immutable)),
                        TreeEntry::Present { mode, oid }
                            if matches!(
                                mode & TREE_MODE_TYPE_MASK,
                                TREE_MODE_REG | TREE_MODE_SYMLINK
                            ) =>
                        {
                            // Entry exists in the tree: either the commit
                            // arrived concurrently or its blob is unavailable
                            // (which errors rather than hiding the file).
                            let bytes = blob_bytes(cwd, &oid)?;
                            let text = String::from_utf8(bytes)
                                .with_context(|| format!("{object} is not UTF-8"))?;
                            return Ok((Some(text), immutable));
                        }
                        TreeEntry::Present { .. } | TreeEntry::Unavailable => {}
                    }
                }
                Object::Found { kind, bytes } if kind == "blob" => {
                    let text = String::from_utf8(bytes)
                        .with_context(|| format!("{object} is not UTF-8"))?;
                    return Ok((Some(text), true));
                }
                Object::Found { .. } | Object::Submodule => {}
            }
        }
        let found = file_at_uncached(cwd, &object)?;
        // Never cache a negative fallback without tree-entry proof.
        let cache = found.is_some();
        Ok((found, cache))
    })
}

/// A blob's bytes, exactly as the object store holds them.
pub fn blob_bytes(cwd: &Path, blob: &str) -> Result<Vec<u8>> {
    if is_cwd_sensitive_spec(blob.as_bytes()) {
        return git_bytes(cwd, &["cat-file", "blob", blob]);
    }
    let resolved = if is_object_id(blob) {
        blob.to_owned()
    } else {
        ref_value(cwd, blob)?.unwrap_or_else(|| blob.to_owned())
    };
    Ok(answers::optional_bytes(
        cwd,
        &["blob_bytes", &resolved],
        is_object_id(&resolved),
        || {
            if let Some(Object::Found { kind, bytes }) = batch_contents(cwd, resolved.as_bytes()) {
                if kind == "blob" {
                    return Ok(Some(bytes));
                }
            }
            git_bytes(cwd, &["cat-file", "blob", &resolved]).map(Some)
        },
    )?
    .expect("blob reads return bytes"))
}

/// Git's raw output, for the callers that read objects rather than text.
#[track_caller]
pub(crate) fn git_bytes(cwd: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let mut command = git_command_for(cwd);
    command.args(args).current_dir(cwd);
    let out = command_output(&mut command)
        .with_context(|| format!("failed to run git in {}", cwd.display()))?;
    if !out.status.success() {
        bail!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(out.stdout)
}

/// How each commit reachable from `rev` is signed, newest first: the commit,
/// Git's one-letter verification result, and the key that signed it.
///
/// The verification letter and the key are what Git itself reports, including
/// `N` for no signature and an empty key where there is none to name.
pub fn signature_survey(cwd: &Path, rev: &str) -> Result<Vec<(String, String, String)>> {
    let out = git(cwd, &["log", "--format=%H%x00%G?%x00%GK", rev])?;
    out.lines()
        .filter(|line| !line.is_empty())
        .map(|line| {
            let mut fields = line.split('\0');
            let commit = fields.next().unwrap_or_default().to_string();
            let verification = fields.next().unwrap_or_default().to_string();
            let key = fields.next().unwrap_or_default().to_string();
            if commit.is_empty() {
                bail!("git log returned a row naming no commit");
            }
            Ok((commit, verification, key))
        })
        .collect()
}

/// Every commit from `from` through `rev`, parents before children.
///
/// `from` is included, and its own ancestry is not: excluding the parents of
/// `from` is what makes the range start there rather than at the root, and it
/// is spelled that way so a root commit — which has no parents to exclude —
/// needs no special case.
pub fn commits_from(cwd: &Path, from: &str, rev: &str) -> Result<Vec<String>> {
    let out = git(
        cwd,
        &[
            "rev-list",
            "--topo-order",
            "--reverse",
            rev,
            &format!("^{from}^@"),
        ],
    )?;
    Ok(out.lines().map(str::to_string).collect())
}

/// One local branch or tag.
#[derive(Debug, Clone)]
pub struct LocalRef {
    pub name: String,
    /// What the ref names, which for an annotated tag is the tag object.
    pub object: String,
    /// The object type, which separates a tag pointing straight at a commit
    /// from an annotated tag object, which names a commit but is not one.
    pub kind: String,
    /// The commit the ref leads to: the object itself where that is already a
    /// commit, and what an annotated tag peels to otherwise. A rewrite maps
    /// commits, so this is the id to look up.
    pub commit: String,
}

/// Every local branch and tag.
pub fn local_refs(cwd: &Path) -> Result<Vec<LocalRef>> {
    let out = git(
        cwd,
        &[
            "for-each-ref",
            "--format=%(refname)%00%(objectname)%00%(objecttype)%00%(*objectname)",
            "refs/heads/",
            "refs/tags/",
        ],
    )?;
    Ok(out
        .lines()
        .filter_map(|line| {
            let mut fields = line.split('\0');
            let name = fields.next()?.to_string();
            let object = fields.next()?.to_string();
            let kind = fields.next()?.to_string();
            let peeled = fields.next().unwrap_or_default();
            let commit = if peeled.is_empty() {
                object.clone()
            } else {
                peeled.to_string()
            };
            Some(LocalRef {
                name,
                object,
                kind,
                commit,
            })
        })
        .collect())
}

pub fn blob_oid(cwd: &Path, rev: &str, path: &str) -> Option<String> {
    if is_cwd_sensitive_spec(rev.as_bytes()) || is_cwd_sensitive_path(path) {
        return git(cwd, &["rev-parse", "--verify", &format!("{rev}:{path}")]).ok();
    }
    let resolved = if is_object_id(rev) {
        rev.to_owned()
    } else {
        ref_value(cwd, rev).ok().flatten()?
    };
    let object = format!("{resolved}:{path}");
    if let Some(info) = batch_info(cwd, object.as_bytes()) {
        match info {
            ObjectInfo::Found { id, .. } => return Some(id),
            ObjectInfo::Missing => match lookup_tree_entry(cwd, &resolved, path) {
                TreeEntry::Present { oid, .. } => return Some(oid),
                TreeEntry::Absent => return None,
                TreeEntry::Unavailable => {}
            },
            ObjectInfo::Ambiguous => {}
        }
    }
    git(cwd, &["rev-parse", "--verify", &object]).ok()
}

fn ls_tree_entry(cwd: &Path, rev: &str, path: &str) -> Result<Option<(u32, String)>> {
    let normalized = path.trim_end_matches('/');
    if normalized.is_empty() {
        return Ok(None);
    }
    let mut command = git_command_for(cwd);
    command
        .args(["ls-tree", "-z", "--full-tree", rev, "--", normalized])
        .current_dir(cwd);
    let out = command_output(&mut command)
        .with_context(|| format!("failed to run git ls-tree in {}", cwd.display()))?;
    if !out.status.success() {
        bail!(
            "git ls-tree {} -- {} failed: {}",
            rev,
            normalized,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    for record in out.stdout.split(|byte| *byte == 0) {
        if record.is_empty() {
            continue;
        }
        let text = std::str::from_utf8(record)
            .with_context(|| format!("non-UTF8 git ls-tree output for {normalized:?}"))?;
        let Some((meta, entry_path)) = text.split_once('\t') else {
            continue;
        };
        if entry_path != normalized {
            continue;
        }
        let mut parts = meta.split_whitespace();
        let Some(mode_str) = parts.next() else {
            continue;
        };
        let _kind = parts.next();
        let Some(oid) = parts.next() else {
            continue;
        };
        let mode = u32::from_str_radix(mode_str, 8)
            .with_context(|| format!("invalid Git mode {mode_str:?} for {normalized:?}"))?;
        return Ok(Some((mode, oid.to_string())));
    }
    Ok(None)
}

/// Read a regular file blob and its Git file mode (`0o100644` or `0o100755`)
/// from `rev` at `path`. Returns `Ok(None)` when `path` is absent at `rev`,
/// and an error when `path` is not a regular file (e.g. a directory, symlink,
/// or submodule).
pub fn regular_blob_bytes(cwd: &Path, rev: &str, path: &str) -> Result<Option<(u32, Vec<u8>)>> {
    let resolved = if is_object_id(rev) {
        rev.to_owned()
    } else {
        match ref_value(cwd, rev)? {
            Some(oid) => oid,
            None => rev_parse(cwd, rev)?,
        }
    };
    let (mode, oid) = match lookup_tree_entry(cwd, &resolved, path) {
        TreeEntry::Absent => return Ok(None),
        TreeEntry::Present { mode, oid } => (mode, oid),
        TreeEntry::Unavailable => match ls_tree_entry(cwd, &resolved, path)? {
            None => return Ok(None),
            Some(entry) => entry,
        },
    };
    if mode != 0o100644 && mode != 0o100755 {
        anyhow::bail!(
            "path {path:?} at {} has non-regular Git mode {mode:o}; only regular files can be overlaid",
            &resolved[..resolved.len().min(8)]
        );
    }
    let bytes = blob_bytes(cwd, &oid)?;
    Ok(Some((mode, bytes)))
}

/// The tree a commit points at, for comparing what was committed with what was
/// actually there.
pub fn commit_tree(cwd: &Path, rev: &str) -> Result<String> {
    if is_cwd_sensitive_spec(rev.as_bytes()) {
        return git(cwd, &["rev-parse", &format!("{rev}^{{tree}}")]);
    }
    let resolved = if is_object_id(rev) {
        rev.to_owned()
    } else {
        ref_value(cwd, rev)?.unwrap_or_else(|| rev.to_owned())
    };
    let rev = resolved.as_str();
    answers::text(cwd, &["commit_tree", rev], is_object_id(rev), || {
        let spec = format!("{rev}^{{tree}}");
        if let Some(ObjectInfo::Found { id, kind }) = batch_info(cwd, spec.as_bytes()) {
            if kind == "tree" {
                return Ok(id);
            }
        }
        git(cwd, &["rev-parse", &spec])
    })
}

/// Whether `cwd` snapshots and checks tracked content only, without traversing
/// or staging untracked trees.
///
/// Applies when the repository explicitly hides untracked files
/// (`status.showUntrackedFiles = no`), when `cwd` is bound to a bare repository
/// through an explicit external `GIT_WORK_TREE`, or when the checkout root has
/// no colocated `.git` entry (external work tree such as a dotfiles home).
fn config_file_may_set_show_untracked(path: &Path) -> bool {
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

fn git_config_may_set_show_untracked(repo: &answers::Repository) -> bool {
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

/// How many commits `branch` carries that `base` does not. Either side
/// failing to resolve is an error, not a zero a reader would sum.
///
/// Discover the branch a repository presents as its integration branch.
///
/// Git lists the primary worktree first, so its checked-out branch is the
/// strongest local signal. When that worktree is detached, `origin/HEAD` is
/// used when it names a non-fork branch. `None` means no safe branch was
/// discoverable; callers must not substitute a literal branch name, because
/// it could resolve to an unrelated history.
fn origin_head_branch(cwd: &Path) -> Option<String> {
    answers::optional_text(cwd, &["origin_head"], false, || {
        Ok(git(
            cwd,
            &["symbolic-ref", "--short", "-q", "refs/remotes/origin/HEAD"],
        )
        .ok()
        .and_then(|branch| branch.strip_prefix("origin/").map(str::to_string))
        .filter(|branch| !branch.is_empty()))
    })
    .ok()
    .flatten()
}

pub fn default_branch(cwd: &Path) -> Option<String> {
    // `origin/HEAD` is a property of the repository, so it is asked first: the
    // primary worktree's branch is whatever someone happens to have checked
    // out, and a fork measured against that changes its answer when an
    // unrelated checkout moves.
    let declared = origin_head_branch(cwd).filter(|branch| !is_working_branch(cwd, branch));
    if declared.is_some() {
        return declared;
    }

    // Without a declared default the primary checkout is the best remaining
    // evidence, but only when it holds an integration branch. A branch arc
    // itself creates is work in progress and never something a fork
    // integrates into, so it yields no base rather than a misleading one.
    primary_worktree_branch(cwd)
        .ok()
        .flatten()
        .filter(|branch| !branch.is_empty())
        .filter(|branch| !is_working_branch(cwd, branch))
}

/// `default_branch` reusing an already-loaded ledger state map so orientation
/// callers never reopen the store or clone every change state.
pub fn default_branch_with_states(
    cwd: &Path,
    states: &std::collections::BTreeMap<String, crate::state::ChangeState>,
) -> Option<String> {
    let working = |branch: &str| {
        is_fork_branch(branch)
            || branch.starts_with("arc/")
            || states.values().any(|state| state.branch == branch)
    };
    let declared = origin_head_branch(cwd).filter(|branch| !working(branch));
    if declared.is_some() {
        return declared;
    }
    primary_worktree_branch(cwd)
        .ok()
        .flatten()
        .filter(|branch| !branch.is_empty())
        .filter(|branch| !working(branch))
}

/// Forks, conventional change branches, and ledger-recorded branches carry
/// work rather than an implicit integration target. Unreadable ownership
/// evidence prevents guessing a target.
fn is_working_branch(cwd: &Path, branch: &str) -> bool {
    if is_fork_branch(branch) || branch.starts_with("arc/") {
        return true;
    }
    let recorded = (|| -> Result<bool> {
        let root = crate::store::Store::resolve_root(cwd)?;
        let Some(store) = crate::store::Store::open_at_for(&root, cwd)? else {
            return Ok(false);
        };
        store.has_recorded_branch(branch)
    })();
    recorded.unwrap_or(true)
}

pub fn ahead_count(cwd: &Path, base: &str, branch: &str) -> Result<usize> {
    let out = git(cwd, &["rev-list", "--count", &format!("{base}..{branch}")])?;
    out.trim()
        .parse::<usize>()
        .with_context(|| format!("cannot parse rev-list count {out:?}"))
}

/// One local branch with what an ownership report needs: its tip and when
/// that tip was committed. Reading refs only.
#[derive(Debug, Clone)]
pub struct BranchTip {
    pub name: String,
    /// The tip's committer timestamp, when Git records one.
    pub committed_at: Option<i64>,
}

/// Every local branch with its tip. One `for-each-ref` over `refs/heads/`;
/// no tree or file content is read.
pub fn branch_tips(cwd: &Path) -> Result<Vec<BranchTip>> {
    let out = git(
        cwd,
        &[
            "for-each-ref",
            "--format=%(refname:short)%00%(committerdate:unix)",
            "refs/heads/",
        ],
    )?;
    Ok(out
        .lines()
        .filter_map(|line| {
            let mut fields = line.split('\0');
            let name = fields.next()?.to_string();
            let committed_at = fields.next().and_then(|value| value.trim().parse().ok());
            Some(BranchTip { name, committed_at })
        })
        .collect())
}

/// Commits each side of `target...branch` carries alone, as `(behind,
/// ahead)`: how far the target has moved past the branch, and how much work
/// the branch holds that the target does not.
pub fn divergence(cwd: &Path, target: &str, branch: &str) -> Result<(usize, usize)> {
    let out = git(
        cwd,
        &[
            "rev-list",
            "--left-right",
            "--count",
            &format!("{target}...{branch}"),
        ],
    )?;
    let mut parts = out.split_whitespace();
    let behind = parts
        .next()
        .and_then(|value| value.parse().ok())
        .context("git rev-list --left-right returned no left count")?;
    let ahead = parts
        .next()
        .and_then(|value| value.parse().ok())
        .context("git rev-list --left-right returned no right count")?;
    Ok((behind, ahead))
}

/// One local branch with its tip timestamp and optional `(behind, ahead)`
/// divergence against a target branch, fetched in one `for-each-ref`.
#[derive(Debug, Clone)]
pub struct BranchTipWithDivergence {
    pub name: String,
    pub committed_at: Option<i64>,
    pub divergence: Option<(usize, usize)>,
}

/// Every local branch's tip timestamp and `(behind, ahead)` divergence against
/// `target` in a single `git for-each-ref` process. Falls back to `branch_tips`
/// (with `divergence: None`) when this Git does not support `ahead-behind`.
pub fn branch_tips_with_divergences(
    cwd: &Path,
    target: &str,
) -> Result<Vec<BranchTipWithDivergence>> {
    let format =
        format!("--format=%(refname:short)%00%(committerdate:unix)%00%(ahead-behind:{target})");
    if let Ok(out) = git(cwd, &["for-each-ref", &format, "refs/heads/"]) {
        let parsed: Option<Vec<BranchTipWithDivergence>> = out
            .lines()
            .map(|line| {
                let mut fields = line.split('\0');
                let name = fields.next()?.to_string();
                let committed_at = fields.next().and_then(|value| value.trim().parse().ok());
                let counts = fields.next()?;
                let (ahead, behind) = counts.trim().split_once(' ')?;
                let divergence = Some((behind.parse().ok()?, ahead.parse().ok()?));
                Some(BranchTipWithDivergence {
                    name,
                    committed_at,
                    divergence,
                })
            })
            .collect();
        if let Some(rows) = parsed {
            return Ok(rows);
        }
    }
    Ok(branch_tips(cwd)?
        .into_iter()
        .map(|tip| BranchTipWithDivergence {
            name: tip.name,
            committed_at: tip.committed_at,
            divergence: None,
        })
        .collect())
}

/// The upstream a local branch is configured to track (`branch.<name>.remote`
/// and `branch.<name>.merge`), as `(short name, full ref name)`. None when it
/// tracks nothing. Configuration only: the named ref need not exist.
pub fn branch_upstream(cwd: &Path, branch: &str) -> Result<Option<(String, String)>> {
    let out = git(
        cwd,
        &[
            "for-each-ref",
            "--format=%(upstream:short)%00%(upstream)",
            &format!("refs/heads/{branch}"),
        ],
    )?;
    let mut fields = out.lines().next().unwrap_or_default().split('\0');
    Ok(match (fields.next(), fields.next()) {
        (Some(short), Some(full)) if !full.is_empty() => {
            Some((short.to_string(), full.to_string()))
        }
        _ => None,
    })
}

/// How a remote-tracking ref relates to a local branch according to every
/// remote's `remote.<name>.fetch` refspecs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteRefOwnership {
    /// Every active fetch refspec writing this tracking ref maps directly from
    /// `refs/heads/<branch>`.
    DirectOwn,
    /// Unambiguously proven by `remote.<name>.fetch` to track a namespaced
    /// delivery ref `refs/heads/<ns>/<branch>` mapped to local `<branch>`.
    ProvenNamespacedOwn { remote: String, source: String },
    /// Not proven to belong exclusively to `<branch>` (missing mapping,
    /// unrelated branch, ambiguous/overlapping mappings, or protected branch).
    Other {
        /// Local branch names this tracking ref corresponds to (directly or via
        /// a namespace mapping), used for target-branch protection.
        mapped_branches: BTreeSet<String>,
    },
}

/// One remote's fetch refspecs: where its refs are written, and which of its
/// refs a negative refspec leaves out.
#[derive(Default)]
struct RemoteFetch {
    /// `(source, destination)` of each positive refspec.
    mapped: Vec<(String, String)>,
    /// Source patterns of the negative refspecs.
    excluded: Vec<String>,
}

impl RemoteFetch {
    fn is_excluded(&self, source: &str) -> bool {
        self.excluded
            .iter()
            .any(|pattern| glob_capture(pattern, source).is_some())
    }

    /// Local branch names proven for `source` (`refs/heads/<ns>/<local>`) via
    /// namespace-mapping refspecs on `remote`.
    fn namespace_mapped_local_branches(
        &self,
        remote: &str,
        source: &str,
        reference: Option<&str>,
    ) -> BTreeSet<String> {
        let mut locals = BTreeSet::new();
        if self.is_excluded(source) {
            return locals;
        }
        let Some(remote_branch) = source.strip_prefix("refs/heads/") else {
            return locals;
        };
        let remote_tracking_prefix = format!("refs/remotes/{remote}/");
        for (sp, dp) in &self.mapped {
            if sp.contains('*') && dp.contains('*') {
                let Some(ns) = sp
                    .strip_prefix("refs/heads/")
                    .and_then(|rest| rest.strip_suffix("/*"))
                    .filter(|ns| !ns.is_empty() && !ns.contains('*'))
                else {
                    continue;
                };
                let Some(local) = glob_capture(sp, source).filter(|local| !local.is_empty()) else {
                    continue;
                };
                let strips_to_local = dp == "refs/heads/*"
                    || dp
                        .strip_prefix("refs/remotes/")
                        .and_then(|rest| rest.strip_suffix("/*"))
                        .is_some_and(|dest_prefix| {
                            !dest_prefix.contains('*')
                                && dest_strips_namespace(remote, dest_prefix, ns)
                        });
                if strips_to_local {
                    locals.insert(local.to_string());
                }
            } else if !sp.contains('*') && !dp.contains('*') && sp == source {
                if let Some(local) = dp.strip_prefix("refs/heads/") {
                    if namespace_stripped_branch(remote_branch, local).is_some() {
                        locals.insert(local.to_string());
                    }
                } else if reference == Some(dp.as_str()) {
                    if let Some(local) = dp.strip_prefix(&remote_tracking_prefix) {
                        if namespace_stripped_branch(remote_branch, local).is_some() {
                            locals.insert(local.to_string());
                        }
                    }
                }
            }
        }
        locals
    }

    /// Any local branch `refs/heads/<name>` that a positive non-excluded
    /// refspec on this remote maps `source` into directly.
    fn direct_head_targets(&self, source: &str) -> BTreeSet<String> {
        let mut targets = BTreeSet::new();
        if self.is_excluded(source) {
            return targets;
        }
        for (sp, dp) in &self.mapped {
            let Some(captured) = glob_capture(sp, source) else {
                continue;
            };
            let dest = dp.replacen('*', captured, 1);
            if let Some(local) = dest.strip_prefix("refs/heads/").filter(|s| !s.is_empty()) {
                targets.insert(local.to_string());
            }
        }
        targets
    }

    /// Every non-excluded namespaced remote source `refs/heads/<ns>/<branch>`
    /// that a namespace-mapping refspec on `remote` maps to `branch`.
    fn sources_namespace_mapped_to_branch(&self, remote: &str, branch: &str) -> BTreeSet<String> {
        let mut sources = BTreeSet::new();
        let exact_head = format!("refs/heads/{branch}");
        let exact_tracking = format!("refs/remotes/{remote}/{branch}");
        for (sp, dp) in &self.mapped {
            if sp.contains('*') && dp.contains('*') {
                let Some(ns) = sp
                    .strip_prefix("refs/heads/")
                    .and_then(|rest| rest.strip_suffix("/*"))
                    .filter(|ns| !ns.is_empty() && !ns.contains('*'))
                else {
                    continue;
                };
                let strips_to_local = dp == "refs/heads/*"
                    || dp
                        .strip_prefix("refs/remotes/")
                        .and_then(|rest| rest.strip_suffix("/*"))
                        .is_some_and(|dest_prefix| {
                            !dest_prefix.contains('*')
                                && dest_strips_namespace(remote, dest_prefix, ns)
                        });
                if strips_to_local {
                    let candidate = format!("refs/heads/{ns}/{branch}");
                    if !self.is_excluded(&candidate) {
                        sources.insert(candidate);
                    }
                }
            } else if !sp.contains('*')
                && !dp.contains('*')
                && (dp == &exact_head || dp == &exact_tracking)
            {
                if let Some(remote_branch) = sp.strip_prefix("refs/heads/") {
                    if namespace_stripped_branch(remote_branch, branch).is_some()
                        && !self.is_excluded(sp)
                    {
                        sources.insert(sp.clone());
                    }
                }
            }
        }
        sources
    }
}

/// Non-empty namespace prefix `<ns>` when `remote_branch == "<ns>/<local_branch>"`.
fn namespace_stripped_branch<'a>(remote_branch: &'a str, local_branch: &str) -> Option<&'a str> {
    if local_branch.is_empty() {
        return None;
    }
    remote_branch
        .strip_suffix(local_branch)?
        .strip_suffix('/')
        .filter(|ns| !ns.is_empty())
}

/// Whether `refs/remotes/<dest_prefix>/*` strips namespace `<ns>` on `remote`
/// (true for `refs/remotes/<remote>/*` or any other non-empty prefix that does
/// not mirror `<ns>` as its own trailing path component).
fn dest_strips_namespace(remote: &str, dest_prefix: &str, ns: &str) -> bool {
    !dest_prefix.is_empty()
        && (dest_prefix == remote
            || (dest_prefix != ns && !dest_prefix.ends_with(&format!("/{ns}"))))
}

/// Every remote's `remote.<name>.fetch` refspecs, to read a remote-tracking
/// ref back to the ref a fetch writes it from.
pub struct FetchMap(BTreeMap<String, RemoteFetch>);

impl FetchMap {
    /// The refspecs the repository's configuration gives its remotes.
    pub fn read(cwd: &Path) -> Result<Self> {
        let entries = config_entries(cwd, r"^remote\..+\.fetch$")?;
        Ok(Self::from_refspecs(entries.iter().filter_map(
            |(key, refspec)| {
                let remote = key.strip_prefix("remote.")?.strip_suffix(".fetch")?;
                Some((remote, refspec.as_str()))
            },
        )))
    }

    /// The refspecs as `(remote, refspec)` pairs. A refspec Git would reject
    /// or that fetches into no ref maps nothing: one with an empty side, more
    /// than one `*` in a side, or a `*` in one side only.
    pub fn from_refspecs<'a>(refspecs: impl IntoIterator<Item = (&'a str, &'a str)>) -> Self {
        let mut remotes: BTreeMap<String, RemoteFetch> = BTreeMap::new();
        for (remote, refspec) in refspecs {
            let fetch = remotes.entry(remote.to_string()).or_default();
            if let Some(pattern) = refspec.strip_prefix('^') {
                if pattern.matches('*').count() <= 1 && !pattern.contains(':') {
                    fetch.excluded.push(pattern.to_string());
                }
                continue;
            }
            let refspec = refspec.strip_prefix('+').unwrap_or(refspec);
            let Some((source, destination)) = refspec.split_once(':') else {
                continue;
            };
            let globs = destination.matches('*').count();
            if !source.is_empty()
                && !destination.is_empty()
                && globs <= 1
                && source.matches('*').count() == globs
            {
                fetch
                    .mapped
                    .push((source.to_string(), destination.to_string()));
            }
        }
        Self(remotes)
    }

    /// The `(remote, source ref)` pairs whose fetch writes `reference`: a
    /// remote's refspec maps the ref through its destination, and no negative
    /// refspec of that remote excludes the source. Several pairs when several
    /// refspecs write the one ref; none when no refspec does, as for a ref
    /// left by an earlier configuration or made by hand.
    pub fn sources(&self, reference: &str) -> Vec<(&str, String)> {
        let mut found = Vec::new();
        for (remote, fetch) in &self.0 {
            for (source, destination) in &fetch.mapped {
                let Some(captured) = glob_capture(destination, reference) else {
                    continue;
                };
                let source = source.replacen('*', captured, 1);
                if !fetch.is_excluded(&source) {
                    found.push((remote.as_str(), source));
                }
            }
        }
        found.sort();
        found.dedup();
        found
    }

    /// Classify whether `reference` (under `refs/remotes/`) is proven by
    /// `remote.<name>.fetch` to belong exclusively to `branch`.
    ///
    /// - `DirectOwn`: every active fetch source writing `reference` is
    ///   `refs/heads/<branch>`.
    /// - `ProvenNamespacedOwn`: `branch` is not in `protected_branches`,
    ///   exactly one `(remote, source)` writes `reference`, `source` is
    ///   `refs/heads/<ns>/<branch>` (non-empty `<ns>`), `remote`'s fetch
    ///   refspecs unambiguously map `source` solely to `branch` (and map no
    ///   other namespaced source to `branch`).
    /// - `Other`: everything else (unproven tracking refs, ambiguous or
    ///   overlapping mappings, unrelated branches, or protected targets),
    ///   carrying all directly and namespace-mapped local branch names so
    ///   target-branch protection still catches them.
    pub fn classify_remote_ref(
        &self,
        reference: &str,
        branch: &str,
        protected_branches: &BTreeSet<String>,
    ) -> RemoteRefOwnership {
        let sources = self.sources(reference);
        if sources.is_empty() {
            return RemoteRefOwnership::Other {
                mapped_branches: BTreeSet::new(),
            };
        }
        let mut mapped_branches = BTreeSet::new();
        for (remote, source) in &sources {
            if let Some(direct) = source.strip_prefix("refs/heads/").filter(|s| !s.is_empty()) {
                mapped_branches.insert(direct.to_string());
            }
            if let Some(fetch) = self.0.get(*remote) {
                mapped_branches.extend(fetch.namespace_mapped_local_branches(
                    remote,
                    source,
                    Some(reference),
                ));
                mapped_branches.extend(fetch.direct_head_targets(source));
            }
        }
        let own_source = format!("refs/heads/{branch}");
        if sources.iter().all(|(_, source)| source == &own_source) {
            return RemoteRefOwnership::DirectOwn;
        }
        if !protected_branches.contains(branch) && sources.len() == 1 {
            let (remote, source) = &sources[0];
            if let Some(remote_branch) = source.strip_prefix("refs/heads/") {
                if namespace_stripped_branch(remote_branch, branch).is_some() {
                    if let Some(fetch) = self.0.get(*remote) {
                        let mut forward_locals =
                            fetch.namespace_mapped_local_branches(remote, source, Some(reference));
                        let direct_heads = fetch.direct_head_targets(source);
                        // Reject when the same source also maps directly to any
                        // local branch other than `branch`.
                        let conflicting_direct_head =
                            direct_heads.iter().any(|local| local != branch);
                        forward_locals.extend(direct_heads);
                        let reverse_sources =
                            fetch.sources_namespace_mapped_to_branch(remote, branch);
                        if !conflicting_direct_head
                            && forward_locals.len() == 1
                            && forward_locals.contains(branch)
                            && reverse_sources.len() == 1
                            && reverse_sources.contains(source)
                        {
                            return RemoteRefOwnership::ProvenNamespacedOwn {
                                remote: (*remote).to_string(),
                                source: source.clone(),
                            };
                        }
                    }
                }
            }
        }
        RemoteRefOwnership::Other { mapped_branches }
    }
}

/// Build a self-contained standard Git bundle (`# v2 git bundle` for sha1,
/// `# v3 git bundle` with `@object-format=sha256` for sha256) advertising
/// `refs` (each `(refname, oid)`) and packing their full Git object closure
/// (commits, trees, blobs, and tags) without writing any refs or objects in
/// `cwd`.
pub fn write_git_bundle(cwd: &Path, refs: &[(String, String)]) -> Result<Vec<u8>> {
    if refs.is_empty() {
        bail!("cannot write an empty Git bundle");
    }
    let object_format = git(cwd, &["rev-parse", "--show-object-format"])?;
    let mut bundle = Vec::new();
    match object_format.as_str() {
        "sha1" => bundle.extend_from_slice(b"# v2 git bundle\n"),
        "sha256" => bundle.extend_from_slice(b"# v3 git bundle\n@object-format=sha256\n"),
        other => bail!("unsupported Git object format {other:?} for Git bundle"),
    }
    let mut ordered: BTreeMap<&str, &str> = BTreeMap::new();
    let mut unique_oids: BTreeSet<&str> = BTreeSet::new();
    for (name, oid) in refs {
        if let Some(existing) = ordered.insert(name.as_str(), oid.as_str()) {
            if existing != oid.as_str() {
                bail!("conflicting OIDs for Git bundle ref {name:?}: {existing} vs {oid}");
            }
        }
        unique_oids.insert(oid.as_str());
    }
    for (name, oid) in &ordered {
        bundle.extend_from_slice(oid.as_bytes());
        bundle.push(b' ');
        bundle.extend_from_slice(name.as_bytes());
        bundle.push(b'\n');
    }
    bundle.push(b'\n');

    let mut rev_input = Vec::new();
    for oid in &unique_oids {
        rev_input.extend_from_slice(oid.as_bytes());
        rev_input.push(b'\n');
    }
    let rev_list_out = run_git_piped(cwd, &["rev-list", "--objects", "--stdin"], rev_input)
        .context("failed to enumerate Git objects for bundle")?;
    let pack = run_git_piped(cwd, &["pack-objects", "--stdout", "--quiet"], rev_list_out)
        .context("failed to pack Git objects for bundle")?;
    bundle.extend_from_slice(&pack);
    Ok(bundle)
}

fn run_git_piped(cwd: &Path, args: &[&str], input: Vec<u8>) -> Result<Vec<u8>> {
    let mut command = git_command_for(cwd);
    command
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let _answers = answers::command_scope(&command);
    let mut child = command
        .counted_spawn()
        .with_context(|| format!("cannot run git {}", args.join(" ")))?;
    let mut stdin = child
        .stdin
        .take()
        .with_context(|| format!("git {} has no stdin", args.join(" ")))?;
    let writer = thread::spawn(move || crate::process_group::write_input(&mut stdin, &input));
    let out = child
        .wait_with_output()
        .with_context(|| format!("git {} failed", args.join(" ")))?;
    writer
        .join()
        .map_err(|_| anyhow::anyhow!("git {} writer thread panicked", args.join(" ")))??;
    if !out.status.success() {
        bail!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(out.stdout)
}

/// What the `*` of a refspec pattern stands for in `name` (empty for a
/// pattern without one), or None where the pattern does not match it.
fn glob_capture<'a>(pattern: &str, name: &'a str) -> Option<&'a str> {
    match pattern.split_once('*') {
        None => (pattern == name).then_some(""),
        Some((head, tail)) => name.strip_prefix(head)?.strip_suffix(tail),
    }
}

/// What a `status` command prints, refused when Git also wrote to its
/// standard error. Git exits 0 past a directory it cannot open or a file it
/// cannot examine, so its listing alone would call a worktree clean with work
/// inside, and its complaint is the only sign.
fn status_text(cwd: &Path, args: &[&str]) -> Result<String> {
    let mut command = git_command_for(cwd);
    command.args(args).env("LC_ALL", "C").current_dir(cwd);
    let out = command_output(&mut command)
        .with_context(|| format!("failed to run git in {}", cwd.display()))?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() || !stderr.trim().is_empty() {
        bail!("git {} failed: {}", args.join(" "), stderr.trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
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

fn worktree_list_porcelain(cwd: &Path) -> Result<String> {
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

pub fn update_ref(cwd: &Path, name: &str, value: &str) -> Result<()> {
    git(cwd, &["update-ref", name, value])?;
    Ok(())
}

/// One ref move: the value the ref is expected to hold, and the one it is to
/// hold instead.
pub struct RefUpdate {
    pub name: String,
    pub old: String,
    pub new: String,
}

/// Move every named ref in one Git transaction: either all of them land or
/// none of them does.
///
/// Each move states the value its ref is expected to hold, so a ref something
/// else moved in the meantime fails the whole transaction rather than being
/// overwritten. Moving refs one at a time instead leaves a repository whose
/// refs sit on two histories whenever anything interrupts the sequence, and
/// no reader can tell which of them is the one that was meant.
pub fn update_refs(cwd: &Path, updates: &[RefUpdate]) -> Result<()> {
    if updates.is_empty() {
        return Ok(());
    }
    let mut input = String::from("start\n");
    for RefUpdate { name, old, new } in updates {
        input.push_str(&format!("update {name} {new} {old}\n"));
    }
    // `prepare` takes the lock on every ref and `commit` releases it, so a
    // failure anywhere in between is a transaction Git rolls back itself.
    input.push_str("prepare\ncommit\n");
    git_piped(cwd, &["update-ref", "--stdin"], input.as_bytes())?;
    Ok(())
}

fn ref_value_uncached(cwd: &Path, name: &str) -> Result<Option<String>> {
    let mut command = git_command_for(cwd);
    command
        .args(["rev-parse", "--verify", "--quiet", name])
        .current_dir(cwd);
    let out = command_output(&mut command)
        .with_context(|| format!("failed to read {name} in {}", cwd.display()))?;
    if !out.status.success() {
        return Ok(None);
    }
    let value = String::from_utf8_lossy(&out.stdout).trim().to_string();
    Ok((!value.is_empty()).then_some(value))
}

/// What a ref holds, or nothing where the repository has no such ref. An
/// annotated tag answers with its tag object, which is what its ref holds.
pub fn ref_value(cwd: &Path, name: &str) -> Result<Option<String>> {
    if is_cwd_sensitive_spec(name.as_bytes()) {
        return ref_value_uncached(cwd, name);
    }
    let oid = is_object_id(name);
    answers::maybe_cached_text(cwd, &["ref_value", name], oid, || {
        if let Some(ObjectInfo::Found { id, .. }) = batch_info(cwd, name.as_bytes()) {
            return Ok((Some(id), true));
        }
        // Dangling refs and nonexistent full OIDs report `missing` from
        // `cat-file` while `rev-parse --verify --quiet` still resolves them.
        let found = ref_value_uncached(cwd, name)?;
        let cache = found.is_some() || !oid;
        Ok((found, cache))
    })
}

pub fn delete_ref(cwd: &Path, name: &str) -> Result<()> {
    git(cwd, &["update-ref", "-d", name])?;
    Ok(())
}

/// Where the pins that hold each patchset's head live.
pub const KEEP_PREFIX: &str = "refs/arc/keep/";

/// One retention ref per patchset: reviewed heads must stay reachable
/// individually, including across branch rewinds.
pub fn retention_ref(change_id: &str, patchset_id: &str) -> String {
    format!("{KEEP_PREFIX}{change_id}/{patchset_id}")
}

pub fn retention_prefix(change_id: &str) -> String {
    format!("{KEEP_PREFIX}{change_id}/")
}

/// The ref that keeps a recorded tree reachable. A tree named only in the
/// ledger is a string; Git does not read JSON, and a garbage collection would
/// take the evidence away while the claim to it remained.
pub fn tree_retention_ref(change_id: &str, event_id: &str) -> String {
    format!("refs/arc/tree/{change_id}/{event_id}")
}

pub fn tree_retention_prefix(change_id: &str) -> String {
    format!("refs/arc/tree/{change_id}/")
}

/// The ref that keeps a synthesized merge reachable while evidence cites it.
///
/// The commit is on no branch, so nothing else holds it; naming it by its own
/// id makes re-evaluating the same merge idempotent rather than accumulating a
/// ref per run.
pub fn merge_retention_ref(change_id: &str, commit: &str) -> String {
    format!("refs/arc/tree/{change_id}/merge-{commit}")
}

/// The ref that keeps a composed landing head reachable while the gate
/// evidence recorded at it is cited. A failed attempt's head is on no branch
/// and in no rewrite map; this pin is all that holds it, and it goes with the
/// change's other tree pins.
pub fn landing_retention_ref(change_id: &str, commit: &str) -> String {
    format!("refs/arc/tree/{change_id}/landing-{commit}")
}

/// The ref that keeps a direct verification's recorded destination commit
/// reachable across target rewinds and Git garbage collection. Named by the
/// commit itself so repeated gate runs at one destination share one pin, and
/// released alongside the change's other verification pins on close when
/// reachable from the integrated commit.
pub fn target_retention_ref(change_id: &str, commit: &str) -> String {
    format!("refs/arc/tree/{change_id}/target-{commit}")
}

/// Where every commit arc holds as evidence of what was read lives.
pub const RETAINED_PREFIX: &str = "refs/arc/retained/";

/// The ref that keeps a commit the ledger cites reachable once a rewrite has
/// replaced it.
///
/// A pin names the commit a change is at now; this names one it was at when
/// something read it. The commit is part of the name, so one subject can hold
/// several and a retry that finds the ref already there has nothing to do.
/// `subject` is the patchset the commit was the head of, or the event that
/// recorded a verdict on it.
pub fn retained_ref(change_id: &str, subject: &str, commit: &str) -> String {
    format!("{RETAINED_PREFIX}{change_id}/{subject}/{commit}")
}

pub fn retained_prefix(change_id: &str) -> String {
    format!("{RETAINED_PREFIX}{change_id}/")
}

/// The object id a ref has when it does not exist, in the width of `like`.
/// A ref transaction created from it creates the ref, and one moving to it
/// deletes the ref.
pub fn absent_oid(like: &str) -> String {
    "0".repeat(like.len())
}

/// Which of these commits no ref reaches. Reflogs are not refs: a commit
/// only a reflog holds is one the next garbage collection takes.
///
/// One walk from every candidate that stops at whatever any ref already
/// reaches, so the cost follows the unreachable part of the history rather
/// than the whole of it. Every candidate has to be a commit this repository
/// holds; [`commits_among`] says which are.
pub fn unreachable_from_refs(cwd: &Path, commits: &[&str]) -> Result<BTreeSet<String>> {
    if commits.is_empty() {
        return Ok(BTreeSet::new());
    }
    let candidates: BTreeSet<&str> = commits.iter().copied().collect();
    // Stdin keeps a long ledger independent of the process argument limit.
    let input = commits
        .iter()
        .map(|commit| format!("{commit}\n"))
        .collect::<String>();
    let out = git_piped(
        cwd,
        &["rev-list", "--stdin", "--not", "--all"],
        input.as_bytes(),
    )?;
    Ok(String::from_utf8(out)?
        .lines()
        .filter(|line| candidates.contains(line))
        .map(str::to_string)
        .collect())
}

/// Every object reachable from a revision.
///
/// One walk answers for every pin at once. A tree recorded as evidence may be
/// any commit's tree in the integrated history, not only the tip's, so
/// comparing against the tip alone would keep pins for trees Git is already
/// holding.
pub fn reachable_objects(cwd: &Path, rev: &str) -> Result<std::collections::HashSet<String>> {
    let listing = git(cwd, &["rev-list", "--objects", rev])?;
    Ok(listing
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .map(str::to_string)
        .collect())
}

/// All refs under a prefix as (refname, object id) pairs.
pub fn list_refs(cwd: &Path, prefix: &str) -> Result<Vec<(String, String)>> {
    let out = git(
        cwd,
        &["for-each-ref", "--format=%(refname) %(objectname)", prefix],
    )?;
    Ok(out
        .lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            Some((it.next()?.to_string(), it.next()?.to_string()))
        })
        .collect())
}

/// Revisions reachable from the included commits but not the excluded tips.
/// Stdin keeps large ref sets independent of the process argument limit.
pub fn rev_list_excluding(
    cwd: &Path,
    included: &[&str],
    excluded: &[&str],
) -> Result<BTreeSet<String>> {
    let mut input = String::new();
    for revision in included {
        input.push_str(&format!("{revision}\n"));
    }
    for revision in excluded {
        input.push_str(&format!("^{revision}\n"));
    }
    let out = git_piped(cwd, &["rev-list", "--stdin"], input.as_bytes())?;
    Ok(String::from_utf8(out)?
        .lines()
        .map(str::to_string)
        .collect())
}

/// Which of these revisions this repository cannot resolve.
///
/// One `cat-file --batch-check` process answers for every revision at once,
/// because a ledger of any age holds thousands and a check that costs a
/// process each stops being run.
pub fn missing_objects<'a>(
    cwd: &Path,
    revisions: impl Iterator<Item = &'a str>,
) -> Result<Vec<String>> {
    Ok(batch_check(cwd, revisions)?
        .into_iter()
        .filter(|(_, answer)| answer.ends_with(" missing") || answer.ends_with(" ambiguous"))
        .map(|(revision, _)| revision)
        .collect())
}

/// Which of these revisions name a commit this repository holds.
pub fn commits_among<'a>(
    cwd: &Path,
    revisions: impl Iterator<Item = &'a str>,
) -> Result<Vec<String>> {
    Ok(batch_check(cwd, revisions)?
        .into_iter()
        .filter(|(_, answer)| answer.ends_with(" commit"))
        .map(|(revision, _)| revision)
        .collect())
}

/// The commit graph reachable from some revisions, read in one pass.
pub struct CommitGraph {
    /// Each revision that names a commit, with that commit's id.
    pub tips: std::collections::HashMap<String, String>,
    /// Each reachable commit's children.
    children: std::collections::HashMap<String, Vec<String>>,
}

impl CommitGraph {
    /// One `cat-file --batch-check` resolves the revisions, and one
    /// `rev-list --parents` lists every commit reachable from those that name
    /// a commit. A revision naming no commit is absent from `tips`.
    pub fn reachable_from<'a>(
        cwd: &Path,
        revisions: impl Iterator<Item = &'a str>,
    ) -> Result<Self> {
        let mut tips = std::collections::HashMap::new();
        for (revision, answer) in batch_check(cwd, revisions)? {
            if let Some((id, "commit")) = answer.split_once(' ') {
                tips.insert(revision, id.to_string());
            }
        }
        let mut children: std::collections::HashMap<String, Vec<String>> =
            std::collections::HashMap::new();
        if !tips.is_empty() {
            let mut query: Vec<&str> = tips.values().map(String::as_str).collect();
            query.sort_unstable();
            query.dedup();
            let input = query.join("\n") + "\n";
            let listed = git_piped(cwd, &["rev-list", "--parents", "--stdin"], input.as_bytes())?;
            for line in String::from_utf8_lossy(&listed).lines() {
                let mut ids = line.split_whitespace();
                let Some(commit) = ids.next() else {
                    continue;
                };
                children.entry(commit.to_string()).or_default();
                for parent in ids {
                    children
                        .entry(parent.to_string())
                        .or_default()
                        .push(commit.to_string());
                }
            }
        }
        Ok(Self { tips, children })
    }

    /// Every commit that has `commit` as an ancestor, `commit` included.
    pub fn descendants(&self, commit: &str) -> std::collections::HashSet<String> {
        let mut seen = std::collections::HashSet::new();
        if !self.children.contains_key(commit) {
            return seen;
        }
        let mut pending = vec![commit.to_string()];
        while let Some(next) = pending.pop() {
            if seen.insert(next.clone()) {
                pending.extend(self.children.get(&next).into_iter().flatten().cloned());
            }
        }
        seen
    }
}

/// Each revision with the `cat-file --batch-check` answer for it, in order.
fn batch_check<'a>(
    cwd: &Path,
    revisions: impl Iterator<Item = &'a str>,
) -> Result<Vec<(String, String)>> {
    batch_check_with(cwd, revisions, false)
}

/// Each revision with the raw `cat-file --batch-check` answer, ignoring Git
/// replacement refs.
fn batch_check_raw<'a>(
    cwd: &Path,
    revisions: impl Iterator<Item = &'a str>,
) -> Result<Vec<(String, String)>> {
    batch_check_with(cwd, revisions, true)
}

fn batch_check_with<'a>(
    cwd: &Path,
    revisions: impl Iterator<Item = &'a str>,
    no_replace_objects: bool,
) -> Result<Vec<(String, String)>> {
    // A revision containing a newline would become two queries and shift every
    // later answer, so those are refused rather than silently misaligned.
    let revisions: Vec<&str> = revisions
        .filter(|revision| !revision.contains(['\n', '\r']))
        .collect();
    if revisions.is_empty() {
        return Ok(Vec::new());
    }
    let query = revisions.join("\n") + "\n";
    // Reporting nothing missing because the probe failed would turn a broken
    // repository into a clean bill of health, so a failed `cat-file` is an
    // error. The query is written while the answers are read: `cat-file`
    // blocks once its answer pipe fills.
    let args: &[&str] = if no_replace_objects {
        &[
            "--no-replace-objects",
            "cat-file",
            "--batch-check=%(objectname) %(objecttype)",
        ]
    } else {
        &["cat-file", "--batch-check=%(objectname) %(objecttype)"]
    };
    let output = git_piped(cwd, args, query.as_bytes())?;
    let answers: Vec<String> = String::from_utf8_lossy(&output)
        .lines()
        .map(str::to_string)
        .collect();
    if answers.len() != revisions.len() {
        anyhow::bail!(
            "git cat-file answered {} of {} revisions; refusing to guess which",
            answers.len(),
            revisions.len()
        );
    }

    // One answer line per query line, in order. A resolvable revision answers
    // with its object; anything else names why it could not be resolved.
    Ok(revisions
        .into_iter()
        .map(str::to_string)
        .zip(answers)
        .collect())
}

pub fn is_ancestor(cwd: &Path, ancestor: &str, descendant: &str) -> Result<bool> {
    if let Some(answer) = listing::is_ancestor(cwd, ancestor, descendant) {
        return Ok(answer);
    }
    let out = git_command_for(cwd)
        .args(["merge-base", "--is-ancestor", ancestor, descendant])
        .current_dir(cwd)
        .counted_output()
        .context("failed to spawn git merge-base")?;
    Ok(out.status.success())
}

/// What Git answers about whether one commit is reachable from another.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ancestry {
    Ancestor,
    NotAncestor,
    /// Git could not answer, with the reason: a commit missing from this
    /// repository, or a walk that failed.
    Unanswered(String),
}

/// Whether `ancestor` is reachable from `descendant`, telling a negative
/// answer apart from one Git could not give.
pub fn ancestry(cwd: &Path, ancestor: &str, descendant: &str) -> Result<Ancestry> {
    for commit in [ancestor, descendant] {
        if !commit_exists(cwd, commit)? {
            return Ok(Ancestry::Unanswered(format!(
                "commit {commit} is not in this repository"
            )));
        }
    }
    if let Some(answer) = listing::is_ancestor(cwd, ancestor, descendant) {
        return Ok(if answer {
            Ancestry::Ancestor
        } else {
            Ancestry::NotAncestor
        });
    }
    let out = git_command_for(cwd)
        .args(["merge-base", "--is-ancestor", ancestor, descendant])
        .current_dir(cwd)
        .counted_output()
        .context("failed to spawn git merge-base")?;
    // `--is-ancestor` exits 1 for "no"; any other failure is an error.
    Ok(match out.status.code() {
        Some(0) => Ancestry::Ancestor,
        Some(1) => Ancestry::NotAncestor,
        _ => Ancestry::Unanswered(format!(
            "git merge-base --is-ancestor {ancestor} {descendant} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )),
    })
}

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
fn replay_with_plumbing(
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
struct ReplayRepository {
    dir: PathBuf,
    objects: PathBuf,
    committer_name: String,
    committer_email: String,
}

fn env_nonempty(var: &str) -> Option<String> {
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

    fn create_in(cwd: &Path, parent: &Path) -> Result<Self> {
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

fn git_config_value(cwd: &Path, key: &str) -> Option<String> {
    git(cwd, &["config", "--get", key])
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn rebase_with_command(cwd: &Path, onto: &str) -> Result<ReplayOutcome> {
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

fn rebase_onto_with_command(cwd: &Path, from: &str, onto: &str) -> Result<ReplayOutcome> {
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

pub fn commit_count(cwd: &Path, base: &str, head: &str) -> Result<usize> {
    git(cwd, &["rev-list", "--count", &format!("{base}..{head}")])?
        .parse()
        .context("git rev-list --count returned a non-numeric commit count")
}

/// The branch checked out in the primary worktree (the main checkout,
/// always first in `git worktree list`). None when it is detached.
pub fn primary_worktree_branch(cwd: &Path) -> Result<Option<String>> {
    let out = worktree_list_porcelain(cwd)?;
    let mut in_first = false;
    for line in out.lines() {
        if line.starts_with("worktree ") {
            if in_first {
                break; // reached the second worktree
            }
            in_first = true;
        } else if let Some(b) = line.strip_prefix("branch refs/heads/") {
            return Ok(Some(b.to_string()));
        }
    }
    Ok(None)
}

pub fn commit_parents(cwd: &Path, rev: &str) -> Result<Vec<String>> {
    let out = git(cwd, &["rev-list", "--parents", "-n", "1", rev])?;
    let mut ids = out.split_whitespace().map(str::to_string);
    ids.next();
    Ok(ids.collect())
}

/// The stable patch id of a single-parent or root commit's own diff, or
/// `None` when the commit changes nothing. A merge has no ordinary patch
/// identity; callers refuse one before asking.
pub fn patch_id(cwd: &Path, commit: &str) -> Result<Option<String>> {
    let diff = git_bytes(
        cwd,
        &[
            "diff-tree",
            "--patch",
            "--root",
            "--no-commit-id",
            "--no-color",
            "--no-ext-diff",
            "--no-renames",
            "--full-index",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            commit,
        ],
    )?;
    if diff.is_empty() {
        return Ok(None);
    }
    let out = git_piped(cwd, &["patch-id", "--stable"], &diff)?;
    Ok(String::from_utf8(out)?
        .split_whitespace()
        .next()
        .map(str::to_string))
}

/// One entry from `git diff-tree --raw --no-renames --no-abbrev -r -z`,
/// preserving raw path bytes so non-UTF-8 Git pathnames are never dropped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawTreeDiffEntry {
    pub old_mode: String,
    pub new_mode: String,
    pub old_oid: String,
    pub new_oid: String,
    pub path: Vec<u8>,
}

fn parse_raw_tree_diff(raw: &[u8]) -> Result<Vec<RawTreeDiffEntry>> {
    let mut parts = raw.split(|&b| b == 0);
    let mut entries = Vec::new();
    while let Some(header) = parts.next() {
        if header.is_empty() {
            continue;
        }
        let header_str = std::str::from_utf8(header)
            .context("invalid UTF-8 in git diff-tree --raw metadata header")?;
        let rest = header_str
            .strip_prefix(':')
            .with_context(|| format!("unexpected git diff-tree --raw header: {header_str}"))?;
        let mut fields = rest.split_whitespace();
        let (Some(old_mode), Some(new_mode), Some(old_oid), Some(new_oid), Some(_status)) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        ) else {
            bail!("incomplete git diff-tree --raw header: {header_str}");
        };
        let path = parts
            .next()
            .filter(|slice| !slice.is_empty())
            .with_context(|| {
                format!("missing path after git diff-tree --raw header: {header_str}")
            })?;
        entries.push(RawTreeDiffEntry {
            old_mode: old_mode.to_string(),
            new_mode: new_mode.to_string(),
            old_oid: old_oid.to_string(),
            new_oid: new_oid.to_string(),
            path: path.to_vec(),
        });
    }
    Ok(entries)
}

/// Raw tree entries changed by `commit` relative to its first parent (or the
/// empty tree for a root commit), preserving non-UTF-8 path bytes.
pub fn commit_raw_tree_diff(cwd: &Path, commit: &str) -> Result<Vec<RawTreeDiffEntry>> {
    let raw = git_bytes(
        cwd,
        &[
            "diff-tree",
            "--raw",
            "--root",
            "--no-commit-id",
            "--no-renames",
            "--no-abbrev",
            "-r",
            "-z",
            "-m",
            "--first-parent",
            commit,
        ],
    )?;
    parse_raw_tree_diff(&raw)
}

/// Raw tree entries differing between `left` and `right`, preserving non-UTF-8
/// path bytes.
pub fn raw_tree_diff_between(cwd: &Path, left: &str, right: &str) -> Result<Vec<RawTreeDiffEntry>> {
    let raw = git_bytes(
        cwd,
        &[
            "diff-tree",
            "--raw",
            "--no-commit-id",
            "--no-renames",
            "--no-abbrev",
            "-r",
            "-z",
            left,
            right,
        ],
    )?;
    parse_raw_tree_diff(&raw)
}

/// Derived diff footprint (`files`, `insertions`, `deletions`, and sorted
/// repo-relative UTF-8 lossy `paths`) of a patchset's own diff
/// (`merge_base(base, head)..head`) via `git diff --numstat --no-renames`.
pub fn patchset_footprint(
    cwd: &Path,
    base: &str,
    head: &str,
) -> Result<crate::model::PatchsetFootprint> {
    let mb = merge_base(cwd, base, head)?;
    diff_footprint_between(cwd, &mb, head)
}

/// Derived diff footprint between two commits or trees via
/// `git diff -z --numstat --no-renames`.
pub fn diff_footprint_between(
    cwd: &Path,
    left: &str,
    right: &str,
) -> Result<crate::model::PatchsetFootprint> {
    let raw = git_bytes(
        cwd,
        &[
            "-c",
            "diff.relative=false",
            "diff",
            "-z",
            "--numstat",
            "--no-renames",
            left,
            right,
        ],
    )?;
    parse_numstat_z(&raw)
}

fn parse_numstat_z(raw: &[u8]) -> Result<crate::model::PatchsetFootprint> {
    let mut insertions: u64 = 0;
    let mut deletions: u64 = 0;
    let mut paths = BTreeSet::new();
    for record in raw.split(|&byte| byte == 0) {
        if record.is_empty() {
            continue;
        }
        let mut fields = record.splitn(3, |&byte| byte == b'\t');
        let (Some(added), Some(deleted), Some(path)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if let Ok(count) = std::str::from_utf8(added)
            .ok()
            .and_then(|text| text.parse::<u64>().ok())
            .ok_or(())
        {
            insertions = insertions.saturating_add(count);
        }
        if let Ok(count) = std::str::from_utf8(deleted)
            .ok()
            .and_then(|text| text.parse::<u64>().ok())
            .ok_or(())
        {
            deletions = deletions.saturating_add(count);
        }
        paths.insert(String::from_utf8_lossy(path).into_owned());
    }
    let paths: Vec<String> = paths.into_iter().collect();
    Ok(crate::model::PatchsetFootprint {
        files: paths.len(),
        insertions,
        deletions,
        paths,
    })
}

/// Equal old and new entries on every changed path prove an identical edit,
/// including modes, deletions, binary content and submodule identities.
pub(crate) fn identical_change_diff(
    cwd: &Path,
    old_base: &str,
    old_head: &str,
    new_base: &str,
    new_head: &str,
) -> Result<bool> {
    let original = raw_tree_diff_between(cwd, old_base, old_head)?;
    Ok(!original.is_empty() && original == raw_tree_diff_between(cwd, new_base, new_head)?)
}

/// A fallback may run Git hooks and user configuration. Match each
/// straight-line commit as well as the aggregate edit before using its
/// result to carry an approval.
pub(crate) fn identical_fallback_replay(
    cwd: &Path,
    old_base: &str,
    old_head: &str,
    new_base: &str,
    new_head: &str,
) -> Result<bool> {
    let old = range_commits_with_parents(cwd, old_base, old_head)?;
    let new = range_commits_with_parents(cwd, new_base, new_head)?;
    if old.is_empty() || old.len() != new.len() {
        return Ok(false);
    }
    let mut old_parent = old_base;
    let mut new_parent = new_base;
    for ((before, before_parents), (after, after_parents)) in old.iter().zip(&new) {
        if before_parents.len() != 1
            || before_parents[0] != old_parent
            || after_parents.len() != 1
            || after_parents[0] != new_parent
            || !identical_change_diff(cwd, old_parent, before, new_parent, after)?
        {
            return Ok(false);
        }
        old_parent = before;
        new_parent = after;
    }
    Ok(old_parent == old_head && new_parent == new_head)
}

/// Zero-context unified diff bytes between two Git blob object ids, pinned
/// against user diff configuration so hunk boundaries are deterministic.
pub fn diff_blobs_u0(cwd: &Path, left_oid: &str, right_oid: &str) -> Result<Vec<u8>> {
    git_bytes(
        cwd,
        &[
            "-c",
            "diff.interHunkContext=0",
            "-c",
            "diff.algorithm=myers",
            "-c",
            "diff.renames=false",
            "-c",
            "core.autocrlf=false",
            "diff",
            "-U0",
            "--inter-hunk-context=0",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            left_oid,
            right_oid,
        ],
    )
}

/// Raw bytes of a Git blob object id.
pub fn read_blob(cwd: &Path, oid: &str) -> Result<Vec<u8>> {
    git_bytes(cwd, &["cat-file", "blob", oid])
}

/// Commits in `from..to` in reverse topological order, each paired with its
/// parent commit ids.
pub fn range_commits_with_parents(
    cwd: &Path,
    from: &str,
    to: &str,
) -> Result<Vec<(String, Vec<String>)>> {
    let range = format!("{from}..{to}");
    let out = git(
        cwd,
        &["rev-list", "--topo-order", "--reverse", "--parents", &range],
    )?;
    let mut commits = Vec::new();
    for line in out.lines() {
        let mut parts = line.split_whitespace();
        let Some(commit) = parts.next() else {
            continue;
        };
        let parents = parts.map(str::to_string).collect();
        commits.push((commit.to_string(), parents));
    }
    Ok(commits)
}

/// The stable patch id of the combined diff from `base` to `head`, or `None`
/// when both commits carry the same tree.
pub fn range_patch_id(cwd: &Path, base: &str, head: &str) -> Result<Option<String>> {
    let diff = git_bytes(
        cwd,
        &[
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-renames",
            "--full-index",
            base,
            head,
        ],
    )?;
    let out = git_piped(cwd, &["patch-id", "--stable"], &diff)?;
    Ok(String::from_utf8(out)?
        .split_whitespace()
        .next()
        .map(str::to_string))
}

/// Every commit in `base..head`, parents before children.
pub fn range_commits(cwd: &Path, base: &str, head: &str) -> Result<Vec<String>> {
    let out = git(
        cwd,
        &[
            "rev-list",
            "--topo-order",
            "--reverse",
            &format!("{base}..{head}"),
        ],
    )?;
    Ok(out.lines().map(str::to_string).collect())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitIdentity {
    pub author_name: String,
    pub author_email: String,
    pub committer_name: String,
    pub committer_email: String,
}

pub fn commit_identity(cwd: &Path, rev: &str) -> Result<CommitIdentity> {
    let out = git(
        cwd,
        &["show", "-s", "--format=%an%x00%ae%x00%cn%x00%ce", rev],
    )?;
    parse_commit_identity(&out)
}

/// A single-parent tip's numstat is the entire patchset footprint exactly
/// when Git names the chosen base as that parent. Keep Git's own identity
/// rendering and decline the combined answer on any other framing or graph.
pub(crate) fn single_commit_snapshot(
    cwd: &Path,
    base: &str,
    head: &str,
) -> Option<(CommitIdentity, crate::model::PatchsetFootprint)> {
    if !sole_parent_is(cwd, base, head) {
        return None;
    }
    let output = git_bytes(
        cwd,
        &[
            "-c",
            "diff.relative=false",
            "show",
            "-z",
            "--numstat",
            "--no-renames",
            "--format=%P%x00%an%x00%ae%x00%cn%x00%ce",
            head,
        ],
    )
    .ok()?;
    let mut fields = output.splitn(6, |byte| *byte == 0);
    if fields.next()? != base.as_bytes() {
        return None;
    }
    let stat = fields.nth(4)?;
    let end = output.len() - stat.len() - 1;
    let identity = String::from_utf8_lossy(&output[base.len() + 1..end]);
    let identity = parse_commit_identity(identity.trim_end()).ok()?;
    let stat = if stat.is_empty() {
        stat
    } else {
        stat.strip_prefix(b"\n")?
    };
    Some((identity, parse_numstat_z(stat).ok()?))
}

fn parse_commit_identity(out: &str) -> Result<CommitIdentity> {
    let mut fields = out.split('\0');
    let identity = CommitIdentity {
        author_name: fields
            .next()
            .context("git omitted author name")?
            .to_string(),
        author_email: fields
            .next()
            .context("git omitted author email")?
            .to_string(),
        committer_name: fields
            .next()
            .context("git omitted committer name")?
            .to_string(),
        committer_email: fields
            .next()
            .context("git omitted committer email")?
            .to_string(),
    };
    if fields.next().is_some() {
        bail!("git returned unexpected commit identity fields");
    }
    Ok(identity)
}

/// The tree a revision names, or nothing when the object store holds no such
/// tree. A commit answers with its tree.
pub fn resolve_tree(cwd: &Path, rev: &str) -> Result<Option<String>> {
    if rev.is_empty() || rev.starts_with('-') {
        return Ok(None);
    }
    let spec = format!("{rev}^{{tree}}");
    if is_cwd_sensitive_spec(rev.as_bytes()) {
        return ref_value_uncached(cwd, &spec);
    }
    answers::maybe_cached_text(cwd, &["resolve_tree", rev], is_object_id(rev), || {
        if let Some(info) = batch_info(cwd, spec.as_bytes()) {
            match info {
                ObjectInfo::Found { id, kind } if kind == "tree" => return Ok((Some(id), true)),
                ObjectInfo::Found { .. } | ObjectInfo::Missing => return Ok((None, false)),
                ObjectInfo::Ambiguous => {}
            }
        }
        let found = ref_value_uncached(cwd, &spec)?;
        let cache = found.is_some();
        Ok((found, cache))
    })
}

/// The raw type of a held object; missing objects remain absent claims.
pub fn object_type(cwd: &Path, oid: &str) -> Result<Option<String>> {
    if is_cwd_sensitive_spec(oid.as_bytes()) {
        let answers = batch_check(cwd, std::iter::once(oid))?;
        let answer = &answers.first().context("invalid object query")?.1;
        let kind = answer
            .rsplit_once(' ')
            .context("git returned no object type")?
            .1;
        return Ok((kind != "missing" && kind != "ambiguous").then(|| kind.to_string()));
    }
    answers::maybe_cached_text(cwd, &["object_type", oid], is_object_id(oid), || {
        if let Some(info) = batch_info(cwd, oid.as_bytes()) {
            return Ok(match info {
                ObjectInfo::Found { kind, .. } => (Some(kind), true),
                ObjectInfo::Missing | ObjectInfo::Ambiguous => (None, false),
            });
        }
        let answers = batch_check(cwd, std::iter::once(oid))?;
        let answer = &answers.first().context("invalid object query")?.1;
        let kind = answer
            .rsplit_once(' ')
            .context("git returned no object type")?
            .1;
        let found = (kind != "missing" && kind != "ambiguous").then(|| kind.to_string());
        let cache = found.is_some();
        Ok((found, cache))
    })
}

/// Whether a claimed object ID is spelled as a full ID: 40 or 64 lowercase hex
/// digits. Abbreviations, uppercase spellings and revision expressions name no
/// object by themselves.
pub fn is_full_object_id(oid: &str) -> bool {
    matches!(oid.len(), 40 | 64) && oid.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

/// Whether a claimed full ID is, here, the raw commit it names. A held tag or
/// blob is not one, and an object this repository lacks stays a claim.
pub fn held_commit(cwd: &Path, oid: &str) -> Result<bool> {
    if !is_full_object_id(oid) {
        return Ok(false);
    }
    Ok(object_type(cwd, oid)?.as_deref() == Some("commit"))
}

pub fn commit_exists(cwd: &Path, oid: &str) -> Result<bool> {
    if is_cwd_sensitive_spec(oid.as_bytes()) {
        let object = format!("{oid}^{{commit}}");
        let out = git_command_for(cwd)
            .args(["cat-file", "-e", "--", &object])
            .current_dir(cwd)
            .counted_output()
            .context("failed to spawn git cat-file")?;
        return Ok(out.status.success());
    }
    let answer =
        answers::maybe_cached_text(cwd, &["commit_exists", oid], is_object_id(oid), || {
            let object = format!("{oid}^{{commit}}");
            if let Some(info) = batch_info(cwd, object.as_bytes()) {
                return Ok(match info {
                    ObjectInfo::Found { kind, .. } if kind == "commit" => {
                        (Some("1".to_string()), true)
                    }
                    ObjectInfo::Found { .. } | ObjectInfo::Missing | ObjectInfo::Ambiguous => {
                        (None, false)
                    }
                });
            }
            let out = git_command_for(cwd)
                .args(["cat-file", "-e", "--", &object])
                .current_dir(cwd)
                .counted_output()
                .context("failed to spawn git cat-file")?;
            Ok(if out.status.success() {
                (Some("1".to_string()), true)
            } else {
                (None, false)
            })
        })?;
    Ok(answer.is_some())
}

pub fn commit_tree_unsigned(
    cwd: &Path,
    tree: &str,
    parents: &[&str],
    message: &str,
) -> Result<String> {
    let mut args = vec![
        "-c",
        "commit.gpgsign=false",
        "commit-tree",
        "--no-gpg-sign",
        tree,
    ];
    for parent in parents {
        args.extend(["-p", parent]);
    }
    args.extend(["-m", message]);
    git(cwd, &args)
}

/// Metadata returned by `cat-file --batch-command -Z` for `info <name>`.
#[derive(Clone, Debug, PartialEq, Eq)]
enum ObjectInfo {
    Found { id: String, kind: String },
    Missing,
    Ambiguous,
}

/// An object returned by `cat-file --batch-command -Z` for `contents <name>`.
#[derive(Clone)]
enum Object {
    Found { kind: String, bytes: Vec<u8> },
    Submodule,
    Missing,
}

/// One `cat-file --batch-command -Z` kept open per resolved administrative Git
/// directory, serving metadata (`info`) and content (`contents`) queries over
/// NUL-delimited framing so paths with whitespace, newlines, or non-UTF-8 bytes
/// stay unambiguous. Dropping the reader always closes its pipes and reaps the
/// child process.
struct ObjectReader {
    child: std::process::Child,
    stdin: Option<std::process::ChildStdin>,
    stdout: Option<std::io::BufReader<std::process::ChildStdout>>,
}

impl Drop for ObjectReader {
    fn drop(&mut self) {
        self.stdin.take();
        self.stdout.take();
        let _ = self.child.wait();
    }
}

impl ObjectReader {
    fn spawn(cwd: &Path) -> Option<Self> {
        let mut child = git_command_for(cwd)
            .args(["cat-file", "--batch-command", "-Z"])
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .counted_spawn()
            .ok()?;
        let stdin = child.stdin.take()?;
        let stdout = std::io::BufReader::new(child.stdout.take()?);
        Some(Self {
            child,
            stdin: Some(stdin),
            stdout: Some(stdout),
        })
    }

    fn write_command(&mut self, verb: &[u8], name: &[u8]) -> Option<()> {
        if name.is_empty() || name.contains(&b'\0') {
            return None;
        }
        let mut command = Vec::with_capacity(verb.len() + 1 + name.len() + 1);
        command.extend_from_slice(verb);
        command.push(b' ');
        command.extend_from_slice(name);
        command.push(b'\0');
        crate::process_group::write_input(self.stdin.as_mut()?, &command).ok()
    }

    fn read_header(&mut self) -> Option<Vec<u8>> {
        use std::io::BufRead;
        let mut header = Vec::new();
        let read = self.stdout.as_mut()?.read_until(b'\0', &mut header).ok()?;
        if read == 0 || header.pop() != Some(b'\0') {
            return None;
        }
        Some(header)
    }

    /// Resolve object metadata without transferring body bytes.
    fn info(&mut self, name: &[u8]) -> Option<ObjectInfo> {
        self.write_command(b"info", name)?;
        let header = self.read_header()?;
        if header.strip_suffix(b" missing") == Some(name) {
            return Some(ObjectInfo::Missing);
        }
        if header.strip_suffix(b" ambiguous") == Some(name) {
            return Some(ObjectInfo::Ambiguous);
        }
        let header = std::str::from_utf8(&header).ok()?;
        let mut fields = header.split(' ');
        match (fields.next(), fields.next(), fields.next(), fields.next()) {
            (Some(id), Some("submodule"), None, None) => Some(ObjectInfo::Found {
                id: id.to_string(),
                kind: "submodule".to_string(),
            }),
            (Some(id), Some(kind), Some(size), None) if size.parse::<usize>().is_ok() => {
                Some(ObjectInfo::Found {
                    id: id.to_string(),
                    kind: kind.to_string(),
                })
            }
            _ => None,
        }
    }

    /// Read object metadata and raw bytes, or `Missing`, or `None` on any
    /// answer the caller should ask Git directly to diagnose (such as an
    /// ambiguous abbreviation).
    fn contents(&mut self, name: &[u8]) -> Option<Object> {
        self.write_command(b"contents", name)?;
        let header = self.read_header()?;
        if header.strip_suffix(b" missing") == Some(name) {
            return Some(Object::Missing);
        }
        let header = std::str::from_utf8(&header).ok()?;
        let mut fields = header.split(' ');
        match (fields.next(), fields.next(), fields.next(), fields.next()) {
            (Some(_id), Some("submodule"), None, None) => Some(Object::Submodule),
            (Some(_id), Some(kind), Some(size), None) => {
                let size: usize = size.parse().ok()?;
                let mut bytes = vec![0; size + 1];
                self.stdout.as_mut()?.read_exact(&mut bytes).ok()?;
                bytes.pop().filter(|end| *end == b'\0')?;
                Some(Object::Found {
                    kind: kind.to_string(),
                    bytes,
                })
            }
            _ => None,
        }
    }
}

/// One object stream for a bounded tree comparison.
pub(crate) struct BlobReader(ObjectReader);

impl BlobReader {
    pub fn new(cwd: &Path) -> Result<Self> {
        Ok(Self(
            ObjectReader::spawn(cwd).context("cannot start budget blob reader")?,
        ))
    }

    pub fn read(&mut self, oid: &str) -> Result<Vec<u8>> {
        match self.0.contents(oid.as_bytes()) {
            Some(Object::Found { kind, bytes }) if kind == "blob" => Ok(bytes),
            _ => bail!("budget blob unavailable: {oid}"),
        }
    }
}

/// Whether a Git revision/path specification depends on the caller's working
/// subdirectory (`<rev>:./...`, `<rev>:../...`, `:./...`, `:../...`, `<rev>:.`,
/// `<rev>:..`). Such specs cannot share a repository-wide cache or an
/// admin-keyed batch reader started in another directory.
fn is_cwd_sensitive_spec(spec: &[u8]) -> bool {
    spec.iter()
        .enumerate()
        .any(|(index, byte)| *byte == b':' && is_cwd_sensitive_path_bytes(&spec[index + 1..]))
}

/// Per-admin reader slot state. Marking a slot `retired` under its lock when
/// `close_object_readers` drains the map prevents a concurrent caller that
/// cloned the slot earlier from spawning a detached reader after invalidation.
#[derive(Default)]
struct ReaderSlotState {
    reader: Option<ObjectReader>,
    retired: bool,
}

/// Each administrative Git directory's reader behind its own lock: primary
/// checkouts and their `.git` directory share one reader while linked worktrees
/// and nested repositories stay isolated.
type ObjectReaderSlot = std::sync::Arc<std::sync::Mutex<ReaderSlotState>>;
static OBJECT_READERS: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<PathBuf, ObjectReaderSlot>>,
> = std::sync::OnceLock::new();

fn with_object_reader<T>(
    cwd: &Path,
    query: impl FnOnce(&mut ObjectReader) -> Option<T>,
) -> Option<T> {
    query_object_reader(cwd, true, query)
}

/// A speculative question can use an open stream without launching an
/// extra process when its answer would still need an independent Git walk.
fn query_object_reader<T>(
    cwd: &Path,
    start: bool,
    query: impl FnOnce(&mut ObjectReader) -> Option<T>,
) -> Option<T> {
    // Bounded reads use the runner that kills and reaps a timed-out process group.
    if COMMAND_DEADLINE.get().is_some() || !answers::reads_are_stable() {
        return None;
    }
    let repository = answers::repository(cwd)?;
    let slot = {
        let mut readers = OBJECT_READERS
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match readers.get(&repository.admin) {
            Some(slot) => std::sync::Arc::clone(slot),
            None if !start => return None,
            None => std::sync::Arc::clone(readers.entry(repository.admin).or_default()),
        }
    };
    let mut state = slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if state.retired || !answers::reads_are_stable() {
        return None;
    }
    if start && state.reader.is_none() {
        state.reader = Some(ObjectReader::spawn(cwd)?);
    }
    let answer = query(state.reader.as_mut()?);
    if answer.is_none() {
        state.reader.take();
    }
    answer
}

fn batch_info(cwd: &Path, name: &[u8]) -> Option<ObjectInfo> {
    if is_cwd_sensitive_spec(name) {
        return None;
    }
    with_object_reader(cwd, |reader| reader.info(name))
}

fn batch_contents(cwd: &Path, name: &[u8]) -> Option<Object> {
    if is_cwd_sensitive_spec(name) {
        return None;
    }
    with_object_reader(cwd, |reader| reader.contents(name))
}

/// The paths `git diff --name-only <base>...<head>` lists for each range,
/// keyed by the range. One `cat-file --batch-check` resolves every revision,
/// one `rev-list --parents` reads the history the heads reach, and one
/// `diff-tree --stdin` diffs every range whose base its head reaches, where
/// the merge base is the base itself. Any other range is diffed on its own.
/// A range Git cannot diff is absent.
pub fn changed_paths_of(
    cwd: &Path,
    ranges: &[(String, String)],
) -> std::collections::HashMap<(String, String), Vec<String>> {
    if !crate::store::shares_reads() || !answers::reads_are_stable() {
        return read_changed_paths_of(cwd, ranges);
    }
    let held = RANGE_PATHS.get_or_init(Default::default);
    let mut answers = std::collections::HashMap::new();
    let mut unread = Vec::new();
    {
        let held = held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for range in ranges {
            match held.get(&(cwd.to_path_buf(), range.clone())) {
                Some(paths) => {
                    answers.insert(range.clone(), paths.clone());
                }
                None => unread.push(range.clone()),
            }
        }
    }
    if unread.is_empty() {
        return answers;
    }
    let read = read_changed_paths_of(cwd, &unread);
    held.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .extend(
            read.iter()
                .filter(|((base, head), _)| is_object_id(base) && is_object_id(head))
                .map(|(range, paths)| ((cwd.to_path_buf(), range.clone()), paths.clone())),
        );
    answers.extend(read);
    answers
}

/// Whether `name` is a full object ID, which names one object forever,
/// unlike a branch or an abbreviation.
fn is_object_id(name: &str) -> bool {
    matches!(name.len(), 40 | 64) && name.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// What `changed_paths_of` answered for each checkout and range of two full
/// object IDs while the process shares its reads. Git writes preserve these
/// answers; project commands and explicit refreshes discard them and their
/// object streams because replacement refs can alter a full revision's view.
static RANGE_PATHS: std::sync::OnceLock<std::sync::Mutex<RangePaths>> = std::sync::OnceLock::new();

/// The paths each range touches, by the directory it was read in.
type RangePaths = std::collections::HashMap<(PathBuf, (String, String)), Vec<String>>;

/// Forget every answer held from Git that a moved branch or a changed
/// worktree alters: objects, command output, merge and ancestry answers, and
/// worktree cleanliness. For a reader that stays up while the repositories
/// move.
pub(crate) fn forget_answers() {
    answers::forget();
    forget_shared_answers();
    forget_object_history();
}

fn forget_object_history() {
    if let Some(paths) = RANGE_PATHS.get() {
        paths
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }
    close_object_readers();
}

fn forget_shared_answers() {
    listing::forget();
    close_object_readers();
}

/// End every `cat-file --batch` reader the process keeps, and reap each, so
/// a reader that stays up holds no Git process between its reads. The next
/// lookup in a checkout starts its reader again.
pub(crate) fn close_object_readers() {
    let Some(readers) = OBJECT_READERS.get() else {
        return;
    };
    let slots: Vec<ObjectReaderSlot> = readers
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .drain()
        .map(|(_, slot)| slot)
        .collect();
    for slot in slots {
        let mut state = slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.retired = true;
        state.reader.take();
    }
}

fn read_changed_paths_of(
    cwd: &Path,
    ranges: &[(String, String)],
) -> std::collections::HashMap<(String, String), Vec<String>> {
    let mut answers = std::collections::HashMap::new();
    let mut alone: Vec<&(String, String)> = Vec::new();
    let mut batched: Vec<(&(String, String), String, String)> = Vec::new();
    let names: BTreeSet<String> = ranges
        .iter()
        .flat_map(|(base, head)| {
            [
                format!("{base}^{{commit}}"),
                format!("{head}^{{commit}}"),
                format!("{base}^{{tree}}"),
                format!("{head}^{{tree}}"),
            ]
        })
        .collect();
    let resolved: std::collections::HashMap<String, String> =
        batch_check(cwd, names.iter().map(String::as_str))
            .unwrap_or_default()
            .into_iter()
            .filter_map(|(name, answer)| {
                let (id, kind) = answer.split_once(' ')?;
                matches!(kind, "commit" | "tree").then(|| (name, id.to_string()))
            })
            .collect();
    let commit = |rev: &str| resolved.get(&format!("{rev}^{{commit}}"));
    let tree = |rev: &str| resolved.get(&format!("{rev}^{{tree}}"));
    let heads: BTreeSet<&String> = ranges.iter().filter_map(|(_, head)| commit(head)).collect();
    // With a common base, no ancestor of it can prove a path back to it.
    // Keep the boundary edges but avoid retaining the entire older history.
    let boundary = ranges
        .first()
        .and_then(|(base, _)| commit(base))
        .filter(|base| ranges.iter().all(|(other, _)| commit(other) == Some(*base)));
    let parents = parent_map(
        cwd,
        heads.into_iter().map(String::as_str),
        boundary.map(String::as_str),
    );
    for range in ranges {
        let (base, head) = range;
        match (commit(base), commit(head), tree(base), tree(head), &parents) {
            (Some(base_id), Some(head_id), Some(base_tree), Some(head_tree), Some(parents))
                if reaches(parents, head_id, base_id) =>
            {
                batched.push((range, base_tree.clone(), head_tree.clone()));
            }
            _ => alone.push(range),
        }
    }
    if !batched.is_empty() {
        let input: String = batched
            .iter()
            .map(|(_, base, head)| format!("{base} {head}\n"))
            .collect();
        let output = rename_detection(cwd).and_then(|renames| {
            let args = ["diff-tree", "--stdin", "-r", "--name-only", renames];
            git_piped(cwd, &args, input.as_bytes()).ok()
        });
        if let Some(output) = output {
            let text = String::from_utf8_lossy(&output);
            let headers: std::collections::HashSet<String> = batched
                .iter()
                .map(|(_, base, head)| format!("{base} {head}"))
                .collect();
            let mut lines = text.lines().peekable();
            let mut parsed = Vec::new();
            for (range, base, head) in &batched {
                let header = format!("{base} {head}");
                if lines.next_if(|line| *line == header).is_none() {
                    break;
                }
                let mut paths = Vec::new();
                while let Some(line) = lines.next_if(|line| !headers.contains(*line)) {
                    let line = line.trim();
                    if !line.is_empty() {
                        paths.push(line.to_string());
                    }
                }
                parsed.push(((*range).clone(), paths));
            }
            // A filename can have the exact spelling of a tree-pair
            // header. Accept only an unambiguous, complete sequence.
            if parsed.len() == batched.len() && lines.next().is_none() {
                answers.extend(parsed);
            }
        }
        alone.extend(
            batched
                .iter()
                .map(|(range, _, _)| *range)
                .filter(|range| !answers.contains_key(*range)),
        );
    }
    for range in alone {
        if let Ok(paths) = changed_paths(cwd, &range.0, &range.1) {
            answers.insert(range.clone(), paths);
        }
    }
    answers
}

/// The rename detection `git diff` applies by default, as `diff.renames`
/// sets it, for a plumbing diff that applies none of its own. Unknown
/// settings require the individual command, which may reject them.
fn rename_detection(cwd: &Path) -> Option<&'static str> {
    let setting = answers::optional_text(cwd, &["diff_renames"], true, || {
        Ok(git(
            cwd,
            &["config", "--default", "true", "--get", "diff.renames"],
        )
        .ok())
    })
    .ok()??;
    match setting.to_ascii_lowercase().as_str() {
        "false" | "no" | "off" | "0" => Some("--no-renames"),
        "true" | "yes" | "on" | "1" => Some("-M"),
        "copy" | "copies" => Some("-C"),
        _ => None,
    }
}

/// Each commit the `heads` reach, with its parents, from one
/// `rev-list --parents`; `None` when Git could not list them.
fn parent_map<'a>(
    cwd: &Path,
    heads: impl Iterator<Item = &'a str>,
    boundary: Option<&str>,
) -> Option<std::collections::HashMap<String, Vec<String>>> {
    let mut input: String = heads.map(|head| format!("{head}\n")).collect();
    if input.is_empty() {
        return Some(Default::default());
    }
    if let Some(base) = boundary {
        input.push_str(&format!("^{base}\n"));
    }
    let listed = git_piped(cwd, &["rev-list", "--parents", "--stdin"], input.as_bytes()).ok()?;
    Some(
        String::from_utf8_lossy(&listed)
            .lines()
            .filter_map(|line| {
                let mut ids = line.split_whitespace().map(str::to_string);
                Some((ids.next()?, ids.collect()))
            })
            .collect(),
    )
}

/// Whether `ancestor` is `from` or reachable from it through `parents`.
fn reaches(
    parents: &std::collections::HashMap<String, Vec<String>>,
    from: &str,
    ancestor: &str,
) -> bool {
    let mut seen = std::collections::HashSet::new();
    let mut pending = vec![from];
    while let Some(commit) = pending.pop() {
        if commit == ancestor {
            return true;
        }
        if seen.insert(commit) {
            pending.extend(
                parents
                    .get(commit)
                    .into_iter()
                    .flatten()
                    .map(String::as_str),
            );
        }
    }
    false
}

/// Run the calling test in a child harness. Only that process may enable
/// sharing, which lasts for the lifetime of the process.
#[cfg(test)]
fn shared_read_child() -> bool {
    const CHILD: &str = "ARC_TEST_CHILD_SHARED_READS";
    if crate::harness_entry::in_child_mode(CHILD) {
        crate::store::share_reads();
        return true;
    }
    let (switch, token) = crate::harness_entry::child_switch(CHILD);
    let test = std::thread::current();
    let output = crate::child_command::command(std::env::current_exe().unwrap())
        .env(switch, token)
        .args(["--exact", test.name().unwrap(), "--nocapture"])
        .output()
        .unwrap();
    assert!(
        output.status.success()
            && String::from_utf8_lossy(&output.stdout).contains("1 passed; 0 failed; 0 ignored"),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A repository holding one commit, with the machine's own configuration
    /// out of scope.
    fn fixture(tmp: &tempfile::TempDir, config: &[&str]) -> PathBuf {
        let root = tmp.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        let mut setup: Vec<Vec<&str>> = vec![
            vec!["init", "-b", "master"],
            vec!["config", "user.name", "Tester"],
            vec!["config", "user.email", "tester@example.invalid"],
            vec!["config", "commit.gpgsign", "false"],
        ];
        if !config.is_empty() {
            let mut line = vec!["config"];
            line.extend_from_slice(config);
            setup.push(line);
        }
        for args in setup {
            git(&root, &args).unwrap();
        }
        std::fs::write(root.join("one.txt"), "one\n").unwrap();
        git(&root, &["add", "."]).unwrap();
        git(
            &root,
            &[
                "commit",
                "--cleanup=verbatim",
                "-m",
                "feat: one  \n\nbody\n",
            ],
        )
        .unwrap();
        root
    }

    /// A linked SHA-256 worktree uses its own admin directory and hook path
    /// from every subdirectory. Snapshot identities and statistics must match
    /// separate Git reads, even for empty changes and binary or unusual paths.
    #[test]
    fn linked_checkout_paths_and_snapshot_match_independent_git_reads() {
        // The object stream is deliberately unavailable during any concurrent
        // write. Exercise the combined read in a harness with no other writers.
        const CHILD: &str = "ARC_TEST_CHILD_LINKED_SNAPSHOT";
        if !crate::harness_entry::in_child_mode(CHILD) {
            let (switch, token) = crate::harness_entry::child_switch(CHILD);
            let test = std::thread::current();
            let output = crate::child_command::command(std::env::current_exe().unwrap())
                .env(switch, token)
                .args(["--exact", test.name().unwrap(), "--nocapture"])
                .output()
                .unwrap();
            assert!(
                output.status.success()
                    && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("main");
        let linked = tmp.path().join("linked");
        fs::create_dir(&root).unwrap();
        git(&root, &["init", "-b", "master", "--object-format=sha256"]).unwrap();
        git(&root, &["config", "user.name", "Committer"]).unwrap();
        git(
            &root,
            &["config", "user.email", "committer@arc-fixture.dev"],
        )
        .unwrap();
        git(&root, &["config", "core.hooksPath", "custom-hooks"]).unwrap();
        git(&root, &["commit", "--allow-empty", "-m", "root"]).unwrap();
        let base = head(&root).unwrap();
        add_worktree_new_branch(&root, &linked, "topic", &base).unwrap();
        let sub = linked.join("nested");
        fs::create_dir(&sub).unwrap();
        let admin = PathBuf::from(git(&sub, &["rev-parse", "--absolute-git-dir"]).unwrap());
        assert_eq!(common_dir(&sub).unwrap(), root.join(".git"));
        assert_eq!(worktree_admin_dir(&linked).unwrap(), admin);
        assert_eq!(toplevel(&sub).unwrap(), linked);
        assert_eq!(
            checkout_paths(&linked).unwrap().hooks,
            linked.join("custom-hooks")
        );
        assert_eq!(common_dir(&admin).unwrap(), root.join(".git"));
        assert_eq!(worktree_admin_dir(&root).unwrap(), root.join(".git"));
        let mut parent = base.clone();
        for empty in [false, true] {
            if !empty {
                fs::write(linked.join("binary"), b"a\0b").unwrap();
                fs::write(sub.join("line\nbreak"), b"row\n").unwrap();
                git(&linked, &["add", "."]).unwrap();
            }
            git(
                &linked,
                &[
                    "commit",
                    "--allow-empty",
                    "--author=Writer <writer@arc-fixture.dev>",
                    "-m",
                    "tip",
                ],
            )
            .unwrap();
            let tip = head(&linked).unwrap();
            assert_eq!(tip.len(), 64);
            assert_eq!(
                single_commit_snapshot(&sub, &parent, &tip).unwrap(),
                (
                    commit_identity(&sub, &tip).unwrap(),
                    diff_footprint_between(&sub, &parent, &tip).unwrap()
                )
            );
            if empty {
                assert!(single_commit_snapshot(&sub, &base, &tip).is_none());
            }
            parent = tip;
        }
    }

    /// A new observation must honor a new shallow boundary, even for the
    /// same two immutable commit IDs. A missing parent cannot prove ancestry.
    #[test]
    fn fresh_walk_honors_shallow_boundaries() {
        let tmp = tempfile::tempdir().unwrap();
        let root = fixture(&tmp, &[]);
        let base = head(&root).unwrap();
        git(&root, &["commit", "--allow-empty", "-m", "tip"]).unwrap();
        let tip = head(&root).unwrap();
        assert_eq!(merge_base(&root, &base, &tip).unwrap(), base);
        assert_eq!(range_messages(&root, &tip, &base).unwrap().len(), 0);
        fs::write(root.join(".git/shallow"), format!("{tip}\n")).unwrap();
        assert!(fresh_read(|| merge_base(&root, &base, &tip)).is_err());
        assert_eq!(range_messages(&root, &tip, &base).unwrap().len(), 1);
        assert!(single_commit_snapshot(&root, &base, &tip).is_none());
    }

    /// Claim: `ancestry` answers yes and no for held commits and reports a
    /// commit missing from the repository as unanswered, naming it. Rejects:
    /// a missing object read as "not an ancestor", which `is_ancestor`
    /// returns for every failed walk.
    #[test]
    fn ancestry_tells_a_missing_commit_from_a_negative_answer() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = fixture(&tmp, &[]);
        let base = head(&root).unwrap();
        std::fs::write(root.join("two.txt"), "two\n").unwrap();
        git(&root, &["add", "."]).unwrap();
        git(&root, &["commit", "-m", "two"]).unwrap();
        let tip = head(&root).unwrap();
        assert_eq!(ancestry(&root, &base, &tip).unwrap(), Ancestry::Ancestor);
        assert_eq!(ancestry(&root, &tip, &base).unwrap(), Ancestry::NotAncestor);
        let tree = git(&root, &["rev-parse", "HEAD^{tree}"]).unwrap();
        let loose = git(
            &root,
            &["commit-tree", tree.trim(), "-p", &tip, "-m", "loose"],
        )
        .unwrap();
        let loose = loose.trim().to_string();
        let object = root
            .join(".git/objects")
            .join(&loose[..2])
            .join(&loose[2..]);
        std::fs::remove_file(object).unwrap();
        assert!(!is_ancestor(&root, &tip, &loose).unwrap());
        for (ancestor, descendant) in [
            (tip.as_str(), loose.as_str()),
            (loose.as_str(), tip.as_str()),
        ] {
            match ancestry(&root, ancestor, descendant).unwrap() {
                Ancestry::Unanswered(reason) => assert!(reason.contains(&loose), "{reason}"),
                answer => panic!("a missing commit answered {answer:?}"),
            }
        }
    }

    #[test]
    fn a_held_commit_is_the_raw_commit_a_lowercase_full_id_names() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = fixture(&tmp, &[]);
        let commit = git(&root, &["rev-parse", "HEAD"]).unwrap();
        git(&root, &["tag", "-a", "-m", "annotated", "v1"]).unwrap();
        let tag = git(&root, &["rev-parse", "v1"]).unwrap();
        let blob = git(&root, &["rev-parse", "HEAD:one.txt"]).unwrap();
        assert!(held_commit(&root, &commit).unwrap());
        for refused in [
            tag,
            blob,
            commit.to_uppercase(),
            commit[..12].to_string(),
            "HEAD".to_string(),
            "b".repeat(40),
        ] {
            assert!(!held_commit(&root, &refused).unwrap(), "{refused}");
        }
        assert!(is_full_object_id(&"0".repeat(64)));
        assert!(!is_full_object_id(&"A".repeat(40)));
    }

    #[test]
    fn batched_commits_match_individual_reads_across_a_merge() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = fixture(&tmp, &[]);
        let base = git(&root, &["rev-parse", "HEAD"]).unwrap();
        git(&root, &["checkout", "-b", "side"]).unwrap();
        git(
            &root,
            &[
                "commit",
                "--allow-empty",
                "-m",
                "side\n\nmultiple lines\nbody",
            ],
        )
        .unwrap();
        git(&root, &["checkout", "master"]).unwrap();
        git(&root, &["commit", "--allow-empty", "-m", "main"]).unwrap();
        git(
            &root,
            &["merge", "--no-ff", "side", "-m", "merge\n\nmerge body"],
        )
        .unwrap();
        let range = git(&root, &["rev-list", "--reverse", &format!("{base}..HEAD")]).unwrap();
        let revisions: Vec<_> = range.lines().collect();
        let batched = read_commits(&root, &revisions).unwrap();
        assert_eq!(batched.len(), 3);
        assert_eq!(batched.last().unwrap().parents.len(), 2);
        for (revision, commit) in revisions.iter().zip(batched) {
            let individual = read_commit(&root, revision).unwrap();
            assert_eq!(commit.tree, individual.tree);
            assert_eq!(commit.parents, individual.parents);
            assert_eq!(commit.author, individual.author);
            assert_eq!(commit.committer, individual.committer);
            assert_eq!(commit.encoding, individual.encoding);
            assert_eq!(commit.headers, individual.headers);
            assert_eq!(commit.message, individual.message);
        }
        assert!(read_commits(&root, &[]).unwrap().is_empty());
        assert!(read_commits(&root, &["absent"]).is_err());
        assert!(read_commits(&root, &["HEAD^{tree}"]).is_err());
        assert!(read_commits(&root, &["HEAD\nHEAD"]).is_err());
        git(&root, &["tag", "-a", "fixture-tag", "-m", "fixture"]).unwrap();
        let tagged = read_commits(&root, &["fixture-tag"]).unwrap();
        assert_eq!(
            tagged[0].message,
            read_commit(&root, "fixture-tag").unwrap().message
        );
        let bound = crate::process_group::test_support::HANG_BOUND;
        with_deadline(Some(Instant::now() + bound), || {
            let repeated = read_commits(&root, &vec!["HEAD"; 20_000])?;
            assert_eq!(repeated.len(), 20_000);
            assert!(repeated
                .iter()
                .all(|commit| commit.message == tagged[0].message));
            Ok(())
        })
        .unwrap();
    }

    /// A Git command that wants a message must take the one it already has
    /// rather than reach for an editor, whatever the repository or the
    /// environment names as one. `git commit --amend` is the shortest command
    /// that asks: without a message on the line, it opens an editor.
    #[test]
    fn a_git_command_never_reaches_an_editor() {
        let tmp = tempfile::TempDir::new().unwrap();
        // An editor that fails is how an editor being consulted at all is
        // made visible; a windowed one would instead block until somebody
        // closed it.
        let root = fixture(&tmp, &["core.editor", "false"]);
        git(&root, &["commit", "--amend"]).expect("an amend must not consult an editor");
    }

    /// Assembling a commit object here has to agree with `commit-tree` on
    /// every byte, or the header order, the identity lines or the message
    /// boundary are wrong and a carried header would come with a silent
    /// change to something else.
    #[test]
    fn a_hand_built_commit_is_the_one_commit_tree_writes() {
        let tmp = tempfile::TempDir::new().unwrap();
        // The fixture's message carries an interior blank line and trailing
        // whitespace, so the boundary between the headers and the message is
        // checked rather than assumed.
        let root = fixture(&tmp, &[]);

        let head = git(&root, &["rev-parse", "HEAD"]).unwrap();
        let commit = read_commit(&root, &head).unwrap();
        assert!(commit.extra_header_fields().is_empty());
        assert!(commit.commit_tree_writes_it_back());
        assert_eq!(write_commit_object(&root, &commit, None).unwrap(), head);
        assert_eq!(commit_tree_as(&root, &commit, None).unwrap(), head);
    }

    /// Git's own order is the common one, not the only one. A header before
    /// `encoding`, or an identity line with whitespace of its own, is part of
    /// the object: reassembling it in a canonical order, or from parsed name
    /// and email, yields a different commit presented as the same one
    /// re-signed. `commit-tree` cannot write either back, and must say so
    /// rather than produce the tidier object.
    #[test]
    fn a_header_order_and_identity_spelling_are_the_object_s_own() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = fixture(&tmp, &[]);
        let raw = b"tree 4b825dc642cb6eb9a060e54bf8d69288fbee4904\n\
                    author A  <a@example.invalid> 1700000000 +0000\n\
                    committer C <c@example.invalid> 1700000001 +0000\n\
                    mergetag object 2222222222222222222222222222222222222222\n\
                    \x20type commit\n\
                    encoding ISO-8859-1\n\
                    \nthe message\n";
        let commit = parse_commit_object(raw).unwrap();
        // The author's name ends where the email begins, so the second space
        // belongs to neither part and only the raw line still holds it.
        assert_eq!(commit.author.name, "A");
        assert_eq!(
            commit
                .headers
                .iter()
                .map(|h| h.field.as_str())
                .collect::<Vec<_>>(),
            ["tree", "author", "committer", "mergetag", "encoding"]
        );
        assert!(!commit.commit_tree_writes_it_back());
        assert!(commit_tree_as(&root, &commit, None).is_err());
        assert_eq!(
            String::from_utf8_lossy(&commit_object_text(&commit, None)),
            String::from_utf8_lossy(raw)
        );

        // Whitespace alone is enough: a commit carrying no unusual header is
        // still not one `commit-tree` can write back.
        let plain = parse_commit_object(
            b"tree 4b825dc642cb6eb9a060e54bf8d69288fbee4904\n\
              author A  <a@example.invalid> 1700000000 +0000\n\
              committer C <c@example.invalid> 1700000001 +0000\n\
              \nthe message\n",
        )
        .unwrap();
        assert!(plain.extra_header_fields().is_empty());
        assert!(!plain.commit_tree_writes_it_back());

        // A rewrite replaces the parents and nothing else, and a commit that
        // had none takes them where Git writes the first one.
        let mut reparented = commit.clone();
        reparented.parents = vec!["1".repeat(40)];
        assert_eq!(
            String::from_utf8_lossy(&commit_object_text(&reparented, None)),
            String::from_utf8_lossy(raw).replace(
                "author A ",
                &format!("parent {}\nauthor A ", "1".repeat(40))
            )
        );
    }

    /// A header outside the set `commit-tree` has flags for is carried, and
    /// carrying it is the only difference: recreating the commit unsigned
    /// reproduces its object id.
    #[test]
    fn an_uninterpreted_header_is_carried_verbatim() {
        let raw = b"tree 0000000000000000000000000000000000000000\n\
                    parent 1111111111111111111111111111111111111111\n\
                    author A <a@example.invalid> 1700000000 +0000\n\
                    committer C <c@example.invalid> 1700000001 +0000\n\
                    mergetag object 2222222222222222222222222222222222222222\n\
                    \x20type commit\n\
                    \x20tag v1\n\
                    \x20\n\
                    \x20a release\n\
                    gpgsig -----BEGIN PGP SIGNATURE-----\n\
                    \x20\n\
                    \x20abc\n\
                    \x20-----END PGP SIGNATURE-----\n\
                    \nthe message\n";
        let commit = parse_commit_object(raw).unwrap();
        assert_eq!(commit.extra_header_fields(), vec!["mergetag".to_string()]);
        assert_eq!(
            commit
                .headers
                .iter()
                .find(|header| header.field == "mergetag")
                .unwrap()
                .block,
            "mergetag object 2222222222222222222222222222222222222222\n type commit\n tag v1\n \n a release"
        );
        assert_eq!(commit.message, b"the message\n");
        // The signature covered the object it was read from, so a recreation
        // carries everything but that.
        let rebuilt = commit_object_text(&commit, None);
        assert_eq!(
            String::from_utf8_lossy(&rebuilt),
            String::from_utf8_lossy(raw).replace(
                "gpgsig -----BEGIN PGP SIGNATURE-----\n \n abc\n -----END PGP SIGNATURE-----\n",
                ""
            )
        );
        // Signing writes the header Git writes: the first line after the
        // field name, the rest indented by one space.
        let signed = commit_object_text(&commit, Some(b"-----BEGIN PGP SIGNATURE-----\n\nabc\n"));
        assert!(String::from_utf8_lossy(&signed)
            .contains("gpgsig -----BEGIN PGP SIGNATURE-----\n \n abc\n\nthe message\n"));
    }

    #[cfg(unix)]
    #[test]
    fn inherited_probe_pipes_obey_the_deadline() {
        use crate::process_group::test_support::{HANG_BOUND, OUTLIVING_SECS};
        for script in [
            format!("sleep {OUTLIVING_SECS} & wait"),
            format!("sleep {OUTLIVING_SECS} & exit 0"),
        ] {
            let started = Instant::now();
            with_deadline(Some(started + Duration::from_millis(100)), || {
                let mut command = Command::new("sh");
                command.args(["-c", &script]);
                let result = command_output(&mut command);
                assert!(started.elapsed() < HANG_BOUND);
                assert!(format!("{:#}", result.unwrap_err()).contains("timed out"));
                Ok(())
            })
            .unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn inherited_piped_probe_streams_obey_the_deadline() {
        use crate::process_group::test_support::{HANG_BOUND, OUTLIVING_SECS};
        for script in [
            format!("sleep {OUTLIVING_SECS} & wait"),
            format!("sleep {OUTLIVING_SECS} <&0 >/dev/null 2>/dev/null & exit 0"),
        ] {
            let started = Instant::now();
            with_deadline(Some(started + Duration::from_millis(100)), || {
                let result = piped_output(
                    "sh",
                    &["-c".into(), script.clone()],
                    &vec![b'x'; 1024 * 1024],
                    |_| {},
                );
                assert!(started.elapsed() < HANG_BOUND);
                assert!(format!("{:#}", result.unwrap_err()).contains("timed out"));
                Ok(())
            })
            .unwrap();
        }
    }

    /// A deadline-bound probe killed while arc is still writing its input
    /// times out as an error arc reports. Rejects the writer meeting the
    /// killed probe's closed pipe and raising SIGPIPE, which under the
    /// disposition `main` restores ends arc by the signal, so a watch whose
    /// deadline lands there prints nothing and never exits 2.
    #[test]
    fn a_probe_killed_mid_input_times_out_without_a_signal() {
        crate::process_group::test_support::under_default_sigpipe(
            "gitio::tests::a_probe_killed_mid_input_times_out_without_a_signal",
            || {
                use crate::process_group::test_support::{HANG_BOUND, OUTLIVING_SECS};
                let started = Instant::now();
                let result = with_deadline(Some(started + Duration::from_millis(100)), || {
                    piped_output(
                        "sh",
                        &["-c".into(), format!("exec sleep {OUTLIVING_SECS}")],
                        &vec![b'x'; 1024 * 1024],
                        |_| {},
                    )
                });
                assert!(format!("{:#}", result.unwrap_err()).contains("timed out"));
                // A writer left running after the probe's kill raises its
                // signal on its own schedule; give it the time to.
                thread::sleep(Duration::from_millis(200));
                assert!(started.elapsed() < HANG_BOUND);
            },
        );
    }

    /// A piped child that fails without reading its input is reported by its
    /// own diagnostic. Rejects reporting the broken pipe its early exit left
    /// the input write, which names no reason the child failed.
    #[test]
    fn a_piped_child_that_refuses_its_input_reports_its_own_failure() {
        let bound = crate::process_group::test_support::HANG_BOUND;
        for deadline in [None, Some(Instant::now() + bound)] {
            let error = with_deadline(deadline, || {
                piped_output(
                    "sh",
                    &["-c".into(), "echo refused >&2; exit 3".into()],
                    &vec![b'x'; 1024 * 1024],
                    |_| {},
                )
            })
            .unwrap_err();
            assert!(
                format!("{error:#}").contains("refused"),
                "deadline {deadline:?}: {error:#}"
            );
        }
    }

    /// A deadline-bound probe's group ID stays reserved by its unreaped
    /// leader until arc has signalled the group. Rejects reaping the leader
    /// as soon as it exits: with the group's only other member escaped into
    /// its own session, the reaped ID is free for reuse, and a later kill of
    /// the group would reach whatever process group next takes that number.
    #[test]
    fn a_probe_leader_stays_reserved_until_its_group_is_stopped() {
        use crate::process_group::test_support::{leader_script, LeaderObservation, HANG_BOUND};
        for piped in [false, true] {
            let cwd = tempfile::tempdir().unwrap();
            let path = cwd.path().to_owned();
            let probe = thread::spawn(move || {
                let script = leader_script();
                with_deadline(Some(Instant::now() + HANG_BOUND), || {
                    if piped {
                        piped_output("sh", &["-c".into(), script], b"input", |command| {
                            command.current_dir(&path);
                        })
                        .map(drop)
                    } else {
                        let mut command = Command::new("sh");
                        command.args(["-c", &script]).current_dir(&path);
                        command_output(&mut command).map(drop)
                    }
                })
            });
            let observation = LeaderObservation::new(cwd.path());
            let reserved = observation.reserved_after_exit();
            observation.kill_escaped();
            let result = probe.join().unwrap();
            assert!(
                reserved,
                "probe leader (piped: {piped}) was reaped while its group could still be signalled"
            );
            result.unwrap();
        }
    }

    /// A child run to completion through `counted_output` under a deadline
    /// is killed when the deadline passes. Rejects a read made outside
    /// `git()` running unbounded, which keeps a watch waiting on it for as
    /// long as the child takes.
    #[test]
    fn a_counted_child_obeys_the_deadline() {
        use crate::process_group::test_support::{HANG_BOUND, OUTLIVING_SECS};
        let started = Instant::now();
        let result = with_deadline(Some(started + Duration::from_millis(100)), || {
            Ok(Command::new("sleep")
                .arg(OUTLIVING_SECS.to_string())
                .counted_output())
        })
        .unwrap();
        assert!(format!("{}", result.unwrap_err()).contains("timed out"));
        assert!(started.elapsed() < HANG_BOUND);
    }

    #[test]
    fn piped_probe_respects_the_git_deadline() {
        use crate::process_group::test_support::{HANG_BOUND, OUTLIVING_SECS};
        let started = Instant::now();
        with_deadline(Some(started + Duration::from_millis(50)), || {
            let error =
                piped_output("sleep", &[OUTLIVING_SECS.to_string()], &[], |_| {}).unwrap_err();
            assert!(format!("{error:#}").contains("timed out"));
            Ok(())
        })
        .unwrap();
        assert!(started.elapsed() < HANG_BOUND);
    }

    #[test]
    fn deadline_kills_and_reaps_a_slow_probe() {
        use crate::process_group::test_support::{HANG_BOUND, OUTLIVING_SECS};
        let started = Instant::now();
        with_deadline(Some(started + Duration::from_millis(50)), || {
            let mut command = Command::new("sleep");
            command.arg(OUTLIVING_SECS.to_string());
            let error = command_output(&mut command).unwrap_err();
            assert!(error.to_string().contains("timed out"));
            Ok(())
        })
        .unwrap();
        assert!(started.elapsed() < HANG_BOUND);
    }

    /// A query larger than the pipe buffers on both sides must still answer.
    ///
    /// Sending the whole query before reading any of it deadlocks: `cat-file`
    /// sleeps writing answers into a full pipe while the caller sleeps writing
    /// queries into another one. Twenty thousand revisions puts both sides well
    /// past the 64 KiB a pipe holds, so this fails by timing out rather than by
    /// hanging the suite.
    #[test]
    fn a_query_larger_than_the_pipe_buffer_still_answers() {
        let revisions: Vec<String> = (0..20_000).map(|n| format!("{n:040x}")).collect();
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let answered = missing_objects(Path::new("."), revisions.iter().map(String::as_str))
                .map(|missing| missing.len());
            let _ = sender.send(answered);
        });
        let answered = receiver
            .recv_timeout(crate::process_group::test_support::HANG_BOUND)
            .expect("missing_objects deadlocked against git cat-file")
            .expect("missing_objects failed");
        // Every one of them is fabricated, so every one is unresolvable.
        assert_eq!(answered, 20_000);
    }

    /// The sources of `reference` as `remote → source` strings.
    fn sources(map: &FetchMap, reference: &str) -> Vec<String> {
        map.sources(reference)
            .into_iter()
            .map(|(remote, source)| format!("{remote} → {source}"))
            .collect()
    }

    #[test]
    fn a_fetch_refspec_maps_a_tracking_ref_to_its_source() {
        let map = FetchMap::from_refspecs([
            ("origin", "+refs/heads/*:refs/remotes/origin/*"),
            ("pinned", "refs/heads/main:refs/remotes/pinned/trunk"),
            ("alias", "+refs/heads/develop:refs/remotes/alias/delivery"),
            ("mirror", "+refs/heads/*:refs/remotes/shadow/*"),
            ("suffixed", "+refs/heads/f*o:refs/remotes/suffixed/f*o"),
        ]);
        let cases = [
            ("refs/remotes/origin/main", vec!["origin → refs/heads/main"]),
            (
                "refs/remotes/origin/arc/alpha",
                vec!["origin → refs/heads/arc/alpha"],
            ),
            (
                "refs/remotes/pinned/trunk",
                vec!["pinned → refs/heads/main"],
            ),
            ("refs/remotes/pinned/main", vec![]),
            (
                "refs/remotes/alias/delivery",
                vec!["alias → refs/heads/develop"],
            ),
            (
                "refs/remotes/shadow/arc/alpha",
                vec!["mirror → refs/heads/arc/alpha"],
            ),
            (
                "refs/remotes/suffixed/fizzo",
                vec!["suffixed → refs/heads/fizzo"],
            ),
            ("refs/remotes/suffixed/fizz", vec![]),
            ("refs/remotes/unknown/main", vec![]),
        ];
        for (reference, expected) in cases {
            assert_eq!(sources(&map, reference), expected, "{reference}");
        }
    }

    #[test]
    fn several_fetch_lines_and_nested_remote_names_each_contribute() {
        let map = FetchMap::from_refspecs([
            ("origin", "+refs/heads/*:refs/remotes/origin/*"),
            ("origin", "+refs/heads/develop:refs/remotes/origin/x/foo"),
            ("origin/x", "+refs/heads/*:refs/remotes/origin/x/*"),
        ]);
        assert_eq!(
            sources(&map, "refs/remotes/origin/main"),
            ["origin → refs/heads/main"]
        );
        assert_eq!(
            sources(&map, "refs/remotes/origin/x/foo"),
            [
                "origin → refs/heads/develop",
                "origin → refs/heads/x/foo",
                "origin/x → refs/heads/foo",
            ]
        );
        assert_eq!(
            sources(&map, "refs/remotes/origin/x/bar"),
            ["origin → refs/heads/x/bar", "origin/x → refs/heads/bar"]
        );
    }

    #[test]
    fn a_negative_refspec_excludes_its_own_remotes_sources() {
        let map = FetchMap::from_refspecs([
            ("origin", "+refs/heads/*:refs/remotes/origin/*"),
            ("origin", "^refs/heads/secret"),
            ("origin", "^refs/heads/wip/*"),
            ("backup", "+refs/heads/*:refs/remotes/backup/*"),
        ]);
        assert!(map.sources("refs/remotes/origin/secret").is_empty());
        assert!(map.sources("refs/remotes/origin/wip/a/b").is_empty());
        assert_eq!(
            sources(&map, "refs/remotes/origin/secrets"),
            ["origin → refs/heads/secrets"]
        );
        assert_eq!(
            sources(&map, "refs/remotes/backup/secret"),
            ["backup → refs/heads/secret"]
        );
    }

    #[test]
    fn a_refspec_git_would_reject_or_that_fetches_nowhere_maps_nothing() {
        let map = FetchMap::from_refspecs([
            ("origin", "refs/heads/main"),
            ("origin", "refs/heads/main:"),
            ("origin", ":refs/remotes/origin/main"),
            ("origin", "refs/heads/*:refs/remotes/origin/fixed"),
            ("origin", "refs/heads/fixed:refs/remotes/origin/*"),
            ("origin", "refs/heads/*/*:refs/remotes/origin/*/*"),
            ("origin", "^refs/heads/a:refs/remotes/origin/a"),
            ("origin", ""),
        ]);
        for reference in [
            "refs/remotes/origin/main",
            "refs/remotes/origin/fixed",
            "refs/remotes/origin/a",
            "refs/remotes/origin/x/y",
        ] {
            assert!(map.sources(reference).is_empty(), "{reference}");
        }
    }

    #[test]
    fn the_fetch_map_reads_every_remotes_configured_refspecs() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = fixture(&tmp, &[]);
        for remote in ["origin", "nested/mirror"] {
            git(
                &root,
                &["remote", "add", remote, "https://example.invalid/r"],
            )
            .unwrap();
        }
        git(
            &root,
            &[
                "config",
                "--add",
                "remote.origin.fetch",
                "^refs/heads/hidden",
            ],
        )
        .unwrap();
        git(
            &root,
            &[
                "config",
                "--add",
                "remote.origin.fetch",
                "+refs/heads/x:refs/remotes/origin/y",
            ],
        )
        .unwrap();
        let map = FetchMap::read(&root).unwrap();
        assert_eq!(
            sources(&map, "refs/remotes/origin/main"),
            ["origin → refs/heads/main"]
        );
        assert!(map.sources("refs/remotes/origin/hidden").is_empty());
        assert_eq!(
            sources(&map, "refs/remotes/origin/y"),
            ["origin → refs/heads/x", "origin → refs/heads/y"]
        );
        assert_eq!(
            sources(&map, "refs/remotes/nested/mirror/main"),
            ["nested/mirror → refs/heads/main"]
        );
    }

    #[test]
    fn proven_namespaced_fetch_aliases_admit_only_unambiguous_non_protected_branches() {
        let protected: BTreeSet<String> =
            ["master", "main"].into_iter().map(str::to_string).collect();

        // Positive 1: namespace-stripping tracking refspec +refs/heads/agent/*:refs/remotes/gak/*
        let ns_tracking =
            FetchMap::from_refspecs([("gak", "+refs/heads/agent/*:refs/remotes/gak/*")]);
        assert_eq!(
            ns_tracking.classify_remote_ref("refs/remotes/gak/arc/alpha", "arc/alpha", &protected),
            RemoteRefOwnership::ProvenNamespacedOwn {
                remote: "gak".into(),
                source: "refs/heads/agent/arc/alpha".into(),
            }
        );

        // Positive 2: tracking ref refs/remotes/gak/agent/arc/alpha backed by proven +refs/heads/agent/*:refs/heads/*
        let ns_head_glob = FetchMap::from_refspecs([
            ("gak", "+refs/heads/*:refs/remotes/gak/*"),
            ("gak", "+refs/heads/agent/*:refs/heads/*"),
        ]);
        assert_eq!(
            ns_head_glob.classify_remote_ref(
                "refs/remotes/gak/agent/arc/alpha",
                "arc/alpha",
                &protected
            ),
            RemoteRefOwnership::ProvenNamespacedOwn {
                remote: "gak".into(),
                source: "refs/heads/agent/arc/alpha".into(),
            }
        );

        // Positive 3: explicit single-branch local-head mapping +refs/heads/agent/arc/alpha:refs/heads/arc/alpha
        let ns_head_exact = FetchMap::from_refspecs([
            ("gak", "+refs/heads/*:refs/remotes/gak/*"),
            ("gak", "+refs/heads/agent/arc/alpha:refs/heads/arc/alpha"),
        ]);
        assert_eq!(
            ns_head_exact.classify_remote_ref(
                "refs/remotes/gak/agent/arc/alpha",
                "arc/alpha",
                &protected
            ),
            RemoteRefOwnership::ProvenNamespacedOwn {
                remote: "gak".into(),
                source: "refs/heads/agent/arc/alpha".into(),
            }
        );

        // Negative 1: unproven tracking ref under default +refs/heads/*:refs/remotes/gak/* alone
        let unproven = FetchMap::from_refspecs([("gak", "+refs/heads/*:refs/remotes/gak/*")]);
        assert!(matches!(
            unproven.classify_remote_ref(
                "refs/remotes/gak/agent/arc/alpha",
                "arc/alpha",
                &protected
            ),
            RemoteRefOwnership::Other { .. }
        ));

        // Negative 2: identity-preserving agent/*:refs/remotes/gak/agent/* does not prove stripping
        let no_strip =
            FetchMap::from_refspecs([("gak", "+refs/heads/agent/*:refs/remotes/gak/agent/*")]);
        assert!(matches!(
            no_strip.classify_remote_ref(
                "refs/remotes/gak/agent/arc/alpha",
                "arc/alpha",
                &protected
            ),
            RemoteRefOwnership::Other { .. }
        ));

        // Negative 3: ambiguous overlapping tracking destination
        let overlap_tracking = FetchMap::from_refspecs([
            ("gak", "+refs/heads/*:refs/remotes/gak/*"),
            ("gak", "+refs/heads/agent/*:refs/remotes/gak/*"),
        ]);
        assert!(matches!(
            overlap_tracking.classify_remote_ref(
                "refs/remotes/gak/arc/alpha",
                "arc/alpha",
                &protected
            ),
            RemoteRefOwnership::Other { .. }
        ));

        // Negative 4: ambiguous competing namespaces mapping to the same local branch
        let competing_ns = FetchMap::from_refspecs([
            ("gak", "+refs/heads/*:refs/remotes/gak/*"),
            ("gak", "+refs/heads/agent/*:refs/heads/*"),
            ("gak", "+refs/heads/bot/*:refs/heads/*"),
        ]);
        assert!(matches!(
            competing_ns.classify_remote_ref(
                "refs/remotes/gak/agent/arc/alpha",
                "arc/alpha",
                &protected
            ),
            RemoteRefOwnership::Other { .. }
        ));

        // Negative 5: ambiguous nested namespaces mapping one source to two local branches
        let nested_ns = FetchMap::from_refspecs([
            ("gak", "+refs/heads/*:refs/remotes/gak/*"),
            ("gak", "+refs/heads/agent/*:refs/heads/*"),
            ("gak", "+refs/heads/agent/arc/*:refs/heads/*"),
        ]);
        assert!(matches!(
            nested_ns.classify_remote_ref(
                "refs/remotes/gak/agent/arc/alpha",
                "arc/alpha",
                &protected
            ),
            RemoteRefOwnership::Other { .. }
        ));

        // Negative 6: unrelated branch under proven namespace refspec
        assert!(matches!(
            ns_tracking.classify_remote_ref("refs/remotes/gak/arc/other", "arc/alpha", &protected),
            RemoteRefOwnership::Other { .. }
        ));

        // Negative 7: protected target ref under proven namespace refspec (reports mapped target)
        match ns_tracking.classify_remote_ref("refs/remotes/gak/master", "arc/alpha", &protected) {
            RemoteRefOwnership::Other { mapped_branches } => {
                assert!(mapped_branches.contains("master"));
            }
            other => panic!("expected Other with master mapped, got {other:?}"),
        }
        assert!(matches!(
            ns_tracking.classify_remote_ref("refs/remotes/gak/master", "master", &protected),
            RemoteRefOwnership::Other { .. }
        ));

        // Negative 8: excluded by negative refspec
        let excluded = FetchMap::from_refspecs([
            ("gak", "+refs/heads/agent/*:refs/remotes/gak/*"),
            ("gak", "^refs/heads/agent/arc/alpha"),
        ]);
        assert!(matches!(
            excluded.classify_remote_ref("refs/remotes/gak/arc/alpha", "arc/alpha", &protected),
            RemoteRefOwnership::Other { .. }
        ));

        // Negative 9: non-namespace alias (+refs/heads/develop:refs/remotes/origin/arc/alpha)
        let non_ns = FetchMap::from_refspecs([(
            "origin",
            "+refs/heads/develop:refs/remotes/origin/arc/alpha",
        )]);
        assert!(matches!(
            non_ns.classify_remote_ref("refs/remotes/origin/arc/alpha", "arc/alpha", &protected),
            RemoteRefOwnership::Other { .. }
        ));
    }

    #[test]
    fn write_git_bundle_packs_commits_raw_trees_and_blobs_read_only() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = fixture(&tmp, &[]);
        let head = rev_parse(&src, "HEAD").unwrap();
        fs::write(src.join("b.txt"), "beta\n").unwrap();
        git(&src, &["add", "b.txt"]).unwrap();
        let tree = git(&src, &["write-tree"]).unwrap();
        git(&src, &["reset", "--hard", "HEAD"]).unwrap();
        let blob = run_git_piped(
            &src,
            &["hash-object", "-w", "--stdin"],
            b"orphan\n".to_vec(),
        )
        .unwrap();
        let blob = String::from_utf8(blob).unwrap().trim().to_string();

        let refs_before = git(&src, &["for-each-ref"]).unwrap();
        let bytes = write_git_bundle(
            &src,
            &[
                ("refs/heads/master".into(), head.clone()),
                ("refs/arc/tree/c1/ev1".into(), tree.clone()),
                (format!("refs/arc/delivery/c1/objects/{blob}"), blob.clone()),
            ],
        )
        .unwrap();
        assert_eq!(git(&src, &["for-each-ref"]).unwrap(), refs_before);

        let bundle_file = tmp.path().join("objects.bundle");
        fs::write(&bundle_file, &bytes).unwrap();
        git(&src, &["bundle", "verify", bundle_file.to_str().unwrap()]).unwrap();

        let dst = tmp.path().join("dst");
        fs::create_dir_all(&dst).unwrap();
        git(&dst, &["init", "-q"]).unwrap();
        git(&dst, &["bundle", "unbundle", bundle_file.to_str().unwrap()]).unwrap();
        assert_eq!(object_type(&dst, &head).unwrap().as_deref(), Some("commit"));
        assert_eq!(object_type(&dst, &tree).unwrap().as_deref(), Some("tree"));
        assert_eq!(object_type(&dst, &blob).unwrap().as_deref(), Some("blob"));
    }

    /// Claim: the batched `cat-file --batch-command -Z` reader preserves exact
    /// Git semantics for missing objects, annotated tag peeling, non-blob paths,
    /// spaces and raw non-UTF-8 paths, and repo/worktree isolation while
    /// reusing one process across queries.
    #[test]
    fn batched_object_reader_preserves_git_semantics_and_reuses_one_process() {
        const CHILD: &str = "ARC_TEST_BATCHED_READER_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let output = crate::child_command::command(std::env::current_exe().unwrap())
                .env(CHILD, "1")
                .args([
                    "--exact",
                    "gitio::tests::batched_object_reader_preserves_git_semantics_and_reuses_one_process",
                    "--nocapture",
                ])
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        use std::os::unix::ffi::OsStrExt;

        let tmp = tempfile::TempDir::new().unwrap();
        let root = fixture(&tmp, &[]);
        std::fs::write(root.join("hello world.txt"), "spaced\n").unwrap();
        std::fs::create_dir(root.join("subdir")).unwrap();
        std::fs::write(root.join("subdir/nested.txt"), "nested\n").unwrap();
        let raw_name = std::ffi::OsStr::from_bytes(b"raw_\xff_name.txt");
        std::fs::write(root.join(raw_name), b"non-utf8 path\n").unwrap();
        git(&root, &["add", "."]).unwrap();
        git(&root, &["commit", "-m", "feat: edge paths"]).unwrap();

        let commit = head(&root).unwrap();
        git(&root, &["tag", "-a", "-m", "annotated", "v-batch"]).unwrap();
        let tag_oid = ref_value(&root, "refs/tags/v-batch").unwrap().unwrap();
        let tree_oid = commit_tree(&root, &commit).unwrap();
        let blob = blob_oid(&root, &commit, "hello world.txt").unwrap();

        // Warm one reader, then run many distinct metadata and content queries
        // and verify no extra Git processes are spawned.
        assert_eq!(rev_parse(&root, "v-batch").unwrap(), commit);
        let baseline = processes();
        assert_eq!(rev_parse(&root, &tag_oid).unwrap(), commit);
        assert!(rev_parse(&root, &blob).is_err());
        assert!(rev_parse(&root, &tree_oid).is_err());
        assert!(rev_parse(&root, &"c".repeat(40)).is_err());
        assert_eq!(
            object_type(&root, &commit).unwrap().as_deref(),
            Some("commit")
        );
        assert_eq!(
            object_type(&root, &tag_oid).unwrap().as_deref(),
            Some("tag")
        );
        assert_eq!(
            object_type(&root, &tree_oid).unwrap().as_deref(),
            Some("tree")
        );
        assert_eq!(object_type(&root, &blob).unwrap().as_deref(), Some("blob"));
        assert_eq!(object_type(&root, &"d".repeat(40)).unwrap(), None);
        assert!(commit_exists(&root, &commit).unwrap());
        assert!(commit_exists(&root, &tag_oid).unwrap());
        assert!(!commit_exists(&root, &blob).unwrap());
        assert!(!commit_exists(&root, &"e".repeat(40)).unwrap());
        assert!(held_commit(&root, &commit).unwrap());
        assert!(!held_commit(&root, &tag_oid).unwrap());
        assert_eq!(
            file_at(&root, &commit, "hello world.txt")
                .unwrap()
                .as_deref(),
            Some("spaced\n")
        );
        assert_eq!(file_at(&root, &commit, "no-such-file.txt").unwrap(), None);
        assert_eq!(blob_oid(&root, &commit, "no-such-file.txt"), None);
        assert_eq!(
            ref_value(&root, "refs/tags/v-batch").unwrap().as_deref(),
            Some(tag_oid.as_str())
        );

        let mut raw_spec = commit.as_bytes().to_vec();
        raw_spec.push(b':');
        raw_spec.extend_from_slice(b"raw_\xff_name.txt");
        match batch_contents(&root, &raw_spec) {
            Some(Object::Found { kind, bytes, .. }) => {
                assert_eq!(kind, "blob");
                assert_eq!(bytes, b"non-utf8 path\n");
            }
            _ => panic!("expected raw non-UTF-8 path blob from -Z reader"),
        }
        assert_eq!(
            processes(),
            baseline,
            "batched metadata and content queries must reuse the open reader"
        );

        // Missing refs fall back to `rev-parse --verify --quiet` to preserve
        // dangling-ref semantics.
        assert_eq!(ref_value(&root, "refs/heads/no-such-branch").unwrap(), None);
        // Directory path still errors rather than returning tree bytes as text.
        assert!(file_at(&root, &commit, "subdir").is_err());
        // Missing full OID still echoes under `ref_value` as `rev-parse --verify` does.
        let missing_oid = "f".repeat(40);
        assert_eq!(ref_value(&root, &missing_oid).unwrap(), Some(missing_oid));
        close_object_readers();
    }

    /// Claim: `branch_exists` and `branch_head` match exact `refs/heads/<name>`
    /// entries only, rejecting DWIM matches from tags, remotes, or synthetic
    /// describe names while still resolving a real branch shadowed by a tag.
    #[test]
    fn branch_lookup_rejects_dwim_matches_outside_refs_heads() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = fixture(&tmp, &[]);
        let initial = head(&root).unwrap();

        // A tag whose short name is `refs/heads/ghost` creates `refs/tags/refs/heads/ghost`.
        git(&root, &["tag", "refs/heads/ghost"]).unwrap();
        assert!(!branch_exists(&root, "ghost"));
        assert!(branch_head(&root, "ghost").is_err());

        // Synthetic `<describeOutput>` name must not match as a local branch.
        let synthetic = format!("arc/fix-0-g{}", &initial[..7]);
        assert!(!branch_exists(&root, &synthetic));
        assert!(branch_head(&root, &synthetic).is_err());

        // Creating a real branch `ghost` at a newer commit resolves the branch,
        // not the tag shadowing its refname.
        std::fs::write(root.join("ghost.txt"), "branch\n").unwrap();
        git(&root, &["add", "ghost.txt"]).unwrap();
        git(&root, &["commit", "-m", "feat: ghost commit"]).unwrap();
        let newer = head(&root).unwrap();
        assert_ne!(newer, initial);
        create_branch(&root, "ghost", &newer).unwrap();
        assert!(branch_exists(&root, "ghost"));
        assert_eq!(branch_head(&root, "ghost").unwrap(), newer);
        close_object_readers();
    }

    /// Claim: `head_if_present`, `ref_value`, and `blob_oid` preserve
    /// `rev-parse --verify` OID resolution for dangling refs and tree entries
    /// whose blob object is missing from the object database.
    #[test]
    fn metadata_lookups_preserve_dangling_refs_and_missing_blob_oids() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = fixture(&tmp, &[]);
        std::fs::create_dir(root.join("sub")).unwrap();
        std::fs::write(root.join("sub/tracked.txt"), "tracked-content\n").unwrap();
        git(&root, &["add", "sub/tracked.txt"]).unwrap();
        git(&root, &["commit", "-m", "feat: tracked"]).unwrap();
        let commit = head(&root).unwrap();
        let expected_blob = git(&root, &["rev-parse", "--verify", "HEAD:sub/tracked.txt"]).unwrap();

        // Remove the loose blob object while keeping the commit and trees intact.
        let loose_blob = root
            .join(".git/objects")
            .join(&expected_blob[..2])
            .join(&expected_blob[2..]);
        std::fs::remove_file(&loose_blob).unwrap();
        close_object_readers();
        assert_eq!(
            blob_oid(&root, &commit, "sub/tracked.txt").as_deref(),
            Some(expected_blob.as_str())
        );
        assert_eq!(
            blob_oid(&root, "HEAD", "sub/tracked.txt").as_deref(),
            Some(expected_blob.as_str())
        );

        // Create a dangling loose branch ref and point HEAD at it.
        let dead_oid = "a".repeat(40);
        std::fs::write(
            root.join(".git/refs/heads/dangling"),
            format!("{dead_oid}\n"),
        )
        .unwrap();
        std::fs::write(root.join(".git/HEAD"), "ref: refs/heads/dangling\n").unwrap();
        forget_answers();
        assert_eq!(
            ref_value(&root, "refs/heads/dangling").unwrap().as_deref(),
            Some(dead_oid.as_str())
        );
        assert_eq!(
            head_if_present(&root).unwrap().as_deref(),
            Some(dead_oid.as_str())
        );
        close_object_readers();
    }

    /// Claim: cwd-relative revision paths (`./`, `../`, `.`, `..`) resolve
    /// relative to the caller's working directory regardless of where an
    /// admin-keyed batch reader was warmed up.
    #[test]
    fn cwd_relative_revision_paths_follow_caller_directory() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = fixture(&tmp, &[]);
        let sub = root.join("sub");
        std::fs::create_dir(&sub).unwrap();
        std::fs::write(root.join("a.txt"), "root-file\n").unwrap();
        std::fs::write(sub.join("a.txt"), "sub-file\n").unwrap();
        git(&root, &["add", "."]).unwrap();
        git(&root, &["commit", "-m", "feat: root and sub"]).unwrap();

        let root_oid = git(&root, &["rev-parse", "--verify", "HEAD:a.txt"]).unwrap();
        let sub_oid = git(&root, &["rev-parse", "--verify", "HEAD:sub/a.txt"]).unwrap();
        let sub_tree = git(&root, &["rev-parse", "--verify", "HEAD:sub"]).unwrap();
        let root_tree = git(&root, &["rev-parse", "--verify", "HEAD^{tree}"]).unwrap();

        // Warm the shared admin-keyed reader from `root`, then query from `sub`
        // and vice versa.
        for warm_in in [&root, &sub] {
            forget_answers();
            assert_eq!(head(warm_in).unwrap(), head(&root).unwrap());
            assert_eq!(
                file_at(&root, "HEAD", "./a.txt").unwrap().as_deref(),
                Some("root-file\n")
            );
            assert_eq!(
                file_at(&sub, "HEAD", "./a.txt").unwrap().as_deref(),
                Some("sub-file\n")
            );
            assert_eq!(
                file_at(&sub, "HEAD", "../a.txt").unwrap().as_deref(),
                Some("root-file\n")
            );
            assert_eq!(
                blob_oid(&root, "HEAD", "./a.txt").as_deref(),
                Some(root_oid.as_str())
            );
            assert_eq!(
                blob_oid(&sub, "HEAD", "./a.txt").as_deref(),
                Some(sub_oid.as_str())
            );
            assert_eq!(
                blob_oid(&sub, "HEAD", "../a.txt").as_deref(),
                Some(root_oid.as_str())
            );
            assert_eq!(
                ref_value(&sub, "HEAD:./a.txt").unwrap().as_deref(),
                Some(sub_oid.as_str())
            );
            assert_eq!(
                ref_value(&sub, "HEAD:../a.txt").unwrap().as_deref(),
                Some(root_oid.as_str())
            );
            assert_eq!(blob_bytes(&sub, "HEAD:./a.txt").unwrap(), b"sub-file\n");
            assert_eq!(blob_bytes(&sub, "HEAD:../a.txt").unwrap(), b"root-file\n");
            assert_eq!(
                ref_value(&sub, "HEAD:./").unwrap().as_deref(),
                Some(sub_tree.as_str())
            );
            assert_eq!(
                ref_value(&sub, "HEAD:../").unwrap().as_deref(),
                Some(root_tree.as_str())
            );
            assert_eq!(
                object_type(&sub, "HEAD:./").unwrap().as_deref(),
                Some("tree")
            );
        }
        close_object_readers();
    }

    /// Claim: retiring a reader slot during `close_object_readers` prevents
    /// spawning into detached slots and dropping `ObjectReader` reaps its child.
    #[test]
    fn closing_object_readers_retires_slots_and_reaps_children() {
        const CHILD: &str = "ARC_TEST_RETIRE_READER_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let output = crate::child_command::command(std::env::current_exe().unwrap())
                .env(CHILD, "1")
                .args([
                    "--exact",
                    "gitio::tests::closing_object_readers_retires_slots_and_reaps_children",
                    "--nocapture",
                ])
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        let tmp = tempfile::TempDir::new().unwrap();
        let root = fixture(&tmp, &[]);
        let commit = head(&root).unwrap();

        // Dropping an ObjectReader directly reaps its child process without
        // leaving a zombie.
        let pid = {
            let mut reader = ObjectReader::spawn(&root).unwrap();
            assert_eq!(
                reader.info(commit.as_bytes()),
                Some(ObjectInfo::Found {
                    id: commit.clone(),
                    kind: "commit".to_string(),
                })
            );
            reader.child.id()
        };
        assert!(
            !std::path::Path::new(&format!("/proc/{pid}")).exists(),
            "ObjectReader::drop must reap child pid {pid}"
        );

        // Grab the live slot before closing, then verify close marks it retired
        // and concurrent queries + invalidations neither panic nor leak readers.
        let _ = batch_info(&root, commit.as_bytes());
        let repo = answers::repository(&root).unwrap();
        let detached = OBJECT_READERS
            .get()
            .unwrap()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&repo.admin)
            .cloned()
            .unwrap();
        close_object_readers();
        {
            let state = detached
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            assert!(state.retired);
            assert!(state.reader.is_none());
        }

        let root_a = root.clone();
        let commit_a = commit.clone();
        let reader_thread = thread::spawn(move || {
            for _ in 0..40 {
                let _ = batch_info(&root_a, commit_a.as_bytes());
            }
        });
        for _ in 0..40 {
            close_object_readers();
        }
        reader_thread.join().unwrap();
        close_object_readers();
    }

    /// Claim: a local branch whose raw refname contains invalid UTF-8 bytes
    /// never matches a UTF-8 lookup spelling `U+FFFD`, including when a DWIM
    /// tag forces `branch_exists` and `branch_head` through `local_branches`.
    #[test]
    fn non_utf8_branch_does_not_match_replacement_char_query() {
        use std::os::unix::ffi::OsStrExt;

        let tmp = tempfile::TempDir::new().unwrap();
        let root = fixture(&tmp, &[]);
        let commit = head(&root).unwrap();

        let raw_ref = std::ffi::OsStr::from_bytes(b"refs/heads/topic-\xff");
        assert!(git_command()
            .current_dir(&root)
            .arg("update-ref")
            .arg(raw_ref)
            .arg(&commit)
            .counted_output()
            .unwrap()
            .status
            .success());

        let fffd_branch = "topic-\u{FFFD}";
        assert!(!branch_exists(&root, fffd_branch));
        assert!(branch_head(&root, fffd_branch).is_err());

        // Add a tag shadowing `refs/heads/topic-U+FFFD` to force the
        // `local_branches` disambiguation path.
        git(&root, &["tag", &format!("refs/heads/{fffd_branch}")]).unwrap();
        assert!(!branch_exists(&root, fffd_branch));
        assert!(branch_head(&root, fffd_branch).is_err());
        close_object_readers();
    }

    /// Claim: a Git-readable zero-padded directory mode (`0040000`) in a raw
    /// tree object is walked identically to canonical `40000`, so a missing
    /// loose blob beneath it errors rather than caching false absence.
    #[test]
    fn zero_padded_tree_directory_mode_matches_canonical_mode() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = fixture(&tmp, &[]);
        let gate_blob = hash_object(&root, "blob", b"[budget]\ntotal = '2s'\n").unwrap();
        let gate_blob_bytes = hex::decode(&gate_blob).unwrap();

        let mut arc_tree_bytes = Vec::new();
        arc_tree_bytes.extend_from_slice(b"100644 gates.toml\0");
        arc_tree_bytes.extend_from_slice(&gate_blob_bytes);
        let arc_tree = hash_object(&root, "tree", &arc_tree_bytes).unwrap();
        let arc_tree_bytes_oid = hex::decode(&arc_tree).unwrap();

        let mut root_tree_bytes = Vec::new();
        root_tree_bytes.extend_from_slice(b"0040000 .arc\0");
        root_tree_bytes.extend_from_slice(&arc_tree_bytes_oid);
        let root_tree = String::from_utf8(
            git_piped(
                &root,
                &["hash-object", "-w", "-t", "tree", "--literally", "--stdin"],
                &root_tree_bytes,
            )
            .unwrap(),
        )
        .unwrap()
        .trim()
        .to_string();
        let commit = commit_tree_unsigned(&root, &root_tree, &[], "test: zero-padded dir").unwrap();

        // Remove only the loose gate blob; the tree entry remains present.
        let loose_blob = root
            .join(".git/objects")
            .join(&gate_blob[..2])
            .join(&gate_blob[2..]);
        let saved_blob = std::fs::read(&loose_blob).unwrap();
        std::fs::remove_file(&loose_blob).unwrap();
        close_object_readers();

        assert_eq!(
            blob_oid(&root, &commit, ".arc/gates.toml").as_deref(),
            Some(gate_blob.as_str())
        );
        assert!(
            file_at(&root, &commit, ".arc/gates.toml").is_err(),
            "missing blob under zero-padded 0040000 directory must error, not return absent"
        );

        // Restoring the loose blob directly without invalidation must succeed.
        std::fs::write(&loose_blob, &saved_blob).unwrap();
        assert_eq!(
            file_at(&root, &commit, ".arc/gates.toml")
                .unwrap()
                .as_deref(),
            Some("[budget]\ntotal = '2s'\n")
        );
        close_object_readers();
    }

    #[test]
    fn parse_numstat_z_counts_text_binary_and_sorts_paths() {
        let raw = b"12\t3\tsrc/z.rs\x00-\t-\tassets/logo.bin\x004\t0\tsrc/a.rs\x00";
        let fp = parse_numstat_z(raw).unwrap();
        assert_eq!(fp.files, 3);
        assert_eq!(fp.insertions, 16);
        assert_eq!(fp.deletions, 3);
        assert_eq!(fp.total_lines(), 19);
        assert_eq!(fp.paths, vec!["assets/logo.bin", "src/a.rs", "src/z.rs"]);

        let empty = parse_numstat_z(b"").unwrap();
        assert_eq!(empty.files, 0);
        assert_eq!(empty.total_lines(), 0);
        assert!(empty.paths.is_empty());
    }

    #[test]
    fn bare_worktree_tree_skips_untracked_sentinels_preserves_index_and_isolates_linked_admin() {
        use std::os::unix::fs::PermissionsExt;

        struct RestorePerm(PathBuf);
        impl Drop for RestorePerm {
            fn drop(&mut self) {
                let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
            }
        }
        struct RestoreBinding;
        impl Drop for RestoreBinding {
            fn drop(&mut self) {
                set_explicit_bare_checkout(None);
            }
        }

        let tmp = tempfile::TempDir::new().unwrap();
        let bare = tmp.path().join("bare.git");
        let fake_home = tmp.path().join("fake-home");
        fs::create_dir_all(fake_home.join(".config/codex")).unwrap();
        fs::create_dir_all(fake_home.join(".config/unrelated")).unwrap();
        fs::create_dir_all(fake_home.join("sentinel")).unwrap();
        fs::create_dir_all(fake_home.join("locked")).unwrap();

        let run_raw = |args: &[&str]| {
            let out = git_command().args(args).output().unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        let bare_str = bare.to_str().unwrap();
        let home_str = fake_home.to_str().unwrap();
        run_raw(&["init", "--bare", "-q", bare_str]);
        run_raw(&[
            "--git-dir",
            bare_str,
            "symbolic-ref",
            "HEAD",
            "refs/heads/arch-linux",
        ]);
        run_raw(&["--git-dir", bare_str, "config", "user.name", "Tester"]);
        run_raw(&[
            "--git-dir",
            bare_str,
            "config",
            "user.email",
            "tester@example.dev",
        ]);
        run_raw(&[
            "--git-dir",
            bare_str,
            "config",
            "status.showUntrackedFiles",
            "no",
        ]);

        fs::write(
            fake_home.join(".config/codex/config.toml"),
            "theme = \"dark\"\n",
        )
        .unwrap();
        fs::write(fake_home.join(".bashrc"), "export A=base\n").unwrap();
        fs::write(
            fake_home.join(".config/unrelated/other.txt"),
            "untracked sibling\n",
        )
        .unwrap();
        fs::write(
            fake_home.join("sentinel/secret.txt"),
            "SENTINEL-SECRET-UNIT\n",
        )
        .unwrap();
        fs::write(fake_home.join("locked/nope.txt"), "LOCKED-UNIT\n").unwrap();

        run_raw(&[
            "--git-dir",
            bare_str,
            "--work-tree",
            home_str,
            "add",
            ".config/codex/config.toml",
            ".bashrc",
        ]);
        run_raw(&[
            "--git-dir",
            bare_str,
            "--work-tree",
            home_str,
            "commit",
            "-qm",
            "init dotfiles",
        ]);
        let sentinel_oid = run_raw(&[
            "--git-dir",
            bare_str,
            "hash-object",
            fake_home.join("sentinel/secret.txt").to_str().unwrap(),
        ]);

        // Unrelated staged edit, unstaged edit, and newly staged file in fake home.
        fs::write(fake_home.join(".bashrc"), "export A=staged\n").unwrap();
        run_raw(&[
            "--git-dir",
            bare_str,
            "--work-tree",
            home_str,
            "add",
            ".bashrc",
        ]);
        fs::write(fake_home.join(".bashrc"), "export A=unstaged\n").unwrap();
        fs::write(fake_home.join(".profile"), "export P=staged\n").unwrap();
        run_raw(&[
            "--git-dir",
            bare_str,
            "--work-tree",
            home_str,
            "add",
            ".profile",
        ]);

        let locked_dir = fake_home.join("locked");
        fs::set_permissions(&locked_dir, fs::Permissions::from_mode(0o000)).unwrap();
        let _restore_perm = RestorePerm(locked_dir);

        let canonical_bare = fs::canonicalize(&bare).unwrap();
        let canonical_home = fs::canonicalize(&fake_home).unwrap();
        set_explicit_bare_checkout(Some(ExplicitBareCheckout {
            git_dir: canonical_bare.clone(),
            work_tree: canonical_home.clone(),
        }));
        let _restore_binding = RestoreBinding;

        let index_before = fs::read(bare.join("index")).unwrap();
        let tree = worktree_tree(&canonical_home).unwrap();
        let index_after = fs::read(bare.join("index")).unwrap();
        assert_eq!(
            index_before, index_after,
            "real bare index must be preserved byte-for-byte"
        );

        // Sentinel must never be stored in the object database or the captured tree.
        assert!(
            !git_command()
                .args(["--git-dir", bare_str, "cat-file", "-e", &sentinel_oid])
                .output()
                .unwrap()
                .status
                .success(),
            "untracked sentinel blob must not be imported into ODB"
        );
        let listed = run_raw(&["--git-dir", bare_str, "ls-tree", "-r", "--name-only", &tree]);
        let paths: Vec<&str> = listed.lines().collect();
        assert_eq!(
            paths,
            vec![".bashrc", ".config/codex/config.toml", ".profile"],
            "tracked-only snapshot must capture sparse tracked paths and staged additions only"
        );
        assert_eq!(
            run_raw(&["--git-dir", bare_str, "show", &format!("{tree}:.bashrc")]),
            "export A=unstaged"
        );
        assert_eq!(
            run_raw(&["--git-dir", bare_str, "show", ":.bashrc"]),
            "export A=staged",
            "real index staged content must stay intact"
        );
        assert_eq!(
            fs::read_to_string(fake_home.join(".bashrc")).unwrap(),
            "export A=unstaged\n",
            "unstaged working-tree edits must stay intact"
        );

        // Linked worktree nested inside fake-home must use its own administrative GIT_DIR
        // and index, never the common bare GIT_DIR.
        let linked = fake_home.join(".worktrees/dotfiles-feat");
        fs::create_dir_all(linked.parent().unwrap()).unwrap();
        run_raw(&["--git-dir", bare_str, "branch", "feat"]);
        run_raw(&[
            "--git-dir",
            bare_str,
            "worktree",
            "add",
            "-q",
            linked.to_str().unwrap(),
            "feat",
        ]);
        let canonical_linked = fs::canonicalize(&linked).unwrap();
        assert!(
            explicit_bare_checkout(&canonical_linked).is_none(),
            "linked worktree inside fake-home must not bind to common bare GIT_DIR"
        );
        let linked_admin = worktree_admin_dir(&canonical_linked).unwrap();
        assert_ne!(linked_admin, canonical_bare);
        assert!(linked_admin.starts_with(canonical_bare.join("worktrees")));

        fs::write(linked.join("linked-sentinel.txt"), "LINKED-SENTINEL-UNIT\n").unwrap();
        let linked_sentinel_oid = run_raw(&[
            "--git-dir",
            bare_str,
            "hash-object",
            linked.join("linked-sentinel.txt").to_str().unwrap(),
        ]);
        let linked_index_before = fs::read(linked_admin.join("index")).unwrap();
        let linked_tree = worktree_tree(&canonical_linked).unwrap();
        assert_eq!(
            linked_index_before,
            fs::read(linked_admin.join("index")).unwrap(),
            "linked worktree index must stay intact"
        );
        assert_eq!(
            linked_tree,
            commit_tree(&canonical_linked, "HEAD").unwrap(),
            "linked worktree snapshot must reflect its own clean index, not bare index"
        );
        assert!(
            !git_command()
                .args([
                    "--git-dir",
                    bare_str,
                    "cat-file",
                    "-e",
                    &linked_sentinel_oid
                ])
                .output()
                .unwrap()
                .status
                .success(),
            "untracked sentinel in linked worktree must not enter ODB"
        );
    }

    #[test]
    fn regular_blob_bytes_and_ls_tree_preserve_modes_and_refuse_symlinks() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let root = fixture(&tmp, &[]);

        let script = root.join("run.sh");
        fs::write(&script, "#!/bin/sh\necho hi\n").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink("one.txt", root.join("link.txt")).unwrap();
        git(&root, &["add", "run.sh", "link.txt"]).unwrap();
        git(&root, &["commit", "-m", "add executable and symlink"]).unwrap();
        let head = rev_parse(&root, "HEAD").unwrap();

        let (plain_mode, plain_bytes) = regular_blob_bytes(&root, &head, "one.txt")
            .unwrap()
            .expect("plain file present");
        assert_eq!(plain_mode, 0o100644);
        assert_eq!(plain_bytes, b"one\n");

        let (exec_mode, exec_bytes) = regular_blob_bytes(&root, &head, "run.sh")
            .unwrap()
            .expect("executable file present");
        assert_eq!(exec_mode, 0o100755);
        assert_eq!(exec_bytes, b"#!/bin/sh\necho hi\n");

        let (ls_exec_mode, _) = ls_tree_entry(&root, &head, "run.sh")
            .unwrap()
            .expect("ls-tree finds executable");
        assert_eq!(ls_exec_mode, 0o100755);

        let (ls_link_mode, _) = ls_tree_entry(&root, &head, "link.txt")
            .unwrap()
            .expect("ls-tree finds symlink");
        assert_eq!(ls_link_mode, 0o120000);

        let err = regular_blob_bytes(&root, &head, "link.txt").unwrap_err();
        assert!(
            err.to_string().contains("120000"),
            "symlink must be refused with its mode: {err:#}"
        );
        assert!(regular_blob_bytes(&root, &head, "absent.txt")
            .unwrap()
            .is_none());
    }

    #[test]
    fn with_deadline_readonly_git_preserves_answer_cache() {
        if !shared_read_child() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = fixture(&tmp, &[]);
        let head_oid = rev_parse(&root, "HEAD").unwrap();
        let expected_common = common_dir(&root).unwrap();

        let deadline = Some(Instant::now() + Duration::from_secs(30));
        with_deadline(deadline, || {
            // Execute an uncached read-only query under deadline and ensure it
            // neither wipes previously cached immutable/mutable answers nor
            // defeats caching of its own answer.
            let observed_branch = branch_head(&root, "master")?;
            assert_eq!(observed_branch, head_oid);

            let before_cached = processes();
            assert_eq!(common_dir(&root)?, expected_common);
            assert_eq!(rev_parse(&root, "HEAD")?, head_oid);
            assert_eq!(branch_head(&root, "master")?, head_oid);
            assert_eq!(
                processes(),
                before_cached,
                "deadline-bound read-only Git queries must reuse cached answers"
            );

            // A mutating Git command under deadline still expires mutable answers
            // while keeping immutable answers intact.
            create_branch(&root, "deadline-side", &head_oid)?;
            assert_eq!(branch_head(&root, "deadline-side")?, head_oid);
            let before_immutable = processes();
            assert_eq!(common_dir(&root)?, expected_common);
            assert_eq!(
                processes(),
                before_immutable,
                "immutable answers survive mutating Git commands under deadline"
            );
            Ok(())
        })
        .unwrap();
    }
}
