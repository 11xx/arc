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

mod commits;
mod diffs;
mod object_reader;
mod range_paths;
mod refs;
mod remotes;
mod replay;
mod trees;
mod worktrees;
pub use commits::*;
pub use diffs::*;
pub(crate) use object_reader::*;
pub use range_paths::*;
pub use refs::*;
pub use remotes::*;
pub use replay::*;
pub use trees::*;
pub use worktrees::*;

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

#[cfg(test)]
mod tests;
