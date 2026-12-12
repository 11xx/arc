//! The preview and the executor share the same plan constructor. Only local
//! destination declarations select programs. Output is transient evidence.
mod isolated;

use super::{compare::checks, *};
use crate::base_pass::digest;
use anyhow::ensure;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs;

const SCHEMA: &str = "arc-gate-pair/1";
const OUTPUT: usize = 65536;
const SOURCE: u64 = 16 << 20;
const FILES: usize = 256;
const SCRATCH: u64 = 8 << 20;
const TTL: i64 = 300;

#[derive(Serialize)]
pub struct PairSelection {
    pub change: String,
    pub gate: String,
    pub checks: bool,
    pub check: Vec<String>,
    pub after: Option<String>,
    pub seconds: u64,
}

#[derive(Serialize)]
struct Subject {
    revision: String,
    tree: String,
    bytes: u64,
    count: usize,
    toolchain: [Option<String>; 3],
    runner: Option<String>,
    #[serde(skip)]
    files: BTreeMap<String, (String, u64, bool)>,
}

impl Subject {
    fn read(cwd: &Path, revision: &str, runner: Option<&str>, deadline: Instant) -> Result<Self> {
        ensure!(
            gitio::held_commit(cwd, revision)?,
            "expected a local commit"
        );
        let tree = gitio::commit_tree(cwd, revision)?;
        let entries = isolated::inventory(cwd, &tree, deadline)?;
        let mut files = BTreeMap::new();
        let mut bytes = 0u64;
        for entry in std::str::from_utf8(&entries)?.split_terminator('\0') {
            let (info, path) = entry.split_once('\t').context("invalid tree entry")?;
            let fields: Vec<_> = info.split_whitespace().collect();
            let [mode, "blob", oid, size] = fields.as_slice() else {
                bail!("non-file input unsupported");
            };
            ensure!(
                matches!(*mode, "100644" | "100755")
                    && gitio::is_full_object_id(oid)
                    && path.len() <= 512
                    && path.split('/').count() <= 16
                    && path
                        .split('/')
                        .all(|c| !matches!(c, "" | "." | "..") && !c.eq_ignore_ascii_case(".git")),
                "only regular source paths supported"
            );
            let size = size.parse::<u64>()?;
            ensure!(
                files.len() < FILES && size <= SOURCE - bytes,
                "source cap exceeded"
            );
            bytes += size;
            ensure!(
                files
                    .insert(path.to_owned(), (oid.to_string(), size, *mode == "100755"))
                    .is_none(),
                "duplicate path"
            );
        }
        let toolchain = ["rust-toolchain", "rust-toolchain.toml", "Cargo.lock"]
            .map(|name| files.get(name).map(|f| f.0.clone()));
        let runner = runner
            .map(|name| {
                files
                    .get(name)
                    .filter(|f| f.2)
                    .map(|f| f.0.clone())
                    .context("unavailable standalone runner")
            })
            .transpose()?;
        Ok(Self {
            revision: revision.into(),
            tree,
            count: files.len(),
            files,
            bytes,
            toolchain,
            runner,
        })
    }
}

struct Plan {
    basis: Value,
    subjects: [Subject; 2],
    gate: gates::Gate,
    prepare: Option<(String, u64)>,
    limit: Duration,
    jobs: Vec<Job>,
}

#[derive(Serialize, Clone)]
struct Job {
    side: usize,
    phase: &'static str,
    names: Vec<String>,
}

fn name_valid(name: &str) -> bool {
    checks::token(name)
        && name
            .split("::")
            .all(|part| !part.is_empty() && !part.contains(':') && !part.starts_with('-'))
}

fn plan(ctx: &Ctx, selection: &PairSelection, deadline: Instant) -> Result<Plan> {
    let root = gitio::toplevel(&ctx.cwd)?;
    let cwd = root.as_path();
    ensure!(
        ["GIT_GRAFT_FILE", "GIT_REPLACE_REF_BASE", "GIT_SHALLOW_FILE"]
            .iter()
            .all(|k| std::env::var_os(k).is_none()),
        "substituted ancestry unsupported"
    );
    gitio::forget_answers();
    let store = Store::discover_existing_for_reading(cwd)?.context("local ledger required")?;
    let id = store.resolve_change(&selection.change)?;
    let read = store.read()?;
    let events = read.events(&id)?;
    ensure!(
        events
            .iter()
            .all(|event| event.repository_id == store.repository_id),
        "foreign events unsupported"
    );
    let state = read.project(&events)?;
    let ps = state.latest_patchset().context("snapshot required")?;
    ensure!(
        !state.is_closed()
            && ps.head == gitio::branch_head(cwd, &state.branch)?
            && ps.approved_head == ps.head,
        "patchset head moved or change closed"
    );
    ensure!(
        gitio::primary_worktree_branch(cwd)?.as_ref() == Some(&state.target_branch)
            && state.branch != state.target_branch,
        "target must be the local primary branch"
    );
    let target = gitio::branch_head(cwd, &state.target_branch)?;
    ensure!(
        gitio::git(cwd, &["rev-parse", "--is-shallow-repository"])? == "false"
            && gitio::git(
                cwd,
                &["for-each-ref", "--format=%(refname)", "refs/replace/"]
            )?
            .is_empty()
            && !gitio::common_dir(cwd)?.join("info/grafts").try_exists()?,
        "shallow or replaced history unsupported"
    );
    for revision in [&target, &ps.base, &ps.head] {
        ensure!(gitio::is_full_object_id(revision), "missing local commit");
        let entries = gitio::git(
            cwd,
            &[
                "ls-tree",
                "-l",
                revision,
                "--",
                ".arc/gates.toml",
                ".arc/worktrees.toml",
                ".arc/policy.toml",
            ],
        )?;
        for entry in entries.lines() {
            let size = entry
                .split_whitespace()
                .nth(3)
                .context("invalid metadata entry")?
                .parse::<u64>()?;
            ensure!(size <= 65536, "oversized declaration");
        }
    }
    let mut declared = gates::load_at(cwd, &target)?;
    ensure!(
        declared
            .required_for(&state.profile)
            .iter()
            .any(|(name, _)| **name == selection.gate),
        "no matching destination integration gate"
    );
    for revision in [&ps.base, &ps.head] {
        for path in [".arc/gates.toml", ".arc/worktrees.toml"] {
            ensure!(
                gitio::regular_blob_bytes(cwd, revision, path)?
                    == gitio::regular_blob_bytes(cwd, &target, path)?,
                "destination declaration mismatch at {path}"
            );
        }
        let trailers = crate::gate_trailers::read_range(cwd, &target, revision)
            .map_err(|_| anyhow::anyhow!("invalid gate trailers"))?;
        ensure!(trailers.is_empty(), "trailer inputs unsupported");
    }
    declared.ensure_runnable(Some(&[&selection.gate]))?;
    let gate = declared
        .gates
        .remove(&selection.gate)
        .context("undeclared gate")?;
    ensure!(
        gate.binds.is_tree()
            && gate.selector.is_none()
            && gate.invariants.is_none()
            && !gate.concurrent,
        "requires a standalone tree gate without selectors or invariant inputs"
    );
    ensure!(
        gate.confine.as_ref().is_none_or(|c| c.writes.is_empty()),
        "declared writable roots unsupported"
    );
    let prepare = crate::warm_worktree::disposable_preparation(
        &gitio::file_at(cwd, &target, ".arc/worktrees.toml")?.unwrap_or_default(),
    )?;
    ensure!(selection.check.len() <= 2, "at most two exact checks");
    let mut names = Vec::new();
    let mut harness = None;
    for key in &selection.check {
        let (target, name) = key
            .split_once(':')
            .context("expected unit:NAME or cli:NAME")?;
        ensure!(
            matches!(target, "cli" | "unit")
                && name_valid(name)
                && harness.is_none_or(|h| h == target)
                && !names.iter().any(|other| other == name),
            "invalid, duplicate or mixed target check"
        );
        harness = Some(target);
        names.push(name.to_owned());
    }
    let runner = if !names.is_empty() {
        if let Some(after) = selection.after.as_deref() {
            ensure!(
                name_valid(after) && !names.iter().any(|n| n == after),
                "invalid or duplicate predecessor"
            );
        }
        Some(
            gate.command
                .strip_prefix("./")
                .filter(|path| {
                    path.bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"/._-".contains(&c))
                })
                .context("requires standalone ./PATH libtest runner")?,
        )
    } else {
        None
    };
    let subjects = [
        Subject::read(cwd, &ps.base, runner, deadline)?,
        Subject::read(cwd, &ps.head, runner, deadline)?,
    ];
    let mut jobs = vec![];
    for side in 0..2 {
        if gate.environment.is_some() {
            jobs.push(Job {
                side,
                phase: "environment",
                names: vec![],
            });
        }
        jobs.push(Job {
            side,
            phase: "gate",
            names: names.clone(),
        });
        if let Some(after) = &selection.after {
            jobs.push(Job {
                side,
                phase: "order",
                names: std::iter::once(after.clone())
                    .chain(names.clone())
                    .collect(),
            });
        }
    }
    let limit = Duration::from_millis(gate.execution_limit()?.0.unwrap_or(u64::MAX))
        .min(Duration::from_secs(selection.seconds))
        .min(Duration::from_secs(
            prepare.as_ref().map_or(selection.seconds, |p| p.1),
        ));
    let admission = crate::exclusive::Request::for_gate(&gate)
        .map(|r| r.admission.min(Duration::from_secs(1)).as_millis());
    let account = crate::config::sandbox()?.unwrap_or(crate::config::real_home()?);
    let common = gitio::common_dir(cwd)?;
    let basis = json!({
        "checkout":digest(&common.to_str().context("non-UTF-8 repository")?),
        "account":digest(&account.to_str().context("non-UTF-8 account")?), "declared_by":gate.declared_by,
        "selection":selection, "repository":store.repository_id, "change":id, "profile":state.profile,
        "patchset":ps.id, "branch":state.branch, "destination":state.target_branch, "target":target,
        "subjects": subjects,
        "declaration": gates::declaration_value(&gate),
        "budget_ms":gate.effective_budget(),
        "exclusive":gate.exclusive,
        "admission_ms":admission,
        "declared_admission_ms":gate.admission.map(|d|d.as_millis()),
        "preparation":prepare,
        "tools": isolated::tools()?, "jobs":jobs, "runner_args":harness.map(|_| ["--exact","--test-threads=1"]),
        "limits":{
            "serial":1, "retries":0, "jobs":jobs.len(),
            "preparations": if prepare.is_some() {jobs.len()} else {0},
            "seconds":selection.seconds, "launch_ms":limit.as_millis(),
            "output_bytes_per_launch":OUTPUT, "scratch_bytes_per_launch":SCRATCH,
            "source_bytes":SOURCE, "files":FILES, "threads":1, "process_limit":64,
            "address_bytes_per_process":536870912
        },
        "isolation":"read-only /src and /usr, disposable /tmp, offline, no Git metadata",
        "unknown":["seed","test-definition","cache-warmth","tree-cpu","instructions","peak-scratch"]
    });
    Ok(Plan {
        basis,
        subjects,
        gate,
        prepare,
        limit,
        jobs,
    })
}

#[derive(Serialize, Default)]
struct Attempt {
    status: &'static str,
    reason: Option<String>,
    elapsed_ms: Option<u128>,
    phase: Option<&'static str>,
    ready_ms: Option<u128>,
    exit_code: Option<i32>,
    signal: Option<i32>,
    observed_bytes: usize,
    observed_sha256: Option<String>,
    setup_bytes: usize,
    setup_sha256: Option<String>,
    truncated: bool,
    order: Vec<String>,
    outcomes: Vec<String>,
    load_average: Option<[f64; 3]>,
}

#[derive(Serialize)]
struct Report {
    schema: &'static str,
    preview: bool,
    basis: Value,
    token: Option<String>,
    attempts: Vec<Attempt>,
    wait_ms: u128,
    elapsed_ms: u128,
    stop: Option<String>,
    comparison: &'static str,
    reasons: Vec<&'static str>,
    order_sensitive: Vec<usize>,
    checks: Option<checks::Report>,
}

impl Report {
    fn render(&self) -> Result<()> {
        println!(
            "Private diagnostic. No verification or clearance.\n{}",
            serde_json::to_string_pretty(&self.basis)?
        );
        if let Some(token) = &self.token {
            println!("Review these inputs. Repeat the selection with --execute {token}");
        }
        for (index, attempt) in self.attempts.iter().enumerate() {
            println!("job {}  {}", index + 1, serde_json::to_string(attempt)?);
        }
        if let Some(stop) = &self.stop {
            println!("stopped: {stop}");
        }
        if let Some(checks) = &self.checks {
            checks.render();
        }
        println!(
            "{}  {}  order-sensitive sides {:?}  wait {} ms  elapsed {} ms",
            self.comparison,
            self.reasons.join(", "),
            self.order_sensitive,
            self.wait_ms,
            self.elapsed_ms
        );
        Ok(())
    }
}

fn token(basis: &Value, issued: i64) -> String {
    format!("{issued}:{}", digest(&(SCHEMA, issued, basis)))
}

fn guard(deadline: Instant) -> Result<()> {
    crate::interruption::check()?;
    ensure!(Instant::now() < deadline, "deadline");
    Ok(())
}

pub fn gate_pair(
    ctx: &Ctx,
    selection: PairSelection,
    execute: Option<&str>,
    json: bool,
) -> Result<i32> {
    let _watch = crate::interruption::Watch::start()?;
    let start = Instant::now();
    let deadline = start + Duration::from_secs(selection.seconds);
    let mut report = Report {
        schema: SCHEMA,
        preview: execute.is_none(),
        basis: Value::Null,
        token: None,
        attempts: vec![],
        wait_ms: 0,
        elapsed_ms: 0,
        stop: None,
        comparison: "unresolved",
        reasons: vec![],
        order_sensitive: vec![],
        checks: None,
    };
    let result = gitio::with_deadline(Some(deadline), || {
        let plan = plan(ctx, &selection, deadline)?;
        report.basis = plan.basis.clone();
        let now = chrono::Utc::now().timestamp();
        guard(deadline)?;
        let Some(value) = execute else {
            report.token = Some(token(&plan.basis, now));
            return Ok(());
        };
        report.attempts = plan
            .jobs
            .iter()
            .map(|_| Attempt {
                status: "skipped",
                ..Default::default()
            })
            .collect();
        let issued = value
            .split_once(':')
            .and_then(|(at, _)| at.parse::<i64>().ok())
            .context("invalid preview token")?;
        ensure!(
            (now - TTL..=now).contains(&issued) && value == token(&plan.basis, issued),
            "stale preview or input drift"
        );
        run(ctx, &selection, &plan, &mut report, deadline)
    });
    if let Err(error) = result {
        if execute.is_some() && report.attempts.is_empty() {
            // Subject resolution failed before its optional phases were known.
            report.attempts = (0..2)
                .map(|_| Attempt {
                    status: "skipped",
                    ..Default::default()
                })
                .collect();
        }
        let reason = if crate::interruption::check().is_err() {
            "interrupted".to_owned()
        } else if Instant::now() >= deadline {
            "deadline".to_owned()
        } else {
            format!("{error:#}")
        };
        for attempt in &mut report.attempts {
            if attempt.status == "skipped" || attempt.status == "started" {
                if attempt.status == "started" {
                    attempt.status = "incomplete";
                }
                attempt.reason = Some(reason.clone());
            }
        }
        report.stop = Some(reason);
    }
    report.elapsed_ms = start.elapsed().as_millis();
    if json {
        println!("{}", serde_json::to_string(&report)?);
    } else {
        report.render()?;
    }
    std::io::stdout().flush()?;
    crate::interruption::check()?;
    Ok(i32::from(report.stop.is_some()))
}

fn run(
    ctx: &Ctx,
    selection: &PairSelection,
    reviewed: &Plan,
    report: &mut Report,
    deadline: Instant,
) -> Result<()> {
    guard(deadline)?;
    let waiting = Instant::now();
    let lock = crate::exclusive::Request::for_gate(&reviewed.gate)
        .map(|mut request| {
            request.admission = request
                .admission
                .min(Duration::from_secs(1))
                .min(deadline.saturating_duration_since(Instant::now()));
            crate::exclusive::acquire(&request, &ctx.cwd, &selection.change, &selection.gate)?
                .0
                .context("not-admitted")
        })
        .transpose();
    report.wait_ms = waiting.elapsed().as_millis();
    let _lock = lock?;
    let mut sources = [None, None];
    let mut environments = [None, None];
    let mut outcomes = [None, None];
    let mut single = [Vec::new(), Vec::new()];
    let [base, head] = &reviewed.subjects;
    if base.toolchain != head.toolchain {
        report.reasons.push("toolchain-or-lockfile-mismatch");
    }
    if base.runner != head.runner {
        report.reasons.push("runner-mismatch");
    }
    if reviewed.gate.environment.is_none() {
        report.reasons.push("unverified-environment");
    }
    let fresh = || -> Result<()> {
        guard(deadline)?;
        ensure!(
            plan(ctx, selection, deadline)
                .context("input drift or unavailable declaration")?
                .basis
                == reviewed.basis,
            "input drift"
        );
        guard(deadline)
    };
    let result = (|| {
        for (i, job) in reviewed.jobs.iter().enumerate() {
            let side = job.side;
            let subject = &reviewed.subjects[side];
            let attempt = &mut report.attempts[i];
            let manifest = selection.checks && job.phase == "gate";
            let ((bytes, artifact), started) =
                isolated::with_source(&ctx.cwd, subject, deadline, |source| {
                    fresh()?;
                    attempt.status = "started";
                    attempt.load_average = crate::verification_timing::host_at_start().load_average;
                    let started = chrono::Utc::now().timestamp_millis();
                    isolated::observe(source, reviewed, job, manifest, deadline, attempt)
                        .map(|bytes| (bytes, started))
                })?;
            let success = attempt.exit_code == Some(0);
            if job.phase == "environment" {
                ensure!(
                    success && bytes.iter().any(|b| !b.is_ascii_whitespace()),
                    "environment probe failed"
                );
                environments[side] = attempt.observed_sha256.clone();
                attempt.status = "observed";
                if side == 1 && environments[0] != environments[1] {
                    report.reasons.push("environment-mismatch");
                }
            } else {
                // The supervisor checks the deadline first. A wrapper that
                // declined admission has no check outcome or manifest.
                if attempt.exit_code == Some(crate::model::NOT_ADMITTED_EXIT) {
                    attempt.status = "not-admitted";
                    bail!("not-admitted");
                }
                if manifest {
                    let now = chrono::Utc::now().timestamp_millis();
                    let source = checks::validate(
                        &artifact,
                        checks::Stream {
                            gate: &selection.gate,
                            event: None,
                            tree: Some(&subject.tree),
                            started: Some(started),
                            finished: now,
                            exit: attempt.exit_code,
                            bytes: bytes.len() as u64,
                            sha256: attempt
                                .observed_sha256
                                .as_deref()
                                .context("missing stream digest")?,
                        },
                        now,
                    )
                    .map_err(anyhow::Error::msg)?;
                    let status = source.status;
                    sources[side] = Some(source);
                    ensure!(status == "complete", "manifest {status}");
                }
                if !job.names.is_empty() {
                    observe_order(&bytes, job, attempt, success)?;
                }
                attempt.status = if success { "pass" } else { "fail" };
                if job.phase == "gate" {
                    outcomes[side] = Some(success);
                    single[side] = attempt.outcomes.clone();
                } else if single[side] != attempt.outcomes[1..] {
                    report.order_sensitive.push(side);
                }
            }
            fresh()?;
        }
        Ok(())
    })();
    if result.is_err() {
        report.reasons.push("incomplete-sequence");
    }
    if !report.order_sensitive.is_empty() {
        report.reasons.push("order-sensitive");
    }
    if report.reasons.is_empty() {
        report.comparison = match outcomes {
            [Some(true), Some(true)] => "both-passed",
            [Some(true), Some(false)] => "new-failure-candidate",
            [Some(false), Some(true)] => "recovery-candidate",
            [Some(false), Some(false)] => "both-failed",
            _ => "unresolved",
        };
    }
    if selection.checks {
        report.checks = Some(checks::transient(sources, report.reasons.clone()));
    }
    result
}

/// Libtest's serial transcript is evidence of order. The supplied filter order
/// and an inventory listing cannot establish the order actually observed.
fn observe_order(bytes: &[u8], job: &Job, attempt: &mut Attempt, success: bool) -> Result<()> {
    let text = std::str::from_utf8(bytes)?;
    let mut markers = Vec::new();
    for line in text.lines() {
        if let Some((name, status)) = line
            .strip_prefix("test ")
            .and_then(|s| s.split_once(" ... "))
        {
            ensure!(
                job.names.iter().any(|n| n == name),
                "selection or order mismatch"
            );
            attempt.order.push(name.to_owned());
            markers.push(status);
        }
    }
    ensure!(attempt.order == job.names, "selection or order mismatch");
    let failed = markers.iter().filter(|m| **m == "FAILED").count();
    let passed = markers.iter().filter(|m| **m == "ok").count();
    let result = if success { "ok" } else { "FAILED" };
    let summary = format!("test result: {result}. {passed} passed; {failed} failed; 0 ignored;");
    ensure!(
        passed + failed == job.names.len()
            && (failed == 0) == success
            && (job.phase != "order" || markers[0] == "ok")
            && text.matches("test result: ").count() == 1
            && text.lines().any(|line| line.starts_with(&summary))
            && (success || attempt.exit_code == Some(101)),
        "unsupported or incomplete libtest result"
    );
    attempt.outcomes = markers
        .iter()
        .map(|s| {
            if *s == "ok" {
                "pass".into()
            } else {
                "fail".into()
            }
        })
        .collect();
    Ok(())
}
