use super::*;
use crate::operation_println as println;

pub(super) struct RecordedOutcome {
    pub(super) result: VerifyResult,
    pub(super) budget_accepted: bool,
    pub(super) timed_out: bool,
    pub(super) run_ms: Option<u64>,
    pub(super) inconclusive_reason: Option<String>,
    intervals: crate::verification_timing::GateRunIntervals,
}

pub(super) fn record_verification(
    ctx: &Ctx,
    store: &Store,
    change_id: &str,
    input: VerificationInput,
) -> Result<i32> {
    record_verification_collecting(ctx, store, change_id, input, None)
}

pub(super) fn record_verification_collecting(
    ctx: &Ctx,
    store: &Store,
    change_id: &str,
    input: VerificationInput,
    collector: Option<&mut crate::verification_timing::VerificationStageCollector>,
) -> Result<i32> {
    let outcome = record_verification_outcome_at(ctx, &ctx.cwd, store, change_id, input)?;
    if let Some(collector) = collector {
        collector.add_executed(1);
        collector.record_gate_intervals(outcome.intervals);
    }
    Ok(
        if outcome.result == VerifyResult::Pass && outcome.budget_accepted {
            0
        } else {
            1
        },
    )
}

pub(super) fn record_verification_outcome_at(
    ctx: &Ctx,
    command_cwd: &Path,
    store: &Store,
    change_id: &str,
    input: VerificationInput,
) -> Result<RecordedOutcome> {
    if input.budget.as_ref().is_some_and(|b| b.budget_ms.is_some()) {
        store.adopt_budgets()?;
    }
    let revision = match &input.tested_revision {
        Some(revision) => revision.clone(),
        None => gitio::fresh_read(|| gitio::head(command_cwd))?,
    };
    let hostname = match &input.execution_host {
        Some(hostname) => hostname.clone(),
        None => super::super::local_hostname(),
    };
    if input.attested_result.is_none() {
        eprintln!("running: {}", input.command);
    }
    // What the command is about to run against, captured before it runs. arc
    // cannot know the tree a remote runner used, so attested evidence records
    // no tree rather than the local one, which would be a guess.
    let before = if input.attested_result.is_none() {
        Some(gitio::worktree_tree(command_cwd)?)
    } else {
        None
    };
    let mut completed = execute_verification(
        input,
        command_cwd,
        revision.clone(),
        hostname,
        &store.root,
        &store.repository_id,
        change_id,
        None,
        None,
    )?;
    if !completed.attested {
        let post = gitio::fresh_read(|| gitio::head(command_cwd))?;
        if post != revision {
            eprintln!(
                "warning: head moved during verification ({revision} -> {post}); \
                 evidence recorded at {revision}"
            );
        }
        if let Some(before) = before {
            let after = gitio::worktree_tree(command_cwd)?;
            let commit_tree = gitio::commit_tree(command_cwd, &revision).ok();
            completed.worktree_dirty = commit_tree.map(|tree| tree != before);
            // Which kind of dirt, so the waiver reason is self-evident and the
            // frequency premise is measurable rather than remembered.
            if let Ok(dirt) = gitio::dirt(command_cwd) {
                completed.worktree_dirty_tracked = Some(dirt.tracked);
                completed.worktree_dirty_untracked = Some(dirt.untracked);
            }
            completed.tree_moved = after != before;
            if completed.tree_moved {
                eprintln!(
                    "warning: the worktree changed while the command ran, so this evidence \
                     describes no single tree"
                );
            }
            completed.tested_tree = Some(before);
        }
    }
    attach_work_reference(&mut Default::default(), store, command_cwd, &mut completed)?;
    let mut budget = completed.timing.budget_at_run.clone();
    if completed.landing.is_none() {
        if let Some(name) = completed.gate.as_deref() {
            let current_state = store.state(change_id)?;
            let current = ctx.declarations(&current_state)?;
            if current.gates.has_budgets() {
                store.adopt_budgets()?;
            }
            if let Some(gate) = current.gates.gates.get(name) {
                let mut judgement = gate.destination_budget_judgement(
                    verification_execution_outcome(
                        completed.probe.as_ref(),
                        completed.result,
                        completed.timed_out,
                    ),
                    crate::gate_budget::BudgetSurface::Integration,
                    &completed.timing,
                );
                let _ =
                    crate::gate_raise::fill_advice(&ctx.cwd, &current_state, name, &mut judgement);
                budget = Some(Box::new(judgement));
            }
        }
    }
    completed.display_budget = budget.clone();
    let accepted = budget.as_ref().is_none_or(|b| b.accepted());
    let subject = match (&completed.gate, &completed.probe) {
        (Some(gate), _) => format!("gate {gate}"),
        (None, Some(probe)) => format!("probe {}", probe.name),
        (None, None) => "gate command".to_string(),
    };
    if let Some(reason) = budget
        .as_deref()
        .and_then(|b| b.reason(&completed.timing, &completed.hostname))
    {
        println!("{subject}: {reason}");
    } else if let Some(warning) = budget
        .as_deref()
        .and_then(|b| crate::gate_budget::advisory_overrun_warning(&subject, b))
    {
        eprintln!("{warning}");
    }
    let result = completed.result;
    let timed_out = completed.timed_out;
    let run_ms = completed.timing.run_ms;
    let intervals = completed.intervals;
    let inconclusive_reason = completed
        .probe
        .as_ref()
        .and_then(|probe| probe.inconclusive_reason.clone());
    append_verifications(ctx, store, change_id, vec![completed])?;
    Ok(RecordedOutcome {
        result,
        budget_accepted: accepted,
        timed_out,
        run_ms,
        inconclusive_reason,
        intervals,
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn execute_verification(
    input: VerificationInput,
    cwd: &Path,
    revision: String,
    hostname: String,
    output_root: &Path,
    producing_store: &str,
    change_id: &str,
    prepared: Option<&crate::warm_worktree::PreparedStorage>,
    pinned_cwd: Option<std::os::fd::RawFd>,
) -> Result<CompletedVerification> {
    let VerificationInput {
        work_declaration,
        confine,
        timings,
        declaration,
        budget,
        exclusive,
        env,
        preparation_ms,
        run_id,
        mut probe,
        gate,
        command,
        timeout_seconds,
        attested_result,
        tested_revision: _,
        execution_host: _,
        runner,
        environment_identity,
        note,
        falsification,
        against_target,
        target_revision,
        landing,
    } = input;
    let _confinement = crate::confinement::Scope::new(&confine);
    let attested = attested_result.is_some();
    let mut timing = crate::verification_timing::VerificationTiming::default();
    let (execution_limit_ms, origin) = match timeout_seconds {
        Some(seconds) => (
            Some(seconds.checked_mul(1000).context("gate timeout overflow")?),
            Some("timeout".to_string()),
        ),
        None => (
            budget
                .as_ref()
                .and_then(|b| b.budget_ms)
                .map(|ms| ms.checked_mul(10).context("ten-times budget overflow"))
                .transpose()?,
            budget
                .as_ref()
                .and_then(|b| b.budget_ms)
                .map(|_| "budget-times-ten".to_string()),
        ),
    };
    let (result, exit_code, duration_ms, output_tail, output_artifact, timed_out, intervals) =
        match attested_result {
            // Attested evidence has only the caller's result because arc did not
            // execute a process or observe an exit code or duration.
            Some(result) => (
                result,
                None,
                None,
                None,
                None,
                false,
                crate::verification_timing::GateRunIntervals::default(),
            ),
            None => {
                let started = std::time::Instant::now();
                let observed = run_gate_budgeted_with_prep(
                    &command,
                    timings.as_deref(),
                    cwd,
                    execution_limit_ms.map(Duration::from_millis),
                    output_root,
                    producing_store,
                    exclusive
                        .as_ref()
                        .map(|request| (request, change_id, gate.as_deref().unwrap_or("command"))),
                    prepared,
                    pinned_cwd,
                    &env,
                )?;
                let duration_ms = started.elapsed().as_millis() as u64;
                timing = observed.timing;
                timing.prepare_ms = timing.prepare_ms.map(|ms| ms + preparation_ms);
                #[cfg(debug_assertions)]
                if let Ok(raw) = std::env::var("ARC_TEST_COMMAND_PREPARE_MS") {
                    timing.prepare_ms = Some(raw.parse().context("invalid test prepare_ms")?);
                }
                let mut result = VerifyResult::observed(
                    observed.status.success(),
                    observed.status.code(),
                    observed.timed_out,
                );
                if !observed.timed_out && result != VerifyResult::NotAdmitted {
                    if let Some(probe_ref) = probe.as_mut() {
                        if probe_ref.phase == ProbePhase::Baseline {
                            let full_output = read_captured_output(
                                output_root,
                                observed.output_artifact.as_ref(),
                                observed.output_tail.as_deref(),
                            );
                            if let Some(reason) = classify_baseline_inconclusive(
                                &full_output,
                                result,
                                !probe_ref.overlaid_paths.is_empty(),
                            ) {
                                result = VerifyResult::NotAdmitted;
                                probe_ref.inconclusive_reason = Some(reason.to_string());
                            }
                        }
                    }
                }
                let exit_code =
                    (!observed.admission_expired).then(|| observed.status.code().unwrap_or(-1));
                (
                    result,
                    exit_code,
                    Some(duration_ms),
                    observed.output_tail,
                    observed.output_artifact,
                    observed.timed_out,
                    observed.intervals,
                )
            }
        };
    if !attested {
        timing.exclusive = exclusive.as_ref().map(|request| request.name.clone());
        timing.admission_ms = exclusive
            .as_ref()
            .map(|request| request.admission.as_millis() as u64);
        timing.execution_limit_ms = execution_limit_ms;
        timing.execution_limit_origin = origin;
    }
    if timing.instructions.is_some() {
        let subject_key = gate
            .clone()
            .or_else(|| probe.as_ref().map(crate::gate_work::probe_work_key));
        if let (Some(subject_key), Some(declaration)) = (subject_key, work_declaration) {
            timing.work_identity = Some(Box::new(crate::gate_work::Identity::new(
                subject_key,
                declaration,
                hostname.clone(),
                &timing,
            )));
        }
    }
    let outcome = verification_execution_outcome(probe.as_ref(), result, timed_out);
    timing.budget_at_run = budget
        .filter(|b| b.budget_ms.is_some())
        .map(|b| Box::new(b.decide(outcome, &timing).to_judgement()));
    Ok(CompletedVerification {
        display_budget: None,
        declaration,
        run_id,
        probe,
        gate,
        command,
        timeout_seconds,
        revision,
        result,
        exit_code,
        duration_ms,
        timing,
        output_tail,
        output_artifact,
        timed_out,
        hostname,
        attested,
        runner,
        environment_identity,
        note,
        falsification,
        against_target,
        target_revision,
        landing,
        intervals,
        // Filled in by the caller, which is what sees the worktree on both
        // sides of the run.
        tested_tree: None,
        worktree_dirty: None,
        worktree_dirty_tracked: None,
        worktree_dirty_untracked: None,
        tree_moved: false,
        parallel_batch: false,
    })
}

/// Record what the gates observed. Whatever could not be recorded is printed
/// as `not recorded:`, so a refusal keeps the observed result without the
/// ledger holding evidence nobody wrote.
pub(super) fn append_verifications(
    ctx: &Ctx,
    store: &Store,
    change_id: &str,
    completed: Vec<CompletedVerification>,
) -> Result<()> {
    let observed = completed.iter().map(observed_result).collect::<Vec<_>>();
    let mut accounted = 0;
    let appended = record_verifications(ctx, store, change_id, completed, &mut accounted);
    if appended.is_err() && accounted < observed.len() {
        for line in &observed[accounted..] {
            eprintln!("not recorded: {line}");
        }
        appended.context("verification evidence was not recorded for the listed results; rerun those gates to record it")
    } else {
        appended
    }
}

pub(super) fn observed_result(item: &CompletedVerification) -> String {
    let subject = match (&item.gate, &item.probe) {
        (Some(gate), _) => format!("gate {gate}"),
        (None, Some(probe)) => format!("probe {}", probe.name),
        (None, None) => format!("command {}", item.command),
    };
    let exit = item
        .exit_code
        .map(|code| format!(" (exit {code})"))
        .unwrap_or_default();
    format!("{subject}: {:?}{exit} at {}", item.result, item.revision)
}

/// An event ID is issued only at publication. Until then, each attempt
/// owns a distinct ref, even when several gates tested the same object.
pub(super) struct VerificationPin {
    pub(super) name: String,
    pub(super) oid: String,
    target: bool,
}

impl VerificationPin {
    fn prepare(cwd: &Path, change: &str, oid: &str, target: bool) -> Result<Self> {
        let kind = if target { "target" } else { "tree" };
        let name = gitio::tree_retention_ref(
            change,
            &format!("prepare-{kind}-{}", crate::ids::new_identifier()),
        );
        gitio::git(cwd, &["update-ref", "--no-deref", &name, oid, ""])?;
        Ok(Self {
            name,
            oid: oid.into(),
            target,
        })
    }

    fn discard(&self, cwd: &Path) {
        if let Err(error) = gitio::git(
            cwd,
            &["update-ref", "--no-deref", "-d", &self.name, &self.oid],
        ) {
            eprintln!(
                "warning: could not remove preparation pin {}: {error:#}",
                self.name
            );
        }
    }

    /// Creation and withdrawal form one Git transaction. A rejected handoff
    /// leaves the preparation ref holding the published evidence. A sibling
    /// may already have installed the same destination pin.
    fn publish(&self, cwd: &Path, event: &Event) -> Option<String> {
        let name = if self.target {
            gitio::target_retention_ref(&event.change_id, &self.oid)
        } else {
            gitio::tree_retention_ref(&event.change_id, &event.event_id)
        };
        let already_held = || {
            self.target
                && gitio::list_refs(cwd, &name).is_ok_and(|refs| {
                    refs.iter()
                        .any(|(reference, oid)| reference == &name && oid == &self.oid)
                })
        };
        if already_held() {
            self.discard(cwd);
            return None;
        }
        let absent = gitio::absent_oid(&self.oid);
        let moves = [
            gitio::RefUpdate {
                name: name.clone(),
                old: absent.clone(),
                new: self.oid.clone(),
            },
            gitio::RefUpdate {
                name: self.name.clone(),
                old: self.oid.clone(),
                new: absent,
            },
        ];
        match gitio::update_refs(cwd, &moves) {
            Ok(()) => Some(name),
            Err(error) => {
                if already_held() {
                    self.discard(cwd);
                } else {
                    eprintln!("warning: could not transfer preparation pin {} to {name} for {}: {error:#}", self.name, self.oid);
                }
                None
            }
        }
    }
}

pub(super) enum VerificationPublication {
    Pending,
    Published,
    Unconfirmed,
}

pub(super) struct VerificationRecord {
    pub(super) publication: VerificationPublication,
    pub(super) event: crate::store::LocalEvent,
    pub(super) pins: Vec<VerificationPin>,
    pub(super) budget_marker: String,
}

impl VerificationRecord {
    fn draft(
        ctx: &Ctx,
        store: &Store,
        change_id: &str,
        item: CompletedVerification,
    ) -> Result<Self> {
        let result = item.result;
        let budget_applies_to_outcome = !item.timed_out
            && match &item.probe {
                Some(probe) if probe.phase == ProbePhase::Baseline => result == VerifyResult::Fail,
                _ => result == VerifyResult::Pass,
            };
        let budget_marker = match item
            .display_budget
            .as_deref()
            .or(item.timing.budget_at_run.as_deref())
        {
            Some(budget)
                if budget_applies_to_outcome
                    && budget.verdict == crate::gate_budget::BudgetVerdict::OverBudget =>
            {
                format!(
                    " (over budget, ran {} of {})",
                    crate::gate_budget::duration(budget.run_ms.expect("over-budget run")),
                    crate::gate_budget::duration(budget.budget_ms.expect("declared budget"))
                )
            }
            Some(budget) if budget_applies_to_outcome => {
                crate::gate_budget::acceptance_line(budget)
                    .map(|line| format!(" ({line})"))
                    .unwrap_or_default()
            }
            _ => String::new(),
        };
        let tree = gitio::commit_tree(&ctx.cwd, &item.revision).ok();
        let payload = Payload::VerificationRecorded {
            declaration: item.declaration,
            run_id: item.run_id,
            probe: item.probe,
            gate: item.gate,
            command: item.command,
            timeout_seconds: item.timeout_seconds,
            revision: item.revision,
            result: item.result,
            exit_code: item.exit_code,
            duration_ms: item.duration_ms,
            timing: item.timing,
            output_tail: item.output_tail,
            output_artifact: item.output_artifact,
            timed_out: item.timed_out,
            hostname: item.hostname,
            attested: item.attested,
            runner: item.runner,
            environment: item
                .environment_identity
                .map(|identity| EnvironmentEvidence {
                    identity,
                    producing_store: store.repository_id.clone(),
                }),
            note: item.note,
            falsification: item.falsification,
            falsification_inferred: None,
            // The content the gate holds for, written beside the revision
            // carrying it so the record still says what was evaluated once
            // that commit is unreachable. Unknown rather than guessed where
            // the revision does not resolve here, which is any attested run
            // naming a revision this repository does not have.
            tree,
            against_target: item.against_target,
            target_revision: item.target_revision,
            landing: item.landing,
            tested_tree: item.tested_tree,
            worktree_dirty: item.worktree_dirty,
            worktree_dirty_tracked: item.worktree_dirty_tracked,
            worktree_dirty_untracked: item.worktree_dirty_untracked,
            tree_moved: item.tree_moved,
        };
        Ok(Self {
            publication: VerificationPublication::Pending,
            event: ctx.event(store, change_id, payload)?,
            pins: Vec::new(),
            budget_marker,
        })
    }

    pub(super) fn prepare(&mut self, cwd: &Path) {
        let event = &mut *self.event;
        let Payload::VerificationRecorded {
            tested_tree,
            target_revision,
            worktree_dirty,
            timing,
            ..
        } = &mut event.payload
        else {
            unreachable!()
        };
        if let Some(tree) = tested_tree {
            match VerificationPin::prepare(cwd, &event.change_id, tree, false) {
                Ok(pin) => self.pins.push(pin),
                Err(error) => {
                    eprintln!("warning: could not keep tree {tree} reachable ({error:#}); recording this run without local provenance");
                    *tested_tree = None;
                    *worktree_dirty = None;
                    if let Some(tree) = &mut timing.work_tree {
                        tree.clean = false;
                    }
                }
            }
        }
        if let Some(target) = target_revision {
            match VerificationPin::prepare(cwd, &event.change_id, target, true) {
                Ok(pin) => self.pins.push(pin),
                Err(error) => {
                    eprintln!("warning: could not keep verification destination {target} reachable ({error:#}); recording this run without destination provenance");
                    *target_revision = None;
                }
            }
        }
    }

    pub(super) fn append(&mut self, store: &Store) -> Result<()> {
        if let Err(error) = store.append_local_event(&mut self.event) {
            let publication = store.publication_after_failed_append(&self.event);
            if publication == "absent" {
                return Err(error);
            }
            self.publication = VerificationPublication::Unconfirmed;
            let id = &self.event.event_id;
            return Err(error).context(format!(
                "verification event {id} publication {publication}. Inspect arc show before retrying"
            ));
        }
        self.publication = VerificationPublication::Published;
        Ok(())
    }

    fn report(&self, ctx: &Ctx, st: &ChangeState) {
        let Payload::VerificationRecorded {
            gate,
            probe,
            attested,
            result,
            revision,
            exit_code,
            timing,
            command,
            timeout_seconds,
            environment,
            ..
        } = &self.event.payload
        else {
            unreachable!()
        };
        if let Some(budget) = timing.budget_at_run.as_ref().and_then(|b| b.budget_ms) {
            let mut recent = std::iter::once(timing.run_ms)
                .chain(
                    st.verifications
                        .iter()
                        .rev()
                        .filter(|e| {
                            e.gate == *gate
                                && e.probe.as_ref().map(|p| (&p.name, p.phase))
                                    == probe.as_ref().map(|p| (&p.name, p.phase))
                                && e.delta.is_none()
                                && !e.attested
                                && e.result != VerifyResult::NotAdmitted
                                && e.command == *command
                                && e.timeout_seconds == *timeout_seconds
                                && e.environment.as_ref().map(|e| &e.identity)
                                    == environment.as_ref().map(|e| &e.identity)
                        })
                        .map(|e| e.timing.run_ms),
                )
                .flatten()
                .take(20)
                .collect::<Vec<_>>();
            recent.sort_unstable();
            if let Some(median) = recent.get(recent.len().saturating_sub(1) / 2) {
                if u128::from(*median) * 100 > u128::from(budget) * 80 {
                    let subject = match (gate, probe) {
                        (Some(gate), _) => format!("gate {gate}"),
                        (None, Some(probe)) => format!("probe {}", probe.name),
                        (None, None) => "gate command".to_string(),
                    };
                    eprintln!(
                        "{subject}: recent command median {} exceeds 80% of budget {}",
                        crate::gate_budget::duration(*median),
                        crate::gate_budget::duration(budget)
                    );
                }
            }
        }
        let budget_marker = &self.budget_marker;
        let inconclusive_reason = probe
            .as_ref()
            .and_then(|probe| probe.inconclusive_reason.as_deref());
        if let Some(gate) = gate {
            let declared_by = ctx
                .declarations(st)
                .ok()
                .and_then(|declarations| {
                    declarations
                        .gates
                        .gates
                        .get(gate)
                        .map(|item| item.declared_by.join(", "))
                })
                .filter(|sources| !sources.is_empty())
                .unwrap_or_else(|| "declaration source unavailable".to_string());
            println!("gate: {gate} (declared by {declared_by})");
        }
        let (attested_marker, executed_marker) = if *attested {
            (" (attested)", "")
        } else if *result == VerifyResult::NotAdmitted {
            ("", "")
        } else {
            ("", " (executed)")
        };
        if let Some(reason) = inconclusive_reason {
            println!(
                "verification: Inconclusive ({reason}){attested_marker}{budget_marker}{executed_marker} at {revision}"
            );
        } else {
            println!(
                "verification: {result:?}{attested_marker}{budget_marker}{executed_marker} at {revision}"
            );
            if *result == VerifyResult::NotAdmitted {
                if exit_code.is_none() && !*attested {
                    println!("not admitted: exclusive admission expired before any check ran; rerun the gate");
                } else {
                    println!(
                        "not admitted: the command exited {} before any check ran, so nothing was \
                         evaluated; rerun the gate",
                        crate::model::NOT_ADMITTED_EXIT
                    );
                }
            }
        }
        println!("event: {}", self.event.event_id);
    }
}

/// Replay before touching refs, then repeat from a fresh read under the
/// publication locks. A hook can close the change, add evidence, or change
/// the admitted rewrite history. Only the second replay authorizes append.
pub(super) fn replay_verifications(
    store: &Store,
    change_id: &str,
    records: &mut [VerificationRecord],
) -> Result<ChangeState> {
    let read = store.read()?;
    let mut events = read.events(change_id)?;
    let mut st = read.project(&events)?;
    crate::replica::localize_change(&store.repository_id, &events, &mut st);
    for record in records {
        let event = &mut record.event;
        ensure_append_allowed(&st, &event.payload)?;
        if let Payload::VerificationRecorded {
            result: VerifyResult::Pass,
            probe: None,
            gate,
            command,
            falsification_inferred,
            ..
        } = &mut event.payload
        {
            *falsification_inferred =
                state::infer_falsification(&st.verifications, gate.as_deref(), command);
        }
        events.push(event.preview_after(&events)?);
    }
    read.project(&events)
        .context("verification would make the change unreadable; nothing was written")?;
    Ok(st)
}

pub(super) fn record_verifications(
    ctx: &Ctx,
    store: &Store,
    change_id: &str,
    completed: Vec<CompletedVerification>,
    accounted: &mut usize,
) -> Result<()> {
    let mut records = completed
        .into_iter()
        .map(|item| VerificationRecord::draft(ctx, store, change_id, item))
        .collect::<Result<Vec<_>>>()?;
    let mut state = replay_verifications(store, change_id, &mut records)?;
    for record in &mut records {
        record.prepare(&ctx.cwd);
    }

    let append = (|| -> Result<()> {
        let _transition = store.lock_transition(change_id)?;
        let _repository_events = store.lock_repository_events()?;
        state = replay_verifications(store, change_id, &mut records)?;
        for record in &mut records {
            record.append(store)?;
        }
        Ok(())
    })();

    finish_verification_pins(&ctx.cwd, store, change_id, &records);
    for record in &records {
        match record.publication {
            VerificationPublication::Pending => break,
            VerificationPublication::Published => record.report(ctx, &state),
            VerificationPublication::Unconfirmed => {}
        }
        *accounted += 1;
    }
    append
}

pub(super) fn finish_verification_pins(
    cwd: &Path,
    store: &Store,
    change_id: &str,
    records: &[VerificationRecord],
) {
    let mut installed = Vec::new();
    for record in records {
        for pin in &record.pins {
            match record.publication {
                VerificationPublication::Pending => pin.discard(cwd),
                VerificationPublication::Published => {
                    if let Some(name) = pin.publish(cwd, &record.event) {
                        installed.push((name, pin.oid.as_str()));
                    }
                }
                // An unreadable publication can still cite these objects.
                VerificationPublication::Unconfirmed => {}
            }
        }
    }
    if !installed.is_empty() {
        if let Err(error) = release_integrated_pins(cwd, store, change_id, installed) {
            eprintln!("warning: could not check verification pins after publication: {error:#}");
        }
    }
}

/// Integration may have enumerated the preparation refs before the handoff.
/// A closure after this read sees the final names in its own cleanup.
pub(super) fn release_integrated_pins(
    cwd: &Path,
    store: &Store,
    change_id: &str,
    installed: Vec<(String, &str)>,
) -> Result<()> {
    let Some(commit) = store
        .state(change_id)?
        .closure
        .filter(|closure| closure.outcome == Closure::Integrated)
        .and_then(|closure| closure.integrated_commit)
    else {
        return Ok(());
    };
    let reachable = gitio::reachable_objects(cwd, &commit)?;
    for (name, oid) in installed {
        if reachable.contains(oid) {
            gitio::git(cwd, &["update-ref", "--no-deref", "-d", &name, oid])?;
        }
    }
    Ok(())
}
