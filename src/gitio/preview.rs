//! Disposable object storage for a landing diagnostic. Planning itself can
//! write objects through merge-tree, before any range has been replayed.
use super::*;
use std::cell::RefCell;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;

thread_local! {
    static REPOSITORY: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

pub(crate) fn active() -> bool {
    REPOSITORY.with_borrow(Option::is_some)
}

pub(super) fn directory() -> Option<PathBuf> {
    REPOSITORY.with_borrow(Clone::clone)
}

/// The caller's repository supplies refs and checkout observations. Every
/// object write, including an incidental merge during readiness, goes to
/// the private database. Its alternates file names the source in one direction.
pub(super) fn configure(command: &mut Command) {
    REPOSITORY.with_borrow(|dir| {
        let Some(dir) = dir else { return };
        for (name, _) in std::env::vars_os() {
            if name.as_bytes().starts_with(b"GIT_") {
                command.env_remove(name);
            }
        }
        command
            .env("GIT_OBJECT_DIRECTORY", dir.join("objects"))
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_ALLOW_PROTOCOL", "")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("TMPDIR", dir)
            .args([
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "log.showSignature=false",
                "-c",
                "commit.gpgSign=false",
            ]);
    });
}

/// Checking a checkout can run clean filters or recurse into separately
/// configured submodules. Neither has an inert equivalent for a dirt check.
pub(super) fn guard_checkout(cwd: &Path) -> Result<()> {
    if active() {
        guard_configuration(cwd)?;
        if git(cwd, &["ls-files", "--stage", "-z"])?
            .split('\0')
            .any(|entry| entry.starts_with("160000 "))
        {
            bail!("preview cannot establish checkout cleanliness with submodules");
        }
    }
    Ok(())
}

fn guard_configuration(cwd: &Path) -> Result<()> {
    let names = git(
        cwd,
        &["config", "--name-only", "--list", "--includes", "-z"],
    )?;
    for name in names.split('\0') {
        if name.starts_with("filter.")
            || name == "diff.external"
            || (name.starts_with("diff.")
                && (name.ends_with(".command") || name.ends_with(".textconv")))
            || (name.starts_with("merge.") && name.ends_with(".driver"))
        {
            bail!("preview cannot establish parity with configured Git drivers or filters");
        }
    }
    Ok(())
}

fn bytes(path: &Path) -> Result<u64> {
    let mut size = 0;
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            size += bytes(&entry.path())?;
        } else if kind.is_file() {
            size += entry.metadata()?.len();
        }
    }
    Ok(size)
}

struct Scope;
impl Drop for Scope {
    fn drop(&mut self) {
        REPOSITORY.set(None);
        forget_answers();
    }
}

/// One repository per reading. Revalidation cannot see a trial object or a
/// cached answer from the first pass. The returned size counts file contents
/// just before disposal, excluding the source objects.
pub(crate) fn isolated<T>(cwd: &Path, read: impl FnOnce(&Path) -> Result<T>) -> Result<(T, u64)> {
    forget_answers();
    guard_configuration(cwd)?;
    let common = common_dir(cwd)?;
    if git(cwd, &["rev-parse", "--is-shallow-repository"])? != "false"
        || !git(
            cwd,
            &["for-each-ref", "--format=%(refname)", "refs/replace/"],
        )?
        .is_empty()
        || common.join("info/grafts").try_exists()?
    {
        bail!("preview cannot establish parity with shallow or substituted ancestry");
    }
    let cache = match crate::config::sandbox()? {
        Some(prefix) => prefix.join("cache"),
        None => std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .unwrap_or(crate::config::real_home()?.join(".cache")),
    };
    let parent = crate::config::resolved(&cache.join("arc"));
    if !parent.is_absolute() || parent.starts_with(&common) || parent.starts_with(toplevel(cwd)?) {
        bail!("preview needs an absolute cache outside the source repository");
    }
    fs::create_dir_all(&parent)?;
    let owned = tempfile::Builder::new()
        .prefix("composition-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(parent)?;
    let result = (|| {
        let mut repo = ReplayRepository::create_in(cwd, owned.path())?;
        let alternate = repo.objects.as_os_str().as_bytes();
        if alternate.contains(&b'\n') || !repo.objects.is_absolute() || !repo.objects.is_dir() {
            bail!("preview needs a readable absolute source object directory");
        }
        let objects = repo.dir.join("objects");
        fs::create_dir(objects.join("info"))?;
        fs::write(objects.join("info/alternates"), alternate)?;
        repo.objects = objects;
        REPOSITORY.set(Some(repo.dir.clone()));
        let _scope = Scope;
        let value = read(&repo.dir)?;
        Ok((value, bytes(owned.path())?))
    })();
    let path = owned.path().to_owned();
    if let Err(error) = owned.close() {
        bail!("preview cleanup incomplete at {}: {error}", path.display());
    }
    result
}
