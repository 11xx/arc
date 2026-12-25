use super::*;

#[derive(Serialize, Deserialize)]
pub(super) struct LockOwnerFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) role: Option<Role>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) pid_start_ticks: Option<u64>,
    pub(super) project: String,
    pub(super) change: String,
    pub(super) gate: String,
    pub(super) started_ns: Option<u64>,
}

pub(super) struct WaiterChild(Child);

impl WaiterChild {
    pub(super) fn spawn(lock_fd: RawFd) -> Result<Self> {
        let parent = std::process::id();
        #[allow(
            clippy::disallowed_methods,
            reason = "The Arc admission waiter owns supervision, not a project program."
        )]
        let mut command = crate::child_command::command(std::env::current_exe()?);
        command
            .arg(WAITER)
            .arg(lock_fd.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        // SAFETY: only async-signal-safe calls run before exec. The helper cannot
        // remain blocked after its launcher dies, including a death during spawn.
        unsafe {
            command.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0
                    || libc::getppid() != parent as i32
                    || libc::fcntl(lock_fd, libc::F_SETFD, 0) < 0
                {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        Ok(Self(
            command.spawn().context("cannot start exclusive wait")?,
        ))
    }

    pub(super) fn pipe_fd(&self) -> Result<RawFd> {
        self.0
            .stdout
            .as_ref()
            .map(AsRawFd::as_raw_fd)
            .context("exclusive wait pipe unavailable")
    }

    pub(super) fn wait_success(&mut self) -> Result<()> {
        anyhow::ensure!(self.0.wait()?.success(), "exclusive lock wait failed");
        Ok(())
    }
}

impl Drop for WaiterChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub(super) struct WatchSet {
    inotify: OwnedFd,
}

impl WatchSet {
    pub(super) fn arm(state_dir: &Path, lock_path: &Path) -> Result<Self> {
        // SAFETY: inotify_init1 takes flags only and returns a fresh descriptor.
        let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error()).context("cannot initialize inotify");
        }
        // SAFETY: inotify_init1 succeeded and returned an owned descriptor.
        let watch = Self {
            inotify: unsafe { OwnedFd::from_raw_fd(fd) },
        };
        watch.add(
            state_dir,
            libc::IN_MOVED_TO | libc::IN_CLOSE_WRITE | libc::IN_ATTRIB | libc::IN_DONT_FOLLOW,
        )?;
        watch.add(
            &receipts_dir(state_dir),
            libc::IN_MOVED_TO | libc::IN_DELETE | libc::IN_DONT_FOLLOW,
        )?;
        watch.add(
            &waiters_dir(state_dir),
            libc::IN_CLOSE_WRITE | libc::IN_DELETE | libc::IN_DONT_FOLLOW,
        )?;
        watch.add(
            &cancels_dir(state_dir),
            libc::IN_MOVED_TO | libc::IN_CREATE | libc::IN_DELETE | libc::IN_DONT_FOLLOW,
        )?;
        watch.add(
            lock_path,
            libc::IN_CLOSE_WRITE | libc::IN_MODIFY | libc::IN_DONT_FOLLOW,
        )?;
        Ok(watch)
    }

    fn add(&self, path: &Path, mask: u32) -> Result<()> {
        let cpath = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())
            .context("exclusive watch path contains NUL")?;
        // SAFETY: inotify fd is owned and cpath is NUL-terminated.
        if unsafe { libc::inotify_add_watch(self.inotify.as_raw_fd(), cpath.as_ptr(), mask) } < 0 {
            return Err(std::io::Error::last_os_error())
                .with_context(|| format!("cannot watch {}", path.display()));
        }
        Ok(())
    }

    pub(super) fn drain(&self) {
        let mut buf = [0_u8; 4096];
        loop {
            // SAFETY: non-blocking read into our local buffer from owned inotify fd.
            let n =
                unsafe { libc::read(self.inotify.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                break;
            }
        }
    }

    pub(super) fn as_raw_fd(&self) -> RawFd {
        self.inotify.as_raw_fd()
    }
}

pub(super) enum PollOutcome {
    LockReady,
    StateChanged,
    Timeout,
}

pub(super) fn poll_event_or_lock(
    inotify_fd: RawFd,
    lock_pipe_fd: Option<RawFd>,
    deadline: Instant,
) -> std::io::Result<PollOutcome> {
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(PollOutcome::Timeout);
        }
        let milliseconds = remaining
            .as_millis()
            .saturating_add(u128::from(
                !remaining.subsec_nanos().is_multiple_of(1_000_000),
            ))
            .min(i32::MAX as u128) as i32;
        let mut fds = [
            libc::pollfd {
                fd: inotify_fd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: lock_pipe_fd.unwrap_or(-1),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let count = if lock_pipe_fd.is_some() { 2 } else { 1 };
        // SAFETY: `fds` holds `count` initialized pollfd structs.
        let result = unsafe { libc::poll(fds.as_mut_ptr(), count, milliseconds) };
        if result > 0 {
            if lock_pipe_fd.is_some() && fds[1].revents != 0 {
                return Ok(PollOutcome::LockReady);
            }
            if fds[0].revents != 0 {
                return Ok(PollOutcome::StateChanged);
            }
            continue;
        }
        if result == 0 {
            if Instant::now() >= deadline {
                return Ok(PollOutcome::Timeout);
            }
            continue;
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted {
            return Err(error);
        }
        crate::interruption::check().map_err(std::io::Error::other)?;
    }
}
