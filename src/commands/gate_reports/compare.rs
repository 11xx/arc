//! Pair immutable verification facts. A run start records a selection, which
//! may be narrower than the required set even when every terminal is present.

pub(super) mod checks;
pub(in crate::commands) use checks::{BoundCheck, Expected};

use super::*;
use crate::base_pass::{digest, valid_digest};
use crate::rewrite::{Fate, RewriteMap};
use std::collections::BTreeSet;

const COMPARISON_SCHEMA: &str = "arc-gate-comparison/1";
type Reasons = Vec<&'static str>;

#[derive(Serialize)]
struct Comparison {
    schema: &'static str,
    base: Endpoint,
    head: Endpoint,
    pairs: Vec<Pair>,
    coverage: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    checks: Option<checks::Report>,
}

#[derive(Serialize)]
struct Pair {
    name: String,
    outcome: &'static str,
    reasons: Reasons,
}

#[derive(Default, Serialize)]
struct Endpoint {
    reference: String,
    #[serde(skip)]
    started_ms: Option<i64>,
    revision: String,
    projected_revision: Option<String>,
    brief_base: Option<String>,
    patchset_head: Option<String>,
    run_id: Option<String>,
    event: Option<GateEvent>,
    profile: Option<String>,
    mode: Option<VerificationRunMode>,
    skip_green: Option<bool>,
    // Both --all and --gate write the same run header. Neither proves that
    // a gate outside its selection was optional.
    required: Option<Vec<String>>,
    selected: Option<Vec<String>>,
    other_runs_at_revision: Option<usize>,
    reasons: Reasons,
    observations: BTreeMap<String, Observation>,
}

#[derive(Default, Serialize)]
struct Observation {
    kind: &'static str,
    #[serde(skip)]
    recorded_ms: i64,
    #[serde(skip)]
    output: Option<crate::verification_output::OutputArtifact>,
    event_id: Option<String>,
    producing_store: Option<String>,
    source_event_id: Option<String>,
    baseline_event_id: Option<String>,
    source_revision: Option<String>,
    tree: Option<String>,
    tested_tree: Option<String>,
    against_target: Option<String>,
    target_revision: Option<String>,
    command_digest: Option<String>,
    declaration: Option<String>,
    environment: Option<String>,
    hostname: Option<String>,
    runner: Option<String>,
    confinement: Option<String>,
    timeout_seconds: Option<u64>,
    execution_limit_ms: Option<u64>,
    execution_limit_origin: Option<String>,
    exclusive: Option<String>,
    admission_ms: Option<u64>,
    concurrent_acceptance: Option<String>,
    landing: Option<String>,
    started: Option<bool>,
    observed: bool,
    result: Option<VerifyResult>,
    exit_code: Option<i32>,
    timed_out: bool,
    run_ms: Option<u64>,
    budget_verdict: Option<crate::gate_budget::BudgetVerdict>,
    probe: Option<ProbeEvidenceRef>,
    required_revision: Option<String>,
    expected_result: Option<VerifyResult>,
    latest_phase: Option<Phase>,
    dirty_waiver: Option<String>,
    reasons: Reasons,
}

#[derive(Serialize)]
struct Phase {
    event_id: String,
    result: VerifyResult,
    inconclusive_reason: Option<String>,
    timed_out: bool,
    attested: bool,
    overlaid_paths: Vec<String>,
}

pub fn compare_gates(
    ctx: &Ctx,
    base: &str,
    head: &str,
    files: [Option<&str>; 2],
    json: bool,
) -> Result<i32> {
    let store = Store::discover_existing_for_reading(&ctx.cwd)?;
    let read = store.as_ref().map(Store::read).transpose()?;
    let mut histories = BTreeMap::new();
    let mut resolve = |reference: &str| -> Result<Endpoint> {
        let mut side = Endpoint {
            reference: reference.into(),
            ..Default::default()
        };
        if gitio::is_full_object_id(reference) {
            side.revision = reference.into();
            side.reasons.push("no-receipt-selected");
            side.projected_revision = Some(reference.into());
            if let Some(read) = &read {
                side.project_revision(read.rewrites()?)?;
            }
            return Ok(side);
        }
        let (change, id) = reference
            .split_once(':')
            .context("expected full CHANGE_ID:EVENT_ID or a full Git commit ID")?;
        ids::validate_id_component(change)?;
        anyhow::ensure!(
            id.parse::<ulid::Ulid>().is_ok(),
            "expected a full verification event ID"
        );
        let read = read
            .as_ref()
            .context("no local Arc ledger for this receipt")?;
        let history = match histories.entry(change.to_owned()) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => {
                let events = read.held_events(change)?;
                anyhow::ensure!(!events.is_empty(), "no events for exact change ID {change}");
                let state = read.project(&events)?;
                entry.insert((events, state))
            }
        };
        side.resolve(&ctx.cwd, id, &history.0, &history.1, read.rewrites()?)?;
        Ok(side)
    };
    let mut report = compare(resolve(base)?, resolve(head)?);
    if files.iter().any(Option::is_some) {
        report.checks = Some(checks::report(&report, files, store.as_ref()));
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        report.render();
    }
    Ok(0)
}

fn run_of(event: &Event) -> Option<&str> {
    match &event.payload {
        Payload::VerificationRunStarted { .. } => Some(&event.event_id),
        Payload::VerificationRecorded { run_id, .. } => run_id.as_deref(),
        Payload::VerificationReused { run_id, .. }
        | Payload::VerificationBaseReused { run_id, .. } => Some(run_id),
        _ => None,
    }
}

impl Endpoint {
    fn project_revision(&mut self, rewrites: &RewriteMap) -> Result<()> {
        self.projected_revision = match rewrites.fate(&self.revision)? {
            None => Some(self.revision.clone()),
            Some(Fate::Rewritten(next)) => {
                self.reasons.push("rewritten-revision");
                Some(next)
            }
            Some(Fate::Dropped) => {
                self.reasons.push("dropped-revision");
                None
            }
        };
        Ok(())
    }

    fn resolve(
        &mut self,
        cwd: &Path,
        id: &str,
        events: &[Event],
        state: &ChangeState,
        rewrites: &RewriteMap,
    ) -> Result<()> {
        let selected = events
            .iter()
            .find(|e| e.event_id == id)
            .context("no such verification event on the specified change")?;
        let whole = matches!(selected.payload, Payload::VerificationRunStarted { .. });
        let run_id = run_of(selected);
        let start = run_id.and_then(|run| events.iter().find(|e| e.event_id == run));
        let mut declarations = BTreeMap::new();
        if let Some(Event {
            payload:
                Payload::VerificationRunStarted {
                    profile,
                    event,
                    revision,
                    mode,
                    skip_green,
                    gates,
                },
            ..
        }) = start
        {
            self.revision = revision.clone();
            self.run_id = run_id.map(str::to_owned);
            self.started_ms = start.map(|event| event.created_at.timestamp_millis());
            self.profile = profile.clone();
            self.event = Some(*event);
            self.mode = Some(*mode);
            self.skip_green = Some(*skip_green);
            if profile.is_none() {
                self.reasons.push("missing-profile");
            }
            self.selected = Some(gates.iter().map(|g| g.name.clone()).collect());
            for gate in gates {
                declarations.insert(gate.name.as_str(), gate);
                if whole {
                    self.observations.insert(
                        gate.name.clone(),
                        Observation {
                            kind: "missing-terminal",
                            reasons: vec!["missing-terminal"],
                            ..Default::default()
                        },
                    );
                }
            }
        } else {
            self.revision = match &selected.payload {
                Payload::VerificationRecorded { revision, .. }
                | Payload::VerificationBypassed { revision, .. }
                | Payload::PostIntegrationVerificationRecorded { revision, .. } => revision.clone(),
                _ => bail!("expected a verification run or terminal event"),
            };
            self.reasons.push("missing-run-context");
        }
        self.project_revision(rewrites)?;
        if let Some(patchset) = state.latest_patchset() {
            self.patchset_head = Some(patchset.head.clone());
            self.brief_base = state
                .brief_for(patchset)
                .and_then(|b| b.base_revision.clone());
        }
        self.other_runs_at_revision = Some(
            events
                .iter()
                .filter(|e| {
                    let Payload::VerificationRunStarted { revision, .. } = &e.payload else {
                        return false;
                    };
                    Some(e.event_id.as_str()) != run_id && revision == &self.revision
                })
                .count(),
        );
        let commit = gitio::held_commit(cwd, &self.revision)?
            .then(|| gitio::read_commits_raw(cwd, &[&self.revision]).ok()?.pop())
            .flatten();
        if commit.is_none() {
            self.reasons.push("unavailable-commit");
        }
        for event in events.iter().filter(|e| {
            if whole {
                e.event_id != id && run_of(e) == Some(id)
            } else {
                e.event_id == id
            }
        }) {
            let (name, mut fact) = observation(event, state);
            if let Some(gate) = declarations.get(name.as_str()) {
                if fact.command_digest.as_ref().is_some_and(|cmd| {
                    cmd != &digest(&gate.command) || fact.timeout_seconds != gate.timeout_seconds
                }) {
                    fact.reasons.push("run-declaration-mismatch");
                }
                if start.is_some_and(|s| s.repository_id != event.repository_id) {
                    fact.reasons.push("run-producer-mismatch");
                }
            }
            if let Some(commit) = &commit {
                if fact.tree.as_ref().is_some_and(|tree| tree != &commit.tree) {
                    fact.reasons.push("revision-tree-mismatch");
                }
                if let Some(target) = &fact.against_target {
                    if commit.parents.len() != 2 || commit.parents.first() != Some(target) {
                        fact.reasons.push("merge-target-mismatch");
                    }
                }
            }
            for target in fact.against_target.iter().chain(&fact.target_revision) {
                if !gitio::held_commit(cwd, target)? || rewrites.fate(target)?.is_some() {
                    fact.reasons.push("unstable-target");
                }
            }
            self.observations.insert(name, fact);
        }
        Ok(())
    }
}

impl Observation {
    fn describe_probe(&mut self, probe: &ProbeEvidenceRef, state: &ChangeState) {
        self.expected_result = Some(match probe.phase {
            ProbePhase::Baseline => VerifyResult::Fail,
            ProbePhase::Final => VerifyResult::Pass,
        });
        self.probe = Some(probe.clone());
        self.required_revision = match probe.phase {
            ProbePhase::Baseline => state
                .briefs
                .iter()
                .find(|b| b.event_id == probe.brief_event_id)
                .and_then(|b| b.base_revision.clone()),
            ProbePhase::Final => state
                .patchsets
                .iter()
                .rev()
                .find(|ps| {
                    ps.brief_ref
                        .as_ref()
                        .is_some_and(|b| b.event_id == probe.brief_event_id)
                })
                .map(|ps| ps.head.clone()),
        };
        self.latest_phase = state
            .verifications
            .iter()
            .rev()
            .find(|v| {
                Some(&v.revision) == self.required_revision.as_ref()
                    && v.probe.as_ref().is_some_and(|p| {
                        p.name == probe.name
                            && p.phase == probe.phase
                            && p.brief_event_id == probe.brief_event_id
                    })
            })
            .map(|v| {
                let evidence = v.probe.as_ref().expect("matching phase");
                Phase {
                    event_id: v.event_id.clone(),
                    result: v.result,
                    inconclusive_reason: evidence.inconclusive_reason.clone(),
                    timed_out: v.timed_out,
                    attested: v.attested,
                    overlaid_paths: evidence.overlaid_paths.clone(),
                }
            });
    }
}

fn observation(event: &Event, state: &ChangeState) -> (String, Observation) {
    let mut fact = Observation {
        event_id: Some(event.event_id.clone()),
        recorded_ms: event.created_at.timestamp_millis(),
        producing_store: Some(event.repository_id.clone()),
        started: Some(false),
        ..Default::default()
    };
    let name = match &event.payload {
        Payload::VerificationReused {
            gate,
            tree,
            evidence_event_id,
            delta,
            ..
        } => {
            fact.kind = if delta.is_some() {
                "selected-out"
            } else {
                "reused"
            };
            fact.tree = tree.clone();
            fact.against_target = delta.as_ref().and_then(|d| d.against_target.clone());
            fact.source_event_id = Some(evidence_event_id.clone());
            fact.source_revision = state
                .verifications
                .iter()
                .find(|v| v.event_id == *evidence_event_id)
                .map(|v| v.recorded_revision.clone());
            gate.clone()
        }
        Payload::VerificationBaseReused {
            gate,
            tree,
            witness,
            ..
        } => {
            fact.kind = "base-reused";
            fact.baseline_event_id = Some(witness.baseline_event_id.clone());
            fact.tree = Some(tree.clone());
            fact.against_target = witness.against_target.clone();
            fact.target_revision = Some(witness.target_revision.clone());
            if let Some(source) = state
                .verifications
                .iter()
                .find(|v| v.event_id == event.event_id)
                .and_then(|v| v.base_pass.as_ref())
            {
                fact.source_event_id = Some(source.execution_event_id.clone());
                fact.source_revision = Some(source.revision.clone());
            }
            gate.clone()
        }
        Payload::VerificationBypassed { gate, tree, .. } => {
            fact.kind = "bypassed";
            fact.tree = Some(tree.clone());
            gate.clone()
        }
        Payload::PostIntegrationVerificationRecorded {
            gate,
            command,
            tree,
            result,
            runner,
            hostname,
            environment,
            timeout_seconds,
            ..
        } => {
            fact.kind = "post-integration";
            fact.tree = Some(tree.clone());
            fact.result = Some(*result);
            fact.hostname = Some(hostname.clone());
            fact.runner = Some(runner.clone());
            fact.command_digest = Some(digest(command));
            fact.environment = environment.as_ref().map(|e| e.identity.clone());
            fact.timeout_seconds = *timeout_seconds;
            gate.clone()
                .unwrap_or_else(|| format!("command:{}", digest(command)))
        }
        Payload::VerificationRecorded {
            gate,
            command,
            result,
            exit_code,
            duration_ms,
            output_artifact,
            timing,
            attested,
            probe,
            declaration,
            runner,
            hostname,
            environment,
            timeout_seconds,
            timed_out,
            tested_tree,
            tree,
            tree_moved,
            worktree_dirty,
            worktree_dirty_tracked,
            worktree_dirty_untracked,
            revision,
            against_target,
            target_revision,
            landing,
            ..
        } => {
            fact.output = output_artifact.clone();
            fact.kind = if *attested {
                "attested"
            } else if *result == VerifyResult::NotAdmitted {
                "not-admitted"
            } else if probe.is_some() {
                "probe"
            } else {
                "direct"
            };
            fact.command_digest = Some(digest(command));
            fact.hostname = Some(hostname.clone());
            fact.runner = runner.clone();
            fact.environment = environment.as_ref().map(|e| e.identity.clone());
            fact.tree = tree.clone();
            fact.tested_tree = tested_tree.clone();
            fact.target_revision = target_revision.clone();
            fact.against_target = against_target.clone();
            fact.landing = landing.clone();
            fact.run_ms = timing.run_ms;
            fact.timeout_seconds = *timeout_seconds;
            fact.execution_limit_ms = timing.execution_limit_ms;
            fact.execution_limit_origin = timing.execution_limit_origin.clone();
            fact.exclusive = timing.exclusive.clone();
            fact.admission_ms = timing.admission_ms;
            fact.concurrent_acceptance = timing
                .concurrent_batch
                .as_ref()
                .map(|b| digest(&b.acceptance));
            fact.confinement = timing.confinement.as_ref().and_then(|c| c.identity.clone());
            fact.budget_verdict = timing.budget_at_run.as_ref().map(|b| b.verdict.clone());
            fact.result = Some(*result);
            fact.exit_code = *exit_code;
            fact.timed_out = *timed_out;
            // Replay verifies work identity against the gate, host and any
            // declaration on the event. Unscoped gates can carry only this copy.
            fact.declaration = declaration.clone().or_else(|| {
                timing
                    .work_identity
                    .as_ref()
                    .filter(|_| gate.is_some())
                    .map(|work| work.declaration.clone())
            });
            if !attested {
                fact.started = timing
                    .run_ms
                    .map(|_| true)
                    .or_else(|| exit_code.map(|_| true));
                if *result == VerifyResult::NotAdmitted && exit_code.is_none() {
                    fact.started = Some(false);
                }
                fact.observed = *result != VerifyResult::NotAdmitted
                    && exit_code.is_some()
                    && duration_ms.is_some()
                    && timing.run_ms.is_some();
            }
            if let Some(probe) = probe {
                fact.describe_probe(probe, state);
                fact.reasons.push("brief-probe");
                return (
                    format!("probe:{}:{}", probe.brief_event_id, probe.name),
                    fact,
                );
            }
            if fact.kind == "direct" {
                if !fact.observed {
                    fact.reasons.push("missing-execution");
                }
                if exit_code.is_some_and(|code| {
                    VerifyResult::observed(code == 0, Some(code), *timed_out) != *result
                }) {
                    fact.reasons.push("inconsistent-exit");
                }
                if *timed_out {
                    fact.reasons.push("timed-out");
                }
                if *tree_moved {
                    fact.reasons.push("tree-moved");
                }
                match worktree_dirty {
                    Some(true) => {
                        fact.reasons.push("dirty-tree");
                        fact.dirty_waiver = state
                            .dirty_tree_waiver
                            .as_ref()
                            .filter(|w| w.revision == *revision)
                            .map(|w| w.event_id.clone());
                    }
                    Some(false)
                        if *worktree_dirty_tracked == Some(true)
                            || *worktree_dirty_untracked == Some(true) =>
                    {
                        fact.reasons.push("inconsistent-cleanliness")
                    }
                    None => fact.reasons.push("unknown-cleanliness"),
                    _ => {}
                }
                match (tree, tested_tree) {
                    (None, _) => fact.reasons.push("missing-tree"),
                    (_, None) => fact.reasons.push("missing-tested-tree"),
                    (Some(tree), Some(tested)) if tree != tested => {
                        fact.reasons.push("tested-tree-mismatch")
                    }
                    _ => {}
                }
                if gate.is_some() && !fact.declaration.as_deref().is_some_and(valid_digest) {
                    fact.reasons.push("missing-declaration");
                }
                if !environment.as_ref().is_some_and(|e| {
                    valid_digest(&e.identity) && e.producing_store == event.repository_id
                }) {
                    fact.reasons.push("unverified-environment");
                }
                if hostname.trim().is_empty() || hostname == "unknown" {
                    fact.reasons.push("missing-host");
                }
                if timing.confinement.as_ref().is_some_and(|c| {
                    !c.confined
                        || c.abi.is_none()
                        || c.identity.as_deref() != Some(&digest(&(c.abi, &c.writes)))
                }) {
                    fact.reasons.push("unverified-confinement");
                }
                if against_target.is_some() && target_revision.is_some() {
                    fact.reasons.push("ambiguous-target");
                }
                if against_target.is_none() && target_revision.is_none() && gate.is_some() {
                    fact.reasons.push("missing-target");
                }
                if timing.execution_limit_ms.is_none() || timing.execution_limit_origin.is_none() {
                    fact.reasons.push("unknown-execution-limit");
                }
            }
            gate.clone()
                .unwrap_or_else(|| format!("command:{}", digest(command)))
        }
        _ => unreachable!("only run terminals and standalone observations are selected"),
    };
    if fact.kind != "direct" {
        fact.reasons.push(fact.kind);
    }
    (name, fact)
}

fn pairs(base: &Endpoint, head: &Endpoint) -> Vec<Pair> {
    let names = base
        .observations
        .keys()
        .chain(head.observations.keys())
        .collect::<BTreeSet<_>>();
    let selection_differs = base.selected != head.selected;
    let mut pairs = Vec::new();
    for name in names {
        let mut reasons = Vec::new();
        let mut outcome = "incomparable";
        match (base.observations.get(name), head.observations.get(name)) {
            (None, _) => reasons.push("missing-base"),
            (_, None) => reasons.push("missing-head"),
            (Some(a), Some(b)) => {
                for source in [&base.reasons, &a.reasons, &head.reasons, &b.reasons] {
                    for reason in source {
                        if !reasons.contains(reason) {
                            reasons.push(*reason);
                        }
                    }
                }
                if a.kind == "direct" && b.kind == "direct" {
                    for (differs, reason) in [
                        (base.profile != head.profile, "profile-mismatch"),
                        (base.event != head.event, "event-mismatch"),
                        (base.mode != head.mode, "mode-mismatch"),
                        (base.skip_green != head.skip_green, "reuse-mode-mismatch"),
                        (selection_differs, "selection-mismatch"),
                        (a.command_digest != b.command_digest, "command-mismatch"),
                        (a.declaration != b.declaration, "declaration-mismatch"),
                        (a.environment != b.environment, "environment-mismatch"),
                        (a.producing_store != b.producing_store, "producer-mismatch"),
                        (
                            a.hostname != b.hostname || a.runner != b.runner,
                            "runner-mismatch",
                        ),
                        (a.confinement != b.confinement, "confinement-mismatch"),
                        (
                            a.timeout_seconds != b.timeout_seconds
                                || a.execution_limit_ms != b.execution_limit_ms
                                || a.execution_limit_origin != b.execution_limit_origin,
                            "limit-mismatch",
                        ),
                        (
                            a.exclusive != b.exclusive || a.admission_ms != b.admission_ms,
                            "admission-mismatch",
                        ),
                        (
                            a.concurrent_acceptance != b.concurrent_acceptance,
                            "concurrency-mismatch",
                        ),
                        (
                            a.against_target != b.against_target
                                || a.target_revision != b.target_revision
                                || a.landing.is_some() != b.landing.is_some(),
                            "binding-mismatch",
                        ),
                    ] {
                        if differs {
                            reasons.push(reason);
                        }
                    }
                }
                if reasons.is_empty() && a.observed && b.observed {
                    use VerifyResult::{Fail, Pass};
                    outcome = match (a.result, b.result) {
                        (Some(Pass), Some(Fail)) => "new-failure-candidate",
                        (Some(Fail), Some(Pass)) => "recovery-candidate",
                        (Some(Fail), Some(Fail)) => "both-failed",
                        (Some(Pass), Some(Pass)) => "both-passed",
                        _ => "incomparable",
                    };
                }
            }
        }
        pairs.push(Pair {
            name: name.clone(),
            outcome,
            reasons,
        });
    }
    pairs
}

fn compare(base: Endpoint, head: Endpoint) -> Comparison {
    let pairs = pairs(&base, &head);
    let coverage = if pairs.is_empty() || pairs.iter().any(|p| p.outcome == "incomparable") {
        "incomplete"
    } else {
        "required-set-unknown"
    };
    Comparison {
        schema: COMPARISON_SCHEMA,
        base,
        head,
        pairs,
        coverage,
        checks: None,
    }
}

impl Comparison {
    fn render(&self) {
        for (label, side) in [("base", &self.base), ("head", &self.head)] {
            print!("{label} {}", side.reference);
            if let Some(count) = side.other_runs_at_revision {
                print!(
                    " at {} ({count} other runs)",
                    side.revision.escape_default()
                );
            }
            if !side.reasons.is_empty() {
                print!("  {}", side.reasons.join(", "));
            }
            println!();
        }
        for pair in &self.pairs {
            let describe = |side: &Endpoint| {
                let Some(fact) = side.observations.get(&pair.name) else {
                    return "missing".to_owned();
                };
                let mut text = fact.kind.to_owned();
                if let Some(result) = fact.result {
                    text.push_str(&format!(" {result:?}"));
                }
                if let Some(budget) = &fact.budget_verdict {
                    text.push_str(&format!(" (budget {budget:?})"));
                }
                if let Some(probe) = &fact.probe {
                    text.push_str(&format!(
                        " {:?} expected {:?}",
                        probe.phase,
                        fact.expected_result.expect("probe expectation")
                    ));
                    if let Some(reason) = &probe.inconclusive_reason {
                        text.push_str(&format!(" {reason:?}"));
                    }
                }
                text
            };
            print!(
                "{:?}  {} -> {}  {}",
                pair.name,
                describe(&self.base),
                describe(&self.head),
                pair.outcome,
            );
            if !pair.reasons.is_empty() {
                print!("  {}", pair.reasons.join(", "));
            }
            println!();
        }
        println!("coverage {} (observations only)", self.coverage);
        if let Some(checks) = &self.checks {
            checks.render();
        }
    }
}
