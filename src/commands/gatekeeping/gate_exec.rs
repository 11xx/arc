use super::*;

/// The refusal for a verify that names nothing to run, with the choices that
/// would have run something and the declared gates `--all` covers.
pub(super) fn missing_selector(ctx: &Ctx, st: &state::ChangeState) -> String {
    let declared = ctx
        .declarations(st)
        .map(|declarations| declarations.gates.gates.keys().cloned().collect::<Vec<_>>());
    let gates = match declared {
        Ok(names) if names.is_empty() => "no gates are declared".to_string(),
        Ok(names) => format!("declared gates: {}", names.join(", ")),
        Err(_) => "the declared gates could not be read".to_string(),
    };
    format!(
        "nothing to run: pass --all for every declared gate, --gate <name> for one, or \
         --command <cmd> for an ad hoc check ({gates})"
    )
}

pub(super) fn nonempty_attestation_value(value: Option<String>, flag: &str) -> Result<String> {
    let value = value.with_context(|| format!("--attest requires {flag} <VALUE>"))?;
    let value = value.trim();
    if value.is_empty() {
        bail!("{flag} must not be empty");
    }
    Ok(value.to_owned())
}

pub(in crate::commands) struct GateRun {
    pub(in crate::commands) admission_expired: bool,
    pub(in crate::commands) status: ExitStatus,
    pub(in crate::commands) output_tail: Option<String>,
    pub(in crate::commands) output_artifact: Option<crate::verification_output::OutputArtifact>,
    pub(in crate::commands) timed_out: bool,
    pub(in crate::commands) timing: crate::verification_timing::VerificationTiming,
    pub(in crate::commands) intervals: crate::verification_timing::GateRunIntervals,
}

impl GateRun {
    fn not_admitted(wait_ms: u64, admission: Option<(u64, u64)>) -> Self {
        use std::os::unix::process::ExitStatusExt;
        Self {
            admission_expired: true,
            status: ExitStatus::from_raw(75 << 8),
            output_tail: None,
            output_artifact: None,
            timed_out: false,
            timing: crate::verification_timing::VerificationTiming {
                wait_ms: Some(wait_ms),
                ..Default::default()
            },
            intervals: crate::verification_timing::GateRunIntervals {
                admission,
                prepare: None,
                run: None,
            },
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(in crate::commands) fn run_gate_budgeted(
    cmd: &str,
    timings: Option<&str>,
    cwd: &Path,
    timeout: Option<Duration>,
    output_root: &Path,
    producing_store: &str,
    admission: Option<(&crate::exclusive::Request, &str, &str)>,
    env: &crate::gate_trailers::GateCommandEnv,
) -> Result<GateRun> {
    run_gate_budgeted_with_prep(
        cmd,
        timings,
        cwd,
        timeout,
        output_root,
        producing_store,
        admission,
        None,
        None,
        env,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run_gate_budgeted_with_prep(
    cmd: &str,
    timings: Option<&str>,
    cwd: &Path,
    timeout: Option<Duration>,
    output_root: &Path,
    producing_store: &str,
    admission: Option<(&crate::exclusive::Request, &str, &str)>,
    prepared: Option<&crate::warm_worktree::PreparedStorage>,
    pinned_cwd: Option<std::os::fd::RawFd>,
    env: &crate::gate_trailers::GateCommandEnv,
) -> Result<GateRun> {
    with_check_timings(timings, cwd, || {
        run_gate_with_capture(
            cmd,
            cwd,
            timeout,
            admission,
            prepared,
            pinned_cwd,
            env,
            || crate::verification_output::Capture::new(output_root, producing_store),
        )
    })
}

pub(in crate::commands) fn measure_gate(
    gate: &gates::Gate,
    name: &str,
    cwd: &Path,
) -> Result<GateRun> {
    let _confinement = crate::confinement::Scope::new(&gate.confine);
    let request = crate::exclusive::Request::for_gate(gate);
    let env = crate::gate_trailers::GateCommandEnv::for_gate(gate);
    with_check_timings(gate.timings.as_deref(), cwd, || {
        run_gate_with_capture(
            &gate.command,
            cwd,
            gate.execution_limit()?.0.map(Duration::from_millis),
            request
                .as_ref()
                .map(|request| (request, "measurement", name)),
            None,
            None,
            &env,
            crate::verification_output::Capture::transient,
        )
    })
}

pub(super) fn with_check_timings(
    timings: Option<&str>,
    cwd: &Path,
    run: impl FnOnce() -> Result<GateRun>,
) -> Result<GateRun> {
    let pending = timings.map(|name| crate::check_timings::Pending::begin(cwd, name));
    let mut run = run()?;
    if !run.admission_expired {
        if let Some((pending, name)) = pending.zip(timings) {
            let receipt = pending.finish(cwd, name);
            if let Some(error) = &receipt.error {
                eprintln!("check timings {name:?}: {error}; gate outcome is unchanged");
            }
            if receipt.dropped > 0 {
                eprintln!(
                    "check timings {name:?}: retained {} entries; dropped {}",
                    receipt.checks.len(),
                    receipt.dropped
                );
            }
            run.timing.check_timings = Some(Box::new(receipt));
        }
    }
    Ok(run)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run_gate_with_capture(
    cmd: &str,
    cwd: &Path,
    timeout: Option<Duration>,
    admission: Option<(&crate::exclusive::Request, &str, &str)>,
    prepared: Option<&crate::warm_worktree::PreparedStorage>,
    pinned_cwd: Option<std::os::fd::RawFd>,
    env: &crate::gate_trailers::GateCommandEnv,
    capture: impl FnOnce() -> crate::verification_output::Capture,
) -> Result<GateRun> {
    let (shell, wait_ms, admission_interval) = match admission {
        Some((request, change, gate)) => {
            let adm_start = crate::verification_timing::monotonic_ns();
            let (lock, wait_ms) = crate::exclusive::acquire(request, cwd, change, gate)?;
            let Some(lock) = lock else {
                let adm_end = crate::verification_timing::monotonic_ns();
                return Ok(GateRun::not_admitted(
                    wait_ms,
                    adm_start.zip(adm_end).filter(|(s, e)| e >= s),
                ));
            };
            let (shell, slot_wait_ms) = crate::slots::measured_shell_with_lock(cwd, Some(lock))?;
            let adm_end = crate::verification_timing::monotonic_ns();
            (
                shell,
                wait_ms + slot_wait_ms,
                adm_start.zip(adm_end).filter(|(s, e)| e >= s),
            )
        }
        None => {
            let adm_start = crate::verification_timing::monotonic_ns();
            let (shell, slot_wait_ms) = crate::slots::measured_shell(cwd)?;
            let adm_end = crate::verification_timing::monotonic_ns();
            let interval = (slot_wait_ms > 0)
                .then(|| adm_start.zip(adm_end).filter(|(s, e)| e >= s))
                .flatten();
            (shell, slot_wait_ms, interval)
        }
    };
    run_gate_in_shell(
        shell,
        wait_ms,
        admission_interval,
        cmd,
        cwd,
        timeout,
        prepared,
        pinned_cwd,
        env,
        capture,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run_gate_in_shell(
    mut shell: crate::slots::Shell,
    wait_ms: u64,
    admission_interval: Option<(u64, u64)>,
    cmd: &str,
    cwd: &Path,
    timeout: Option<Duration>,
    prepared: Option<&crate::warm_worktree::PreparedStorage>,
    pinned_cwd: Option<std::os::fd::RawFd>,
    env: &crate::gate_trailers::GateCommandEnv,
    capture: impl FnOnce() -> crate::verification_output::Capture,
) -> Result<GateRun> {
    let command = &mut shell.command;
    command
        .arg("-c")
        .arg(format!("exec 2>&1\n{cmd}"))
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .detached_session();
    if let Some(fd) = pinned_cwd {
        command.env_remove("PWD");
        // SAFETY: `fchdir` is async-signal-safe and `fd` remains open in the
        // parent across `spawn` (closing automatically on `execve` via CLOEXEC).
        unsafe {
            command.pre_exec(move || {
                if libc::fchdir(fd) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    } else {
        command.current_dir(cwd);
    }
    env.apply(command);
    let preparing = Instant::now();
    let prep_start = crate::verification_timing::monotonic_ns();
    let _preparation = if let Some(prepared) = prepared {
        prepared.configure(command);
        crate::warm_worktree::CommandLease::default()
    } else {
        crate::warm_worktree::prepare_command(command, cwd)?
    };
    let prep_end = crate::verification_timing::monotonic_ns();
    let prepare_ms = preparing.elapsed().as_millis() as u64;
    #[cfg(not(test))]
    let mut deadline = None;
    #[cfg(test)]
    let mut deadline = timeout.and_then(|limit| Instant::now().checked_add(limit));
    let _watch = crate::interruption::Watch::start().context("cannot watch for interruption")?;
    crate::interruption::check()?;
    #[cfg(debug_assertions)]
    crate::import_authorization::test_rendezvous("gate-before-launch")?;
    shell.check_exclusive_cancelled()?;
    let mut work_conditions = crate::gate_work::conditions_before_spawn();
    let arc_cpu_before = crate::gate_work::arc_cpu();
    let mut child = shell.spawn().context("failed to run gate command")?;
    let stdout = child
        .child()
        .stdout
        .take()
        .context("gate output pipe unavailable")?;
    let (reader_done_tx, reader_done_rx) = mpsc::sync_channel(1);
    let capture = capture();
    let reader = thread::spawn(move || {
        capture.read_with_notify(stdout, || {
            let _ = reader_done_tx.send(());
        })
    });

    #[cfg(debug_assertions)]
    crate::import_authorization::test_rendezvous("gate-command-spawned")?;
    let mut exited = false;
    let mut reader_done = false;
    let timed_out = loop {
        if !exited {
            exited = child
                .leader_exited()
                .context("failed to wait for gate command")?;
        }
        if deadline.is_none() {
            if let (Some(limit), Some(start_ns), Some(now_ns)) = (
                timeout,
                child.observation.started_ns,
                crate::verification_timing::monotonic_ns(),
            ) {
                let elapsed = Duration::from_nanos(now_ns.saturating_sub(start_ns));
                deadline = Some(
                    Instant::now()
                        .checked_add(limit.saturating_sub(elapsed))
                        .context("gate timeout is too large")?,
                );
            }
        }
        if !reader_done {
            reader_done = match reader_done_rx.try_recv() {
                Ok(()) | Err(TryRecvError::Disconnected) => true,
                Err(TryRecvError::Empty) => false,
            };
        }
        if (exited && reader_done)
            || crate::interruption::check().is_err()
            || child.is_exclusive_cancelled_fast()
        {
            break false;
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            break true;
        }
        thread::sleep(Duration::from_millis(10));
    };
    let status = child
        .stop()
        .context("failed to stop the gate's process group")?;
    let finished_ns = crate::verification_timing::monotonic_ns();
    crate::interruption::check()?;
    child.check_exclusive_cancelled()?;

    let (output, output_artifact) = join_before_deadline(reader, deadline, "gate output reader")?
        .transpose()
        .context("failed to read gate output")?
        .map(|(output, artifact)| (output, Some(artifact)))
        .unwrap_or_default();
    let output_tail = (!output.is_empty()).then(|| String::from_utf8_lossy(&output).into_owned());
    let mut timing = child.observation.timing.clone();
    work_conditions.invocation_cpu_ms = crate::gate_work::cpu_during(arc_cpu_before, &timing);
    crate::gate_work::record_tree_cpu(&timing);
    timing.work_conditions = Some(Box::new(work_conditions));
    timing.wait_ms = Some(wait_ms);
    timing.prepare_ms = Some(prepare_ms);
    timing.run_ms = child
        .observation
        .started_ns
        .zip(finished_ns)
        .and_then(|(start, end)| end.checked_sub(start))
        .map(|ns| ns / 1_000_000);
    #[cfg(debug_assertions)]
    if let Ok(raw) = std::env::var("ARC_TEST_COMMAND_RUN_MS") {
        timing.run_ms = Some(raw.parse().context("invalid test command run_ms")?);
        timing.instructions = None;
        timing.host_busy_ms = None;
        timing.host_capacity_ms = None;
    }
    crate::gate_work::test_observations(&mut timing)?;
    let run_interval = child
        .observation
        .started_ns
        .zip(finished_ns)
        .filter(|(start, end)| end >= start);
    let prepare_interval = prep_start.zip(prep_end).filter(|(start, end)| end >= start);
    Ok(GateRun {
        admission_expired: false,
        status,
        output_tail,
        output_artifact,
        timed_out,
        timing,
        intervals: crate::verification_timing::GateRunIntervals {
            admission: admission_interval,
            prepare: prepare_interval,
            run: run_interval,
        },
    })
}
