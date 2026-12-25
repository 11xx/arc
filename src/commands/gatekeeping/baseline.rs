use super::*;

/// Turn `--falsified-by`/`--predicted` into the reference that will be
/// recorded, or refuse.
///
/// The reference binds to the failure's original recorded revision. Resolve
/// it before running the command; append replays against the locked ledger.
pub(super) fn resolve_falsification(
    store: &Store,
    change_id: &str,
    gate: Option<&str>,
    command: &str,
    falsified_by: Option<(String, String)>,
) -> Result<Option<Falsification>> {
    let Some((event_id, predicted_reason)) = falsified_by else {
        return Ok(None);
    };
    let state = state::reduce_with_repository(
        &store.load_events(change_id)?,
        &store.rewrites()?,
        &store.repository_events()?,
    )?;
    let revision = state
        .verifications
        .iter()
        .find(|entry| entry.event_id == event_id)
        .map(|entry| entry.revision.clone())
        .unwrap_or_default();
    let falsification = Falsification {
        event_id,
        revision,
        predicted_reason,
    };
    match state::falsification_mismatch(&state.verifications, gate, command, &falsification) {
        Some(mismatch) => bail!("--falsified-by {mismatch}"),
        None => Ok(Some(falsification)),
    }
}

/// The environment identity a gate's declared probe yields, when it declares
/// one and the probe answered. A cached `None` is a probe that could not
/// answer; it is not rerun for every gate that shares it.
pub(in crate::commands) type DeclaredEnvironments = BTreeMap<(String, Option<u64>), Option<String>>;

pub(in crate::commands) fn declared_environment<'a>(
    identities: &'a DeclaredEnvironments,
    gate: &gates::Gate,
) -> Option<&'a str> {
    gate.environment
        .as_deref()
        .and_then(|probe| identities.get(&(probe.to_owned(), gate.timeout)))
        .and_then(|identity| identity.as_deref())
}

/// Read every distinct declared probe once, keyed by its command and the
/// bound it runs under.
///
/// Gates sharing one probe describe one environment, so the command runs once;
/// the identities are read before any gate runs, so a probe that cannot answer
/// is reported before the batch records anything, and its gates then record
/// evidence that names no environment.
pub(in crate::commands) fn gate_environments<'a>(
    cwd: &Path,
    gates: impl Iterator<Item = (&'a str, &'a gates::Gate)>,
) -> Result<DeclaredEnvironments> {
    gate_environments_with_prepared(cwd, gates, None)
}

pub(super) fn gate_environments_with_prepared<'a>(
    cwd: &Path,
    gates: impl Iterator<Item = (&'a str, &'a gates::Gate)>,
    prepared: Option<&crate::warm_worktree::PreparedStorage>,
) -> Result<DeclaredEnvironments> {
    let mut identities = DeclaredEnvironments::new();
    for (name, gate) in gates {
        let _confinement = crate::confinement::Scope::new(&gate.confine);
        let Some(probe) = gate.environment.as_deref() else {
            continue;
        };
        let key = (probe.to_owned(), gate.timeout);
        if identities.contains_key(&key) {
            continue;
        }
        let run = gates::environment_probe_with_prepared(cwd, probe, gate.timeout, prepared, None)?;
        if let Some(failure) = &run.failure {
            eprintln!(
                "warning: environment probe {probe:?} for gate {name:?} yielded no identity: {}",
                failure.describe()
            );
        }
        identities.insert(key, run.identity);
    }
    Ok(identities)
}

pub(super) fn create_baseline_checkout(
    ctx: &Ctx,
    slug: &str,
    base: &str,
    probe: &str,
    brief_version: usize,
) -> Result<PathBuf> {
    let name = format!(
        "baseline-{slug}-{}-{}",
        &base[..base.len().min(8)],
        ulid::Ulid::new()
    );
    let chosen = super::super::lifecycle::worktree_path_for(&ctx.cwd, &name)?;
    let absolute = config::resolved(&gitio::toplevel(&ctx.cwd)?.join(chosen));
    let mut path = PathBuf::new();
    for component in absolute.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                path.pop();
            }
            component => path.push(component.as_os_str()),
        }
    }
    let quoted_path = crate::context::shell_quote(&path.display().to_string());
    let mut allocation_attempted = false;
    let creation = (|| -> Result<()> {
        if let Some(prefix) = ctx.excluded_by_sandbox(&path)? {
            bail!(
                "{} lies outside the sandbox at {}",
                path.display(),
                prefix.display()
            );
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("cannot create {}", parent.display()))?;
        }
        crate::worktree_usage::report_root_free(&path);
        if path.exists() {
            bail!("scratch path {} already exists", path.display());
        }
        allocation_attempted = true;
        gitio::git(
            &ctx.cwd,
            &[
                "worktree",
                "add",
                "--detach",
                path.to_str().context("non-UTF8 worktree path")?,
                base,
            ],
        )?;
        Ok(())
    })();
    if let Err(error) = creation {
        if allocation_attempted {
            let mut cleanup_command = format!("git worktree remove --force --force {quoted_path}");
            let cleanup = (|| -> Result<()> {
                let registered = gitio::worktree_inventory(&ctx.cwd)?
                    .iter()
                    .any(|entry| entry.path == path);
                if registered {
                    gitio::remove_worktree(&ctx.cwd, &path, true)?;
                } else if path.exists() {
                    cleanup_command = format!("rm -rf -- {quoted_path}");
                    std::fs::remove_dir_all(&path)
                        .with_context(|| format!("cannot remove {}", path.display()))?;
                }
                let registrations = gitio::common_dir(&ctx.cwd)?.join("worktrees");
                if registrations.is_dir() {
                    for entry in std::fs::read_dir(&registrations)? {
                        let entry = entry?;
                        if !entry.file_type()?.is_dir() {
                            continue;
                        }
                        let admin = entry.path();
                        let gitdir = match std::fs::read_to_string(admin.join("gitdir")) {
                            Ok(gitdir) => gitdir,
                            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                            Err(error) => return Err(error.into()),
                        };
                        if Path::new(gitdir.trim()) == path.join(".git") {
                            cleanup_command = format!(
                                "rm -rf -- {}",
                                crate::context::shell_quote(&admin.display().to_string())
                            );
                            std::fs::remove_dir_all(&admin)
                                .with_context(|| format!("cannot remove {}", admin.display()))?;
                        }
                    }
                }
                cleanup_command = format!("git worktree remove --force --force {quoted_path}");
                if gitio::worktree_inventory(&ctx.cwd)?
                    .iter()
                    .any(|entry| entry.path == path)
                {
                    bail!("worktree registration remains for {}", path.display());
                }
                Ok(())
            })();
            if let Err(cleanup) = cleanup {
                bail!(
                    "cannot create baseline scratch checkout {}: {error:#}
allocation retained: {cleanup:#}
cleanup: {cleanup_command}",
                    path.display()
                );
            }
        }
        bail!(
            "cannot create baseline scratch checkout {}: {error:#}
manual recipe:
git worktree add --detach {quoted_path} {base}
(cd {quoted_path} && arc verify {} --probe {} --brief-version {brief_version} --probe-phase baseline)
git worktree remove --force {quoted_path}",
            path.display(),
            crate::context::shell_quote(slug),
            crate::context::shell_quote(probe)
        );
    }
    eprintln!("baseline scratch checkout: {}", path.display());
    Ok(path)
}

/// Resolve the HEAD blobs to overlay onto a baseline scratch checkout.
///
/// Explicit `overlay_paths` on the probe take precedence and refuse cleanly if
/// any declared path is absent or non-regular at `head`. When the probe
/// declares no explicit `overlay_paths` and `[probes].test_paths` globs are
/// configured, changed paths between `base` and `head` matching those globs
/// that exist as regular files at `head` are overlaid.
pub(super) fn prepare_baseline_overlays(
    cwd: &Path,
    declaration: &crate::model::AcceptanceProbe,
    test_paths: &[String],
    base: &str,
    head: &str,
) -> Result<Vec<(String, u32, Vec<u8>)>> {
    let mut prepared = Vec::new();
    if !declaration.overlay_paths.is_empty() {
        for raw_path in &declaration.overlay_paths {
            let path = crate::model::validate_overlay_path(raw_path)?;
            let Some((mode, bytes)) = gitio::regular_blob_bytes(cwd, head, &path)? else {
                bail!(
                    "overlay path {path:?} for probe {:?} does not exist at HEAD {}",
                    declaration.name,
                    render::short_sha(head)
                );
            };
            prepared.push((path, mode, bytes));
        }
        return Ok(prepared);
    }
    if test_paths.is_empty() {
        return Ok(prepared);
    }
    let mut matched: Vec<String> = gitio::changed_paths(cwd, base, head)?
        .into_iter()
        .filter(|path| {
            test_paths
                .iter()
                .any(|pattern| crate::policy::glob_match(pattern, path))
        })
        .collect();
    matched.sort();
    matched.dedup();
    for raw_path in matched {
        let Ok(path) = crate::model::validate_overlay_path(&raw_path) else {
            continue;
        };
        if let Ok(Some((mode, bytes))) = gitio::regular_blob_bytes(cwd, head, &path) {
            prepared.push((path, mode, bytes));
        }
    }
    Ok(prepared)
}

/// Write prepared HEAD blobs into the detached baseline scratch checkout,
/// creating parent directories as needed and never following symlinks outside
/// the scratch directory.
pub(super) fn apply_baseline_overlays(
    scratch_path: &Path,
    overlays: &[(String, u32, Vec<u8>)],
) -> Result<()> {
    for (rel_path, mode, bytes) in overlays {
        let mut cursor = scratch_path.to_path_buf();
        let segments: Vec<&str> = rel_path.split('/').collect();
        for segment in &segments[..segments.len().saturating_sub(1)] {
            cursor.push(segment);
            if let Ok(meta) = std::fs::symlink_metadata(&cursor) {
                if meta.file_type().is_symlink() {
                    bail!(
                        "cannot overlay {rel_path:?}: ancestor {} in scratch checkout is a symlink",
                        cursor.display()
                    );
                }
            }
        }
        let target = scratch_path.join(rel_path);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).with_context(|| {
                format!(
                    "cannot create overlay parent directory {}",
                    parent.display()
                )
            })?;
        }
        if let Ok(meta) = std::fs::symlink_metadata(&target) {
            if meta.file_type().is_symlink() {
                std::fs::remove_file(&target).with_context(|| {
                    format!(
                        "cannot replace symlink at overlay target {}",
                        target.display()
                    )
                })?;
            }
        }
        std::fs::write(&target, bytes)
            .with_context(|| format!("cannot write overlaid file {}", target.display()))?;
        #[cfg(unix)]
        if *mode == 0o100755 {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755))
                .with_context(|| format!("cannot set executable mode on {}", target.display()))?;
        }
    }
    Ok(())
}

/// Read combined stdout/stderr captured for a run (bounded to 512 KiB plus any
/// trailing bytes from `output_tail`), falling back to `output_tail` when no
/// artifact file is present.
pub(super) fn read_captured_output(
    output_root: &Path,
    artifact: Option<&crate::verification_output::OutputArtifact>,
    output_tail: Option<&str>,
) -> String {
    const MAX_INSPECT_BYTES: usize = 512 * 1024;
    if let Some(rel) = artifact.and_then(|a| a.path.as_deref()) {
        let path = output_root.join(rel);
        if let Ok(file) = std::fs::File::open(&path) {
            use std::io::Read;
            let mut buf = Vec::new();
            if file
                .take(MAX_INSPECT_BYTES as u64)
                .read_to_end(&mut buf)
                .is_ok()
            {
                let mut text = String::from_utf8_lossy(&buf).into_owned();
                if let Some(tail) = output_tail {
                    if buf.len() == MAX_INSPECT_BYTES {
                        text.push('\n');
                        text.push_str(tail);
                    }
                }
                return text;
            }
        }
    }
    output_tail.unwrap_or_default().to_string()
}

/// Inspect baseline probe output to guard against non-discriminating runs:
/// - `base-compile-error`: when an overlay is active and the baseline fails to
///   compile or import against base without executing a failing test assertion.
/// - `zero-tests`: when test-runner output shows zero tests executed and no
///   positive evidence of any executed test.
///
/// Custom shell probes without runner markers return `None`, and runs with
/// positive failing test evidence return `None` so genuine failures discharge.
pub(super) fn classify_baseline_inconclusive(
    output: &str,
    result: VerifyResult,
    overlay_active: bool,
) -> Option<&'static str> {
    if output.is_empty() {
        return None;
    }
    let clean = strip_ansi(output);
    if overlay_active
        && result == VerifyResult::Fail
        && !has_failing_test_evidence(&clean)
        && has_compile_or_import_error(&clean)
    {
        return Some("base-compile-error");
    }
    if !has_executed_test_evidence(&clean) && has_zero_tests_marker(&clean) {
        return Some("zero-tests");
    }
    None
}

pub(super) fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for c in chars.by_ref() {
                if ('@'..='~').contains(&c) {
                    break;
                }
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// True when `suffix` appears in `line` immediately preceded by a positive
/// decimal integer (`>= 1`) bounded on the left by start-of-string or a
/// non-alphanumeric separator.
pub(super) fn has_positive_count_before(line: &str, suffix: &str) -> bool {
    let bytes = line.as_bytes();
    let mut offset = 0;
    while let Some(pos) = line[offset..].find(suffix) {
        let abs = offset + pos;
        let mut start = abs;
        while start > 0 && bytes[start - 1].is_ascii_digit() {
            start -= 1;
        }
        if start < abs {
            let left_ok = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
            if left_ok {
                if let Ok(value) = line[start..abs].parse::<u64>() {
                    if value > 0 {
                        return true;
                    }
                }
            }
        }
        offset = abs + suffix.len();
    }
    false
}

pub(super) fn has_failing_test_evidence(clean: &str) -> bool {
    for line in clean.lines() {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("test ") && lower.ends_with("... failed") {
            return true;
        }
        if lower.contains("test result: failed") && has_positive_count_before(&lower, " failed") {
            return true;
        }
        if trimmed.starts_with("FAIL [") || trimmed.starts_with("--- FAIL:") {
            return true;
        }
        if trimmed.starts_with("FAILED ") && trimmed.contains("::") {
            return true;
        }
        if lower.contains(" failed")
            && (lower.contains(" in ") || lower.contains(" passed") || lower.contains("===="))
            && has_positive_count_before(&lower, " failed")
        {
            return true;
        }
        if lower.starts_with("tests:") && has_positive_count_before(&lower, " failed") {
            return true;
        }
        if has_positive_count_before(&lower, " failing") {
            return true;
        }
    }
    false
}

pub(super) fn has_executed_test_evidence(clean: &str) -> bool {
    if has_failing_test_evidence(clean) {
        return true;
    }
    for line in clean.lines() {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("running ") && has_positive_count_before(&lower, " test") {
            return true;
        }
        if lower.contains("test result:")
            && (has_positive_count_before(&lower, " passed")
                || has_positive_count_before(&lower, " failed"))
        {
            return true;
        }
        if lower.starts_with("test ") && lower.ends_with("... ok") {
            return true;
        }
        if trimmed.starts_with("=== RUN ")
            || trimmed.starts_with("--- PASS:")
            || trimmed.starts_with("PASS [")
        {
            return true;
        }
        if has_positive_count_before(&lower, " tests run")
            || has_positive_count_before(&lower, " test run")
        {
            return true;
        }
        if trimmed.starts_with("PASSED ") && trimmed.contains("::") {
            return true;
        }
        if lower.contains(" passed")
            && (lower.contains(" in ") || lower.contains("===="))
            && has_positive_count_before(&lower, " passed")
        {
            return true;
        }
        if lower.starts_with("tests:") && has_positive_count_before(&lower, " passed") {
            return true;
        }
        if has_positive_count_before(&lower, " passing") {
            return true;
        }
    }
    false
}

pub(super) fn has_zero_tests_marker(clean: &str) -> bool {
    let lower = clean.to_ascii_lowercase();
    const MARKERS: &[&str] = &[
        "running 0 tests",
        "0 passed; 0 failed",
        "error: no test target named",
        "collected 0 items",
        "no tests ran",
        "/ 0 selected",
        "[no test files]",
        "no tests to run",
        "no tests found",
        "no test files found",
        "0 tests run",
        "0 tests executed",
        "matched no tests",
        "no tests matched",
        "no tests were run",
    ];
    MARKERS.iter().any(|marker| lower.contains(marker))
}

pub(super) fn has_compile_or_import_error(clean: &str) -> bool {
    let lower = clean.to_ascii_lowercase();
    clean.contains("error[E0")
        || lower.contains("could not compile")
        || clean.contains("ImportError")
        || clean.contains("ModuleNotFoundError")
        || clean.contains("TS23")
        || clean.contains("Cannot find module")
        || clean.contains("ERR_MODULE_NOT_FOUND")
        || lower.contains("[build failed]")
        || clean.contains("undefined:")
}

pub(super) fn attach_work_reference(
    references: &mut crate::gate_work::References,
    store: &Store,
    cwd: &Path,
    item: &mut CompletedVerification,
) -> Result<()> {
    if item.attested {
        return Ok(());
    }
    if let Some(identity) = item.timing.work_identity.as_deref().cloned() {
        item.timing.work_tree = item.tested_tree.as_ref().map(|tree| {
            Box::new(crate::gate_work::Tree {
                tree: tree.clone(),
                revision: Some(item.revision.clone()),
                clean: item.worktree_dirty == Some(false),
                unmoved: !item.tree_moved,
                parallel_probe: item.parallel_batch || item.worktree_dirty.is_none(),
            })
        });
        references.attach(
            store,
            cwd,
            identity,
            item.timing.budget_at_run.as_ref().and_then(|b| b.budget_ms),
            &mut item.timing,
        )?;
        if let Some(budget) = &item.timing.budget_at_run {
            let outcome =
                verification_execution_outcome(item.probe.as_ref(), item.result, item.timed_out);
            let mode = budget
                .budget_mode
                .unwrap_or(crate::gate_budget::BudgetMode::Legacy);
            item.timing.budget_at_run = Some(Box::new(
                crate::gate_budget::decide_destination(
                    outcome,
                    &crate::gate_budget::DestinationBudgetPolicy {
                        budget_ms: budget.budget_ms,
                        budget_sources: &budget.sources,
                        mode,
                        mode_sources: &[],
                        surface: crate::gate_budget::BudgetSurface::Integration,
                        suspension: budget.suspension.as_deref(),
                    },
                    &item.timing,
                )
                .to_judgement(),
            ));
        }
    }
    Ok(())
}
