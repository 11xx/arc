//! Each workload gets a PID namespace and a fresh, size-limited filesystem.
//! The namespace supervisor must set up mounts before entering Landlock.
//! No project interpreter or project code runs during that setup.
use super::*;
use crate::process_group::OwnedGroup;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::Stdio;

const WRAPPER: &str = r#"
set -e
umask 077
if [ -n "$1" ]; then
    printf 'prepare\n'
    mkdir /tmp/build /tmp/cache
    (cd /tmp/build && /usr/bin/sh -c "$1") >&2
fi
printf 'ready\n'
mode=$2
shift 2
case "$mode" in
    probe) exec /usr/bin/sh -c "$1" ;;
    check) exec "$@" 2>&1 ;;
    gate) exec /usr/bin/sh -c "$1" 2>&1 ;;
    manifest)
        status=0
        /usr/bin/sh -c "$1" 2>&1 || status=$?
        if [ "$status" -eq 75 ]; then exit "$status"; fi
        test -f /tmp/checks.json && test ! -L /tmp/checks.json || exit 125
        case "$(stat -c %a /tmp/checks.json)" in 600|400) ;; *) exit 125 ;; esac
        cat /tmp/checks.json >&2
        exit "$status" ;;
esac
"#;

pub(super) fn tools() -> Result<Value> {
    let mut identities = BTreeMap::new();
    for tool in ["bwrap", "setpriv", "prlimit", "sh", "mkdir", "cat", "stat"] {
        let path = format!("/usr/bin/{tool}");
        let m =
            fs::metadata(&path).with_context(|| format!("unavailable isolation tool {path}"))?;
        ensure!(
            m.is_file() && m.uid() == 0 && m.mode() & 0o6022 == 0 && m.mode() & 0o111 != 0,
            "unsupported isolation tool {path}"
        );
        identities.insert(tool, (m.dev(), m.ino(), m.ctime(), m.ctime_nsec()));
    }
    Ok(json!({"tools":identities, "wrapper":digest(&WRAPPER), "arch":std::env::consts::ARCH}))
}

fn load_and_cores() -> Result<(f64, u64)> {
    #[cfg(debug_assertions)]
    if let Ok(raw) = std::env::var("ARC_TEST_PAIR_LOAD_AND_CORES") {
        return serde_json::from_str(&raw).context("invalid test pair load and core count");
    }
    let host = crate::verification_timing::host_at_start();
    Ok((
        host.load_average.context("missing load")?[0],
        host.core_count.context("missing cores")?,
    ))
}

fn pressure(path: &Path) -> Result<()> {
    let mut space = std::mem::MaybeUninit::uninit();
    // SAFETY: fstatvfs initializes its output on success and the directory
    // descriptor remains live through the call.
    let dir = fs::File::open(path)?;
    ensure!(
        unsafe { libc::fstatvfs(dir.as_raw_fd(), space.as_mut_ptr()) } == 0,
        "free space unavailable"
    );
    let space = unsafe { space.assume_init() };
    ensure!(
        space.f_bavail.saturating_mul(space.f_frsize) >= 2 * SOURCE,
        "scratch pressure"
    );
    let (load, cores) = load_and_cores()?;
    ensure!(load <= 2.0 * cores as f64, "load pressure");
    Ok(())
}

pub(super) fn with_source<T>(
    cwd: &Path,
    subject: &Subject,
    deadline: Instant,
    run: impl FnOnce(&Path) -> Result<T>,
) -> Result<T> {
    let cache = match crate::config::sandbox()? {
        Some(prefix) => prefix.join("cache"),
        None => std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .unwrap_or(crate::config::real_home()?.join(".cache")),
    };
    let parent = crate::config::resolved(&cache.join("arc"));
    ensure!(
        parent.is_absolute()
            && crate::config::admits_path(cwd, &parent)
            && !parent.starts_with(gitio::common_dir(cwd)?)
            && !parent.starts_with(gitio::toplevel(cwd)?),
        "need private cache outside checkout"
    );
    fs::create_dir_all(&parent)?;
    pressure(&parent)?;
    let dir = tempfile::Builder::new()
        .prefix("gate-pair-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(parent)?;
    let path = dir.path().to_owned();
    let result = (|| {
        for (name, (oid, size, executable)) in &subject.files {
            guard(deadline)?;
            let bytes = gitio::git_bytes(cwd, &["--no-replace-objects", "cat-file", "blob", oid])?;
            ensure!(bytes.len() as u64 == *size, "source size drift");
            let file = path.join(name);
            fs::create_dir_all(file.parent().context("invalid file")?)?;
            let mut output = fs::File::create_new(&file)?;
            output.write_all(&bytes)?;
            output.set_permissions(fs::Permissions::from_mode(if *executable {
                0o500
            } else {
                0o400
            }))?;
        }
        run(&path)
    })();
    if let Err(error) = dir.close() {
        bail!(
            "incomplete cleanup at {}: {error}; workload: {}",
            path.display(),
            result
                .err()
                .map_or_else(|| "finished".to_string(), |e| e.to_string())
        );
    }
    result
}

fn launch(source: &Path, plan: &Plan, job: &Job, manifest: bool) -> Result<OwnedGroup> {
    // Landlock inherited by bubblewrap itself prevents writing the private
    // namespace's uid map. Enter the required write domain inside that map.
    // Destination writes are empty. Even the implicit /tmp is private.
    #[allow(
        clippy::disallowed_methods,
        reason = "The root-owned namespace supervisor installs the private mounts before setpriv enforces Landlock for all project processes."
    )]
    let mut cmd = crate::project_command::operator("/usr/bin/bwrap");
    for (key, _) in std::env::vars_os() {
        cmd.env_remove(key);
    }
    cmd.current_dir("/")
        .detached_session()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .args([
            "--unshare-all",
            "--unshare-user",
            "--disable-userns",
            "--assert-userns-disabled",
            "--die-with-parent",
        ])
        .args([
            "--ro-bind",
            "/usr",
            "/usr",
            "--symlink",
            "usr/lib",
            "/lib",
            "--symlink",
            "usr/lib",
            "/lib64",
            "--symlink",
            "usr/bin",
            "/bin",
        ])
        .args(["--ro-bind", "/dev/null", "/dev/null", "--ro-bind"])
        .arg(source)
        .arg("/src")
        .args([
            "--size",
            &SCRATCH.to_string(),
            "--tmpfs",
            "/tmp",
            "--remount-ro",
            "/",
            "--chdir",
            "/src",
            "--clearenv",
        ]);
    for (key, value) in [
        ("PATH", "/usr/bin"),
        ("ARC_DIAGNOSTIC_TREE", plan.subjects[job.side].tree.as_str()),
        ("HOME", "/tmp"),
        ("TMPDIR", "/tmp"),
        ("RUST_TEST_THREADS", "1"),
        ("ARC_TEST_CONFINEMENT", "required"),
        ("CARGO_BUILD_JOBS", "1"),
        ("CARGO_NET_OFFLINE", "true"),
        ("ARC_WORKTREE_PATH", "/src"),
        ("ARC_WORKTREE_BUILD", "/tmp/build"),
        ("ARC_WORKTREE_CACHE", "/tmp/cache"),
    ] {
        cmd.args(["--setenv", key, value]);
    }
    const ACCESS: &str = "fs:write-file,remove-dir,remove-file,make-char,make-dir,make-reg,make-sock,make-fifo,make-block,make-sym,refer,truncate,ioctl-dev";
    const TMP: &str = "path-beneath:write-file,remove-dir,remove-file,make-dir,make-reg,make-sym,refer,truncate:/tmp";
    cmd.args([
        "--",
        "/usr/bin/setpriv",
        "--no-new-privs",
        "--landlock-access",
        ACCESS,
    ])
    .args([
        "--landlock-rule",
        TMP,
        "--landlock-rule",
        "path-beneath:write-file,truncate:/dev/null",
    ])
    .args([
        "--",
        "/usr/bin/prlimit",
        "--nproc=64",
        "--as=536870912",
        "--core=0",
    ])
    .arg(format!("--fsize={SCRATCH}"))
    .args(["--", "/usr/bin/sh", "-c", WRAPPER, "pair"])
    .arg(plan.prepare.as_ref().map_or("", |p| p.0.as_str()));
    if job.phase == "environment" {
        cmd.arg("probe")
            .arg(plan.gate.environment.as_ref().context("missing probe")?);
    } else if !job.names.is_empty() {
        cmd.arg("check")
            .arg(&plan.gate.command)
            .args(["--exact", "--test-threads=1"])
            .args(&job.names);
    } else {
        cmd.arg(if manifest { "manifest" } else { "gate" })
            .arg(&plan.gate.command);
    }
    // An already-open file retains its access across both mounts and Landlock.
    // SAFETY: the child only sets close-on-exec flags by integer bounds. The
    // spawn error pipe stays usable until exec and no parent descriptor changes.
    unsafe {
        cmd.pre_exec(|| {
            if libc::syscall(
                libc::SYS_close_range,
                3u32,
                u32::MAX,
                libc::CLOSE_RANGE_CLOEXEC,
            ) != 0
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok(OwnedGroup::spawn(&mut cmd)?)
}

fn drain(pipe: &mut impl Read, buffer: &mut Vec<u8>, remaining: &mut usize) -> Result<bool> {
    let mut block = [0; 8192];
    loop {
        match pipe.read(&mut block) {
            Ok(0) => return Ok(true),
            Ok(n) => {
                let retained = n.min(*remaining);
                buffer.extend_from_slice(&block[..retained]);
                *remaining -= retained;
                ensure!(retained == n, "output cap");
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Ok(false),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        }
    }
}

fn nonblocking(pipe: &impl AsRawFd) -> Result<()> {
    let fd = pipe.as_raw_fd();
    // SAFETY: fcntl only updates flags on this owned pipe.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    ensure!(
        flags >= 0 && unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } == 0,
        "cannot bound output pipe"
    );
    Ok(())
}

/// Bound the inventory stream before retaining or parsing any paths. A full
/// record includes the mode, type, object ID, size and 512-byte path.
pub(super) fn inventory(cwd: &Path, tree: &str, deadline: Instant) -> Result<Vec<u8>> {
    guard(deadline)?;
    let mut command = gitio::git_command();
    command
        .current_dir(cwd)
        .process_group(0)
        .args(["--no-replace-objects", "ls-tree", "-rlz", tree])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped());
    let mut group = OwnedGroup::spawn(&mut command)?;
    let mut out = group
        .child()
        .stdout
        .take()
        .context("missing tree inventory")?;
    nonblocking(&out)?;
    let mut entries = Vec::new();
    let mut remaining = FILES * 640;
    loop {
        guard(deadline)?;
        if drain(&mut out, &mut entries, &mut remaining).context("source inventory")?
            && group.leader_exited()?
        {
            break;
        }
        thread::sleep(Duration::from_millis(2));
    }
    ensure!(group.stop()?.success(), "missing source inventory");
    Ok(entries)
}

pub(super) fn observe(
    source: &Path,
    plan: &Plan,
    job: &Job,
    manifest: bool,
    deadline: Instant,
    attempt: &mut Attempt,
) -> Result<(Vec<u8>, Vec<u8>)> {
    pressure(source)?;
    guard(deadline)?;
    let start = Instant::now();
    let limit = deadline.min(start + plan.limit);
    guard(limit)?;
    attempt.phase = Some("setup");
    let mut group = launch(source, plan, job, manifest)?;
    let mut out = group.child().stdout.take().context("missing stdout")?;
    let mut err = group.child().stderr.take().context("missing stderr")?;
    nonblocking(&out)?;
    nonblocking(&err)?;
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut remaining = OUTPUT;
    let prefix = if plan.prepare.is_some() {
        "prepare\nready\n"
    } else {
        "ready\n"
    };
    let result = (|| loop {
        let done = drain(&mut out, &mut stdout, &mut remaining)?;
        let err_done = drain(&mut err, &mut stderr, &mut remaining)?;
        if attempt.ready_ms.is_none() && stdout.starts_with(prefix.as_bytes()) {
            attempt.ready_ms = Some(start.elapsed().as_millis());
        }
        guard(deadline)?;
        ensure!(Instant::now() < limit, "launch timeout");
        if done && err_done && group.leader_exited()? {
            break Ok(());
        }
        thread::sleep(
            Duration::from_millis(3).min(limit.saturating_duration_since(Instant::now())),
        );
    })();
    let status = group.stop().context("unconfirmed namespace cleanup")?;
    attempt.elapsed_ms = Some(start.elapsed().as_millis());
    attempt.exit_code = status.code();
    attempt.signal = status.signal();
    attempt.setup_bytes = stderr.len();
    attempt.setup_sha256 = Some(hex::encode(Sha256::digest(&stderr)));
    attempt.truncated = result.is_err();
    if stdout.starts_with(prefix.as_bytes()) {
        attempt.phase = Some(job.phase);
        stdout.drain(..prefix.len());
    } else if stdout.starts_with(b"prepare\n") {
        attempt.phase = Some("preparation");
        stdout.clear();
    }
    attempt.observed_bytes = stdout.len();
    attempt.observed_sha256 = Some(hex::encode(Sha256::digest(&stdout)));
    result?;
    ensure!(
        attempt.ready_ms.is_some(),
        "{}",
        if attempt.phase == Some("preparation") {
            "preparation failed"
        } else {
            "isolation or setup unavailable"
        }
    );
    ensure!(
        status.signal().is_none() && status.code().is_some_and(|code| code < 125),
        "aborted or unavailable runner"
    );
    Ok((stdout, stderr))
}
